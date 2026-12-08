//! virtio-gpu, 2D only (virtio 1.2 §5.7): the control queue, one scanout
//! and one host resource whose backing pages are a DMA buffer in our
//! domain, which is also the frame we compose into.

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
    pub const OK_NODATA: u32 = 0x1100;
    pub const OK_DISPLAY_INFO: u32 = 0x1101;
}

/// Pixel format: B, G, R, unused, in memory order, so a little-endian
/// `0xAARRGGBB` word with the alpha byte ignored.
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE: u32 = 1;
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

pub struct Gpu {
    transport: Transport,
    control: Queue,
    irq: Handle,
    commands: Registers,
    commands_iova: u64,
    pub width: u32,
    pub height: u32,
    /// The frame: the resource's backing pages, `width` words a row.
    frame: Option<Mapping>,
}

impl Gpu {
    /// Brings the device up and shows a black frame of the first enabled
    /// scanout's size.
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
        transport.negotiate(0).map_err(at("feature negotiation"))?;
        let size = transport.queue_max(0).min(2 * SLOTS as u16);
        let mut control = Queue::new(domain, size).map_err(at("control queue"))?;
        let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
        transport
            .queue_enable(0, &mut control, 0)
            .map_err(at("control queue enable"))?;
        transport.driver_ok();
        let (mo, commands_iova) =
            sys::dma_buffer_create(domain, COMMAND_BYTES).map_err(at("command buffer"))?;
        let mapping = sys::vm_map(mo, 0, COMMAND_BYTES, perm::READ | perm::WRITE);
        let _ = sys::handle_close(mo);
        let commands = Registers::from_mapping(mapping.map_err(at("map commands"))?);
        let mut gpu = Self {
            transport,
            control,
            irq,
            commands,
            commands_iova,
            width: 0,
            height: 0,
            frame: None,
        };
        let (width, height) = gpu.display_info()?;
        gpu.width = width;
        gpu.height = height;
        let bytes = width as usize * height as usize * 4;
        let (mo, iova) = sys::dma_buffer_create(domain, bytes).map_err(at("frame buffer"))?;
        let mapping = sys::vm_map(mo, 0, bytes, perm::READ | perm::WRITE);
        let _ = sys::handle_close(mo);
        gpu.frame = Some(mapping.map_err(at("map the frame"))?);

        let c = gpu.command(0, cmd::RESOURCE_CREATE_2D);
        gpu.put(c, &[RESOURCE, FORMAT_B8G8R8X8, width, height]);
        gpu.run(&[(0, 16)])?;
        let c = gpu.command(0, cmd::RESOURCE_ATTACH_BACKING);
        gpu.put(c, &[RESOURCE, 1]);
        gpu.commands.write::<u64>(c + 8, iova);
        gpu.put(c + 16, &[bytes as u32, 0]);
        gpu.run(&[(0, 24)])?;
        let c = gpu.command(0, cmd::SET_SCANOUT);
        gpu.put(c, &[0, 0, width, height, 0, RESOURCE]);
        gpu.run(&[(0, 24)])?;
        Ok(gpu)
    }

    /// The frame's pixels, `width` a row.
    pub fn frame(&mut self) -> &mut [u32] {
        self.frame.as_mut().map_or(&mut [], Mapping::words_mut)
    }

    /// Shows the frame's `damage`: one transfer and one flush each.
    pub fn present(&mut self, damage: &[Rect]) -> Result<(), GpuError> {
        let full = Rect::new(0, 0, self.width as i32, self.height as i32);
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
            let offset = (r.y as u64 * u64::from(self.width) + r.x as u64) * 4;
            self.commands.write::<u64>(c + 16, offset);
            self.put(c + 24, &[RESOURCE, 0]);
            batch[n] = (n, 32);
            let c = self.command(n + 1, cmd::RESOURCE_FLUSH);
            self.put(c, &rect);
            self.put(c + 16, &[RESOURCE, 0]);
            batch[n + 1] = (n + 1, 24);
            n += 2;
        }
        self.run(&batch[..n])
    }

    fn display_info(&mut self) -> Result<(u32, u32), GpuError> {
        self.command(0, cmd::GET_DISPLAY_INFO);
        let response = self.commands_iova + BIG_RESPONSE as u64;
        let parts = [
            Part {
                addr: self.commands_iova,
                len: HEADER as u32,
                device_writes: false,
            },
            Part {
                addr: response,
                len: (HEADER + 16 * 24) as u32,
                device_writes: true,
            },
        ];
        self.commands.write::<u32>(BIG_RESPONSE, 0);
        self.control.submit(&parts).ok_or(GpuError::Timeout)?;
        self.transport.notify(&self.control);
        self.wait(1)?;
        let kind = self.commands.read::<u32>(BIG_RESPONSE).unwrap_or(0);
        if kind != cmd::OK_DISPLAY_INFO {
            return Err(GpuError::Device(cmd::GET_DISPLAY_INFO, kind));
        }
        (0..16)
            .map(|i| BIG_RESPONSE + HEADER + i * 24)
            .find(|&m| self.commands.read::<u32>(m + 16) == Some(1))
            .map(|m| {
                (
                    self.commands.read::<u32>(m + 8).unwrap_or(0),
                    self.commands.read::<u32>(m + 12).unwrap_or(0),
                )
            })
            .filter(|&(w, h)| w > 0 && h > 0 && w <= 8192 && h <= 8192)
            .ok_or(GpuError::NoOutput)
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
