//! A block device for the volume: a connection to a block driver over the
//! block protocol (`vros_abi::blkproto`; the client side of `vros-block`,
//! which std programs cannot link, as it brings its own `vros-rt`).

use std::os::vros::rt::blkproto::{
    CQ, CQ_ENTRY, ENTRIES, INFO, Info, RING_BYTES, SQ, SQ_ENTRY, op,
};
use std::os::vros::rt::sys::{self, Handle, Registers};
use std::os::vros::rt::{Error, WaitResult, clock_ns, fsproto, perm, signal};
use vros_vrfs::{BLOCK, BlockDevice};

const SQ_TAIL: usize = 0;
const CQ_TAIL: usize = 8;
const CQ_HEAD: usize = 12;
/// How long one request may take.
const REQUEST_NS: u64 = 30_000_000_000;

pub(crate) struct Blk {
    /// The shared ring and data area (`None` only while dropping).
    ring: Option<Registers>,
    data: Option<Registers>,
    channel: Handle,
    submit: Handle,
    complete: Handle,
    waitset: Handle,
    pub(crate) info: Info,
    /// Sectors per block.
    per_block: u64,
    /// Blocks one request moves.
    chunk: usize,
}

fn map(h: Handle, len: usize) -> Result<Registers, Error> {
    Ok(Registers::from_mapping(sys::vm_map(
        h,
        0,
        len,
        perm::READ | perm::WRITE,
    )?))
}

impl Blk {
    /// Connects over `channel` (from `devmgr`).
    pub(crate) fn connect(channel: Handle) -> Result<Self, Error> {
        let mut buf = [0u8; 64];
        buf[..INFO.len()].copy_from_slice(INFO);
        let mut handles = [0; 4];
        let got = sys::channel_call(channel, &mut buf, INFO.len(), &mut handles, 0, 0)?;
        let body = fsproto::reply_status(&buf[..got.bytes])?;
        if got.handles != 4 {
            return Err(Error::InvalidArgument);
        }
        let info = body
            .first_chunk::<{ Info::SIZE }>()
            .map(Info::decode)
            .ok_or(Error::InvalidArgument)?;
        if info.sector_size == 0 || !(BLOCK as u32).is_multiple_of(info.sector_size) {
            return Err(Error::InvalidArgument);
        }
        let ring = map(handles[0], RING_BYTES)?;
        let data = map(handles[1], info.data_bytes as usize)?;
        // The mappings keep the memory; the handles are not needed.
        let _ = sys::handle_close(handles[0]);
        let _ = sys::handle_close(handles[1]);
        let waitset = sys::waitset_create()?;
        sys::waitset_add(waitset, handles[3], signal::SIGNALED, 0)?;
        sys::waitset_add(waitset, channel, signal::PEER_CLOSED, 1)?;
        let chunk = (info.max_transfer as usize).min(info.data_bytes as usize) / BLOCK;
        Ok(Self {
            ring: Some(ring),
            data: Some(data),
            channel,
            submit: handles[2],
            complete: handles[3],
            waitset,
            per_block: (BLOCK as u32 / info.sector_size) as u64,
            chunk: chunk.max(1),
            info,
        })
    }

    fn ring(&self) -> &Registers {
        self.ring.as_ref().unwrap_or_else(|| unreachable!())
    }

    fn data(&self) -> &Registers {
        self.data.as_ref().unwrap_or_else(|| unreachable!())
    }

    fn get(&self, at: usize) -> u32 {
        self.ring().read::<u32>(at).unwrap_or(0)
    }

    /// Submits one request and waits for its completion.
    fn request(&mut self, code: u8, lba: u64, sectors: u32) -> Result<(), vros_vrfs::Error> {
        let io = |_| vros_vrfs::Error::Io;
        let tail = self.get(SQ_TAIL);
        let at = SQ + (tail % ENTRIES) as usize * SQ_ENTRY;
        let g = self.ring();
        g.write::<u8>(at, code);
        g.write::<u32>(at + 4, tail);
        g.write::<u64>(at + 8, lba);
        g.write::<u32>(at + 16, sectors);
        g.write::<u64>(at + 24, 0);
        g.write::<u32>(SQ_TAIL, tail.wrapping_add(1));
        sys::object_signal(self.submit, 0, signal::SIGNALED).map_err(io)?;
        let deadline = clock_ns() + REQUEST_NS;
        loop {
            let head = self.get(CQ_HEAD);
            if head != self.get(CQ_TAIL) {
                let at = CQ + (head % ENTRIES) as usize * CQ_ENTRY;
                let status = self.ring().read::<u32>(at + 4).unwrap_or(1) as i32;
                self.ring().write::<u32>(CQ_HEAD, head.wrapping_add(1));
                return if status == 0 {
                    Ok(())
                } else {
                    Err(vros_vrfs::Error::Io)
                };
            }
            sys::object_signal(self.complete, signal::SIGNALED, 0).map_err(io)?;
            if self.get(CQ_HEAD) != self.get(CQ_TAIL) {
                continue;
            }
            let mut r = [WaitResult::default(); 2];
            let n = sys::waitset_wait(self.waitset, &mut r, deadline).map_err(io)?;
            if r[..n].iter().any(|r| r.key == 1) && self.get(CQ_HEAD) == self.get(CQ_TAIL) {
                return Err(vros_vrfs::Error::Io);
            }
        }
    }
}

impl Blk {
    /// Moves `buf` to or from the device from sector `lba`, in pieces
    /// the data area holds.
    fn transfer(&mut self, write: bool, lba: u64, buf: &mut [u8]) -> Result<(), vros_vrfs::Error> {
        let sector = self.info.sector_size as usize;
        if write && self.info.read_only || !buf.len().is_multiple_of(sector) {
            return Err(vros_vrfs::Error::Io);
        }
        let piece = self.chunk * BLOCK;
        for (i, part) in buf.chunks_mut(piece).enumerate() {
            let at = lba + (i * piece / sector) as u64;
            let n = (part.len() / sector) as u32;
            if write {
                if !self.data().copy_in(0, part) {
                    return Err(vros_vrfs::Error::Io);
                }
                self.request(op::WRITE, at, n)?;
            } else {
                self.request(op::READ, at, n)?;
                if !self.data().copy_out(0, part) {
                    return Err(vros_vrfs::Error::Io);
                }
            }
        }
        Ok(())
    }
}

impl BlockDevice for Blk {
    fn blocks(&self) -> u64 {
        self.info.sectors / self.per_block
    }

    fn read(&mut self, start: u64, buf: &mut [u8]) -> Result<(), vros_vrfs::Error> {
        self.transfer(false, start * self.per_block, buf)
    }

    fn write(&mut self, start: u64, buf: &[u8]) -> Result<(), vros_vrfs::Error> {
        // The data area takes a copy; `transfer` needs a mutable buffer
        // only for reads.
        let mut copy = buf.to_vec();
        self.transfer(true, start * self.per_block, &mut copy)
    }

    fn flush(&mut self) -> Result<(), vros_vrfs::Error> {
        self.request(op::FLUSH, 0, 0)
    }
}

/// FAT volumes (512-byte sectors only).
impl vros_fat::Disk for Blk {
    fn sectors(&self) -> u64 {
        if self.info.sector_size as usize == vros_fat::SECTOR {
            self.info.sectors
        } else {
            0
        }
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), vros_fat::Error> {
        self.transfer(false, lba, buf)
            .map_err(|_| vros_fat::Error::Io)
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), vros_fat::Error> {
        let mut copy = buf.to_vec();
        self.transfer(true, lba, &mut copy)
            .map_err(|_| vros_fat::Error::Io)
    }

    fn flush(&mut self) -> Result<(), vros_fat::Error> {
        self.request(op::FLUSH, 0, 0)
            .map_err(|_| vros_fat::Error::Io)
    }
}

impl Drop for Blk {
    fn drop(&mut self) {
        for r in [self.ring.take(), self.data.take()].into_iter().flatten() {
            let _ = r.unmap();
        }
        for h in [self.submit, self.complete, self.waitset, self.channel] {
            let _ = sys::handle_close(h);
        }
    }
}
