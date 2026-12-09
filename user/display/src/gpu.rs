//! virtio-gpu, 2D only (virtio 1.2 §5.7): the control queue, and for each
//! scanout shown a host resource whose backing pages are a DMA buffer in
//! our domain, which is also the frame we compose into. Configuration
//! changes (outputs coming and going) arrive on MSI-X entry 1.

use alloc::vec::Vec;
use vros_rt::sys::{self, Handle, Mapping, Registers};
use vros_rt::{Error, pci, perm, signal};
use vros_ui::Rect;
use vros_virtio::{Part, Queue, Transport};

/// Control commands and their responses.
mod cmd {
    pub const GET_DISPLAY_INFO: u32 = 0x100;
    pub const RESOURCE_CREATE_2D: u32 = 0x101;
    pub const SET_SCANOUT: u32 = 0x103;
    pub const RESOURCE_FLUSH: u32 = 0x104;
    pub const TRANSFER_TO_HOST_2D: u32 = 0x105;
    pub const RESOURCE_ATTACH_BACKING: u32 = 0x106;
    pub const RESOURCE_DETACH_BACKING: u32 = 0x107;
    pub const RESOURCE_UNREF: u32 = 0x102;
    pub const GET_EDID: u32 = 0x10A;
    pub const OK_EDID: u32 = 0x1104;
    pub const OK_NODATA: u32 = 0x1100;
    pub const OK_DISPLAY_INFO: u32 = 0x1101;
}

/// Pixel format: B, G, R, unused, in memory order, so a little-endian
/// `0xAARRGGBB` word with the alpha byte ignored.
const FORMAT_B8G8R8X8: u32 = 2;
const HEADER: usize = 24;
/// Commands in flight at once; each takes two descriptors.
const SLOTS: usize = 32;
/// Each slot: the command at `slot * 128`, its response 64 bytes on. The
/// display-info response (408 bytes) goes in the second page.
const SLOT_BYTES: usize = 128;
const BIG_RESPONSE: usize = 4096;
const COMMAND_BYTES: usize = 8192;
/// A command the device has not answered in this long counts as lost.
const TIMEOUT_NS: u64 = 1_000_000_000;

/// Why setting up or presenting failed.
#[derive(Clone, Copy, Debug)]
pub enum GpuError {
    /// A call failed: what it was for and the error.
    Call(&'static str, Error),
    /// The device answered a command with this response type.
    Device(u32, u32),
    /// No answer in time.
    Timeout,
    /// No enabled scanout.
    NoOutput,
}

impl core::fmt::Display for GpuError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Call(what, e) => write!(f, "{what}: {e:?}"),
            Self::Device(command, answer) => {
                write!(
                    f,
                    "the device answered command {command:#x} with {answer:#x}"
                )
            }
            Self::Timeout => f.write_str("the device did not answer within 1 s"),
            Self::NoOutput => f.write_str("the device reports no enabled output"),
        }
    }
}

/// A scanout being shown: its resource and frame.
struct Scanout {
    resource: u32,
    width: u32,
    height: u32,
    /// The frame: the resource's backing pages, `width` words a row
    /// (`capacity` bytes mapped; DMA buffers stay pinned until the domain
    /// goes, so a scanout keeps its buffer across mode changes).
    frame: Mapping,
    iova: u64,
    capacity: usize,
}

pub struct Gpu {
    transport: Transport,
    control: Queue,
    irq: Handle,
    domain: Handle,
    commands: Registers,
    commands_iova: u64,
    /// Configuration changes (MSI-X entry 1), if the device took the vector.
    pub config_irq: Option<Handle>,
    /// The device gives each output's EDID.
    edid: bool,
    pub scanouts: u32,
    shown: Vec<Option<Scanout>>,
    next_resource: u32,
}

/// `VIRTIO_GPU_F_EDID`.
const F_EDID: u64 = 1 << 1;
/// `VIRTIO_GPU_EVENT_DISPLAY`.
pub const EVENT_DISPLAY: u32 = 1;

impl Gpu {
    /// Brings the device up (no scanout shown yet).
    pub fn new(device: Handle, domain: Handle) -> Result<Self, GpuError> {
        let at = |what| move |e| GpuError::Call(what, e);
        let command = sys::pci_config_read(device, pci::COMMAND, 2).map_err(at("config read"))?;
        sys::pci_config_write(
            device,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
        )
        .map_err(at("enable decoding and bus mastering"))?;
        let transport = Transport::new(device).map_err(at("virtio transport"))?;
        let features = transport
            .negotiate(F_EDID)
            .map_err(at("feature negotiation"))?;
        let size = transport.queue_max(0).min(2 * SLOTS as u16);
        let mut control = Queue::new(domain, size).map_err(at("control queue"))?;
        let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
        transport
            .queue_enable(0, &mut control, 0)
            .map_err(at("control queue enable"))?;
        let config_irq = match sys::interrupt_bind(device, 1) {
            Ok(h) if transport.config_vector(1) => Some(h),
            Ok(h) => {
                let _ = sys::handle_close(h);
                None
            }
            Err(_) => None,
        };
        transport.driver_ok();
        let (mo, commands_iova) =
            sys::dma_buffer_create(domain, COMMAND_BYTES).map_err(at("command buffer"))?;
        let mapping = sys::vm_map(mo, 0, COMMAND_BYTES, perm::READ | perm::WRITE);
        let _ = sys::handle_close(mo);
        let commands = Registers::from_mapping(mapping.map_err(at("map commands"))?);
        // virtio-gpu config: events_read, events_clear, num_scanouts.
        let scanouts = transport.config::<u32>(8).clamp(1, 16);
        Ok(Self {
            transport,
            control,
            irq,
            domain,
            commands,
            commands_iova,
            config_irq,
            edid: features & F_EDID != 0,
            scanouts,
            shown: (0..scanouts).map(|_| None).collect(),
            next_resource: 1,
        })
    }

    /// Configuration-change events since the last call (cleared).
    pub fn take_events(&mut self) -> u32 {
        let events = self.transport.config::<u32>(0);
        if events != 0 {
            self.transport.config_write::<u32>(4, events);
        }
        if let Some(irq) = self.config_irq {
            let _ = sys::interrupt_ack(irq);
        }
        events
    }

    /// Shows a black frame of `width × height` on `scanout` (a new
    /// resource; the old one goes).
    pub fn set_mode(&mut self, scanout: u32, width: u32, height: u32) -> Result<(), GpuError> {
        let at = |what| move |e| GpuError::Call(what, e);
        let i = scanout as usize;
        if i >= self.shown.len() || width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(GpuError::NoOutput);
        }
        let bytes = width as usize * height as usize * 4;
        let old = self.shown[i].take();
        let (frame, iova, capacity) = match old {
            Some(o) if o.capacity >= bytes => {
                self.release(o.resource)?;
                (o.frame, o.iova, o.capacity)
            }
            o => {
                if let Some(o) = o {
                    self.release(o.resource)?;
                    let _ = o.frame.unmap();
                }
                let (mo, iova) =
                    sys::dma_buffer_create(self.domain, bytes).map_err(at("frame buffer"))?;
                let mapping = sys::vm_map(mo, 0, bytes, perm::READ | perm::WRITE);
                let _ = sys::handle_close(mo);
                (mapping.map_err(at("map the frame"))?, iova, bytes)
            }
        };
        let mut frame = frame;
        frame.words_mut()[..bytes / 4].fill(0);
        let resource = self.next_resource;
        self.next_resource += 1;
        let c = self.command(0, cmd::RESOURCE_CREATE_2D);
        self.put(c, &[resource, FORMAT_B8G8R8X8, width, height]);
        self.run(&[(0, 16)])?;
        let c = self.command(0, cmd::RESOURCE_ATTACH_BACKING);
        self.put(c, &[resource, 1]);
        self.commands.write::<u64>(c + 8, iova);
        self.put(c + 16, &[bytes as u32, 0]);
        self.run(&[(0, 24)])?;
        let c = self.command(0, cmd::SET_SCANOUT);
        self.put(c, &[0, 0, width, height, scanout, resource]);
        self.run(&[(0, 24)])?;
        self.shown[i] = Some(Scanout {
            resource,
            width,
            height,
            frame,
            iova,
            capacity,
        });
        Ok(())
    }

    /// Stops showing `scanout` (its buffer is kept for the next mode).
    pub fn disable(&mut self, scanout: u32) -> Result<(), GpuError> {
        let Some(s) = self.shown.get_mut(scanout as usize).and_then(Option::take) else {
            return Ok(());
        };
        let c = self.command(0, cmd::SET_SCANOUT);
        self.put(c, &[0, 0, 0, 0, scanout, 0]);
        self.run(&[(0, 24)])?;
        self.release(s.resource)?;
        let _ = s.frame.unmap();
        Ok(())
    }

    /// Detaches and frees a resource.
    fn release(&mut self, resource: u32) -> Result<(), GpuError> {
        let c = self.command(0, cmd::RESOURCE_DETACH_BACKING);
        self.put(c, &[resource, 0]);
        let c = self.command(1, cmd::RESOURCE_UNREF);
        self.put(c, &[resource, 0]);
        self.run(&[(0, 8), (1, 8)])
    }

    /// `scanout`'s frame pixels, `width` a row.
    pub fn frame(&mut self, scanout: u32) -> &mut [u32] {
        match self
            .shown
            .get_mut(scanout as usize)
            .and_then(Option::as_mut)
        {
            Some(s) => {
                let n = s.width as usize * s.height as usize;
                &mut s.frame.words_mut()[..n]
            }
            None => &mut [],
        }
    }

    /// Shows `damage` of `scanout`'s frame: one transfer and one flush each.
    pub fn present(&mut self, scanout: u32, damage: &[Rect]) -> Result<(), GpuError> {
        let Some((width, height, resource)) = self
            .shown
            .get(scanout as usize)
            .and_then(Option::as_ref)
            .map(|s| (s.width, s.height, s.resource))
        else {
            return Ok(());
        };
        let full = Rect::new(0, 0, width as i32, height as i32);
        let mut batch = [(0usize, 0usize); SLOTS];
        let mut n = 0;
        for r in damage
            .iter()
            .map(|r| r.intersect(&full))
            .filter(|r| !r.is_empty())
        {
            if n + 2 > SLOTS {
                self.run(&batch[..n])?;
                n = 0;
            }
            let rect = [r.x as u32, r.y as u32, r.w as u32, r.h as u32];
            let c = self.command(n, cmd::TRANSFER_TO_HOST_2D);
            self.put(c, &rect);
            let offset = (r.y as u64 * u64::from(width) + r.x as u64) * 4;
            self.commands.write::<u64>(c + 16, offset);
            self.put(c + 24, &[resource, 0]);
            batch[n] = (n, 32);
            let c = self.command(n + 1, cmd::RESOURCE_FLUSH);
            self.put(c, &rect);
            self.put(c + 16, &[resource, 0]);
            batch[n + 1] = (n + 1, 24);
            n += 2;
        }
        self.run(&batch[..n])
    }

    /// The enabled outputs: scanout and preferred size.
    pub fn display_info(&mut self) -> Result<Vec<(u32, u32, u32)>, GpuError> {
        self.command(0, cmd::GET_DISPLAY_INFO);
        self.big_call(HEADER as u32, (HEADER + 16 * 24) as u32)?;
        let kind = self.commands.read::<u32>(BIG_RESPONSE).unwrap_or(0);
        if kind != cmd::OK_DISPLAY_INFO {
            return Err(GpuError::Device(cmd::GET_DISPLAY_INFO, kind));
        }
        Ok((0..self.scanouts)
            .filter_map(|i| {
                let m = BIG_RESPONSE + HEADER + i as usize * 24;
                let read = |o: usize| self.commands.read::<u32>(m + o).unwrap_or(0);
                let (w, h) = (read(8), read(12));
                (read(16) == 1 && w > 0 && h > 0 && w <= 8192 && h <= 8192).then_some((i, w, h))
            })
            .collect())
    }

    /// `scanout`'s EDID base block, if the device gives EDIDs.
    pub fn edid(&mut self, scanout: u32) -> Option<[u8; 128]> {
        if !self.edid {
            return None;
        }
        let c = self.command(0, cmd::GET_EDID);
        self.put(c, &[scanout, 0]);
        self.big_call((HEADER + 8) as u32, (HEADER + 8 + 1024) as u32)
            .ok()?;
        if self.commands.read::<u32>(BIG_RESPONSE) != Some(cmd::OK_EDID) {
            return None;
        }
        let mut block = [0u8; 128];
        for (i, b) in block.iter_mut().enumerate() {
            *b = self.commands.read::<u8>(BIG_RESPONSE + HEADER + 8 + i)?;
        }
        Some(block)
    }

    /// Runs the command in slot 0 (`len` bytes) with a response of up to
    /// `response` bytes at `BIG_RESPONSE`.
    fn big_call(&mut self, len: u32, response: u32) -> Result<(), GpuError> {
        let parts = [
            Part {
                addr: self.commands_iova,
                len,
                device_writes: false,
            },
            Part {
                addr: self.commands_iova + BIG_RESPONSE as u64,
                len: response,
                device_writes: true,
            },
        ];
        self.commands.write::<u32>(BIG_RESPONSE, 0);
        self.control.submit(&parts).ok_or(GpuError::Timeout)?;
        self.transport.notify(&self.control);
        self.wait(1)
    }

    /// Writes the header of a command of type `kind` in `slot`; returns
    /// where its body starts.
    fn command(&self, slot: usize, kind: u32) -> usize {
        let at = slot * SLOT_BYTES;
        self.put(at, &[kind, 0, 0, 0, 0, 0]);
        at + HEADER
    }

    fn put(&self, at: usize, words: &[u32]) {
        for (i, &w) in words.iter().enumerate() {
            self.commands.write::<u32>(at + 4 * i, w);
        }
    }

    /// Runs the commands in `batch` (slot, body length) and checks that
    /// each answered `OK_NODATA`.
    fn run(&mut self, batch: &[(usize, usize)]) -> Result<(), GpuError> {
        if batch.is_empty() {
            return Ok(());
        }
        for &(slot, body) in batch {
            let at = slot * SLOT_BYTES;
            self.commands.write::<u32>(at + 64, 0);
            let parts = [
                Part {
                    addr: self.commands_iova + at as u64,
                    len: (HEADER + body) as u32,
                    device_writes: false,
                },
                Part {
                    addr: self.commands_iova + at as u64 + 64,
                    len: HEADER as u32,
                    device_writes: true,
                },
            ];
            self.control.submit(&parts).ok_or(GpuError::Timeout)?;
        }
        self.transport.notify(&self.control);
        self.wait(batch.len())?;
        for &(slot, _) in batch {
            let at = slot * SLOT_BYTES;
            let kind = self.commands.read::<u32>(at + 64).unwrap_or(0);
            if kind != cmd::OK_NODATA {
                return Err(GpuError::Device(
                    self.commands.read::<u32>(at).unwrap_or(0),
                    kind,
                ));
            }
        }
        Ok(())
    }

    /// Waits until `n` submitted commands are used.
    fn wait(&mut self, mut n: usize) -> Result<(), GpuError> {
        let deadline = vros_rt::clock_ns() + TIMEOUT_NS;
        while n > 0 {
            while n > 0 && self.control.take_used().is_some() {
                n -= 1;
            }
            if n == 0 {
                break;
            }
            match sys::object_wait_one(self.irq, signal::SIGNALED, deadline) {
                Ok(_) => {}
                Err(Error::TimedOut) => return Err(GpuError::Timeout),
                Err(e) => return Err(GpuError::Call("wait for the device", e)),
            }
            while n > 0 && self.control.take_used().is_some() {
                n -= 1;
            }
            // A completion after the last look sets the masked entry's
            // pending bit, so the interrupt fires again.
            let _ = sys::interrupt_ack(self.irq);
        }
        Ok(())
    }
}
