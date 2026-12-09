//! `std::net` on VROS: sockets are sessions on the `net` service, reached
//! through the network capability (`vros_rt::net`, protocol
//! `vros_abi::netproto::sock`). IPv4 only. A process started without the
//! capability gets `PermissionDenied` from every call.

use super::each_addr;
use crate::fmt;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, ToSocketAddrs};
use crate::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use crate::sync::{Arc, Mutex};
use crate::sys::{map_vros_error, unsupported};
use crate::time::Duration;
use crate::vec::IntoIter;
use vros_rt::netproto::sock::{DATA_MAX, HEAD, Head, flag, op, opt, shut};

const NO_IPV6: io::Error = io::const_error!(io::ErrorKind::Unsupported, "VROS networking is IPv4 only");

fn v4(addr: &SocketAddr) -> io::Result<SocketAddrV4> {
    match addr {
        SocketAddr::V4(a) => Ok(*a),
        SocketAddr::V6(_) => Err(NO_IPV6),
    }
}

/// One request to `net`; returns the reply body.
fn request(head: Head, data: &[u8], reply_room: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; (HEAD + data.len()).max(4 + reply_room)];
    buf[HEAD..HEAD + data.len()].copy_from_slice(data);
    let range = vros_rt::net::call(&mut buf, &head, data.len()).map_err(map_vros_error)?;
    buf.truncate(range.end);
    buf.drain(..range.start);
    Ok(buf)
}

fn u32_at(b: &[u8], at: usize) -> io::Result<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(io::const_error!(io::ErrorKind::InvalidData, "short reply from net"))
}

fn addr_at(b: &[u8], at: usize) -> io::Result<SocketAddr> {
    let s = b
        .get(at..at + 6)
        .ok_or(io::const_error!(io::ErrorKind::InvalidData, "short reply from net"))?;
    Ok(SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::new(s[0], s[1], s[2], s[3]),
        u16::from_le_bytes([s[4], s[5]]),
    )))
}

fn ns(d: Option<Duration>) -> io::Result<u64> {
    match d {
        Some(d) if d.is_zero() => Err(io::Error::ZERO_TIMEOUT),
        Some(d) => Ok(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX).max(1)),
        None => Ok(0),
    }
}

fn duration(ns: u64) -> Option<Duration> {
    (ns != 0).then(|| Duration::from_nanos(ns))
}

/// A socket on `net`, closed when the last handle to it goes.
struct Inner {
    id: u32,
    read_ns: AtomicU64,
    write_ns: AtomicU64,
    nonblocking: AtomicBool,
    nodelay: AtomicBool,
    ttl: AtomicU32,
    /// `UdpSocket::connect`'s peer.
    peer: Mutex<Option<SocketAddrV4>>,
}

impl Inner {
    fn new(id: u32) -> Arc<Self> {
        Arc::new(Self {
            id,
            read_ns: AtomicU64::new(0),
            write_ns: AtomicU64::new(0),
            nonblocking: AtomicBool::new(false),
            nodelay: AtomicBool::new(false),
            ttl: AtomicU32::new(64),
            peer: Mutex::new(None),
        })
    }

    fn head(&self, op: u8, timeout_ns: u64) -> Head {
        let flags =
            if self.nonblocking.load(Ordering::Relaxed) { flag::NONBLOCK } else { 0 };
        Head { op, socket: self.id, flags, timeout_ns, ..Head::default() }
    }

    fn simple(&self, op: u8) -> io::Result<Vec<u8>> {
        request(Head { op, socket: self.id, ..Head::default() }, &[], 64)
    }

    fn set(&self, option: u32, value: u32) -> io::Result<()> {
        request(
            Head { op: op::SET, socket: self.id, flags: option, len: value, ..Head::default() },
            &[],
            0,
        )
        .map(drop)
    }

    fn addrs(&self) -> io::Result<(SocketAddr, SocketAddr)> {
        let b = self.simple(op::ADDRS)?;
        Ok((addr_at(&b, 0)?, addr_at(&b, 8)?))
    }

    fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.set(opt::TTL, ttl)?;
        self.ttl.store(ttl, Ordering::Relaxed);
        Ok(())
    }

    fn recv(&self, buf: &mut [u8], flags: u32) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut head = self.head(op::RECV, self.read_ns.load(Ordering::Relaxed));
        head.flags |= flags;
        head.len = buf.len().min(DATA_MAX) as u32;
        let data = request(head, &[], head.len as usize)?;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }

    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let head = self.head(op::SEND, self.write_ns.load(Ordering::Relaxed));
        let b = request(head, &buf[..buf.len().min(DATA_MAX)], 8)?;
        Ok(u32_at(&b, 0)? as usize)
    }

    fn recv_from(&self, buf: &mut [u8], flags: u32) -> io::Result<(usize, SocketAddr)> {
        let mut head = self.head(op::RECV_FROM, self.read_ns.load(Ordering::Relaxed));
        head.flags |= flags;
        head.len = buf.len().min(DATA_MAX) as u32;
        let b = request(head, &[], 8 + head.len as usize)?;
        let from = addr_at(&b, 0)?;
        let data = b.get(8..).unwrap_or(&[]);
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok((n, from))
    }

    fn send_to(&self, buf: &[u8], to: SocketAddrV4) -> io::Result<usize> {
        if buf.len() > DATA_MAX {
            return Err(io::const_error!(io::ErrorKind::InvalidInput, "datagram too large"));
        }
        let mut head = self.head(op::SEND_TO, self.write_ns.load(Ordering::Relaxed));
        head.addr = to.ip().octets();
        head.port = to.port();
        let b = request(head, buf, 8)?;
        Ok(u32_at(&b, 0)? as usize)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.simple(op::CLOSE);
    }
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("Socket");
        d.field("id", &self.id);
        if let Ok((local, peer)) = self.addrs() {
            d.field("addr", &local).field("peer", &peer);
        }
        d.finish()
    }
}

pub struct TcpStream(Arc<Inner>);

impl TcpStream {
    fn connect_one(addr: &SocketAddr, timeout_ns: u64) -> io::Result<TcpStream> {
        let a = v4(addr)?;
        let head = Head {
            op: op::TCP_CONNECT,
            timeout_ns,
            addr: a.ip().octets(),
            port: a.port(),
            ..Head::default()
        };
        let b = request(head, &[], 8)?;
        Ok(TcpStream(Inner::new(u32_at(&b, 0)?)))
    }

    pub fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<TcpStream> {
        each_addr(addr, |a| Self::connect_one(a, 0))
    }

    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
        Self::connect_one(addr, ns(Some(timeout))?)
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.read_ns.store(ns(t)?, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.write_ns.store(ns(t)?, Ordering::Relaxed);
        Ok(())
    }

    pub fn read_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(duration(self.0.read_ns.load(Ordering::Relaxed)))
    }

    pub fn write_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(duration(self.0.write_ns.load(Ordering::Relaxed)))
    }

    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf, flag::PEEK)
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf, 0)
    }

    pub fn read_buf(&self, cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        io::default_read_buf(|buf| self.read(buf), cursor)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        io::default_read_vectored(|b| self.read(b), bufs)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.send(buf)
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        io::default_write_vectored(|b| self.write(b), bufs)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.addrs().map(|(_, p)| p)
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.addrs().map(|(l, _)| l)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let flags = match how {
            Shutdown::Read => shut::READ,
            Shutdown::Write => shut::WRITE,
            Shutdown::Both => shut::READ | shut::WRITE,
        };
        request(Head { op: op::SHUTDOWN, socket: self.0.id, flags, ..Head::default() }, &[], 0)
            .map(drop)
    }

    pub fn duplicate(&self) -> io::Result<TcpStream> {
        Ok(TcpStream(Arc::clone(&self.0)))
    }

    pub fn set_linger(&self, _: Option<Duration>) -> io::Result<()> {
        unsupported()
    }

    pub fn linger(&self) -> io::Result<Option<Duration>> {
        Ok(None)
    }

    pub fn set_keepalive(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn keepalive(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.0.set(opt::NODELAY, u32::from(nodelay))?;
        self.0.nodelay.store(nodelay, Ordering::Relaxed);
        Ok(())
    }

    pub fn nodelay(&self) -> io::Result<bool> {
        Ok(self.0.nodelay.load(Ordering::Relaxed))
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_ttl(ttl)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        Ok(self.0.ttl.load(Ordering::Relaxed))
    }

    pub fn set_hop_limit_v6(&self, _: u8) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn hop_limit_v6(&self) -> io::Result<u8> {
        Err(NO_IPV6)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        Ok(None)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.nonblocking.store(nonblocking, Ordering::Relaxed);
        Ok(())
    }
}

impl fmt::Debug for TcpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub struct TcpListener(Arc<Inner>);

impl TcpListener {
    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener> {
        each_addr(addr, |a| {
            let a = v4(a)?;
            let head = Head {
                op: op::TCP_LISTEN,
                addr: a.ip().octets(),
                port: a.port(),
                ..Head::default()
            };
            let b = request(head, &[], 8)?;
            Ok(TcpListener(Inner::new(u32_at(&b, 0)?)))
        })
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.addrs().map(|(l, _)| l)
    }

    pub fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let b = request(self.0.head(op::ACCEPT, 0), &[], 16)?;
        Ok((TcpStream(Inner::new(u32_at(&b, 0)?)), addr_at(&b, 4)?))
    }

    pub fn duplicate(&self) -> io::Result<TcpListener> {
        Ok(TcpListener(Arc::clone(&self.0)))
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_ttl(ttl)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        Ok(self.0.ttl.load(Ordering::Relaxed))
    }

    pub fn set_hop_limit_v6(&self, _: u8) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn hop_limit_v6(&self) -> io::Result<u8> {
        Err(NO_IPV6)
    }

    pub fn set_only_v6(&self, _: bool) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn only_v6(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        Ok(None)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.nonblocking.store(nonblocking, Ordering::Relaxed);
        Ok(())
    }
}

impl fmt::Debug for TcpListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub struct UdpSocket(Arc<Inner>);

impl UdpSocket {
    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<UdpSocket> {
        each_addr(addr, |a| {
            let a = v4(a)?;
            let head = Head {
                op: op::UDP_BIND,
                addr: a.ip().octets(),
                port: a.port(),
                ..Head::default()
            };
            let b = request(head, &[], 8)?;
            Ok(UdpSocket(Inner::new(u32_at(&b, 0)?)))
        })
    }

    fn connected(&self) -> io::Result<SocketAddrV4> {
        self.0
            .peer
            .lock()
            .ok()
            .and_then(|p| *p)
            .ok_or(io::const_error!(io::ErrorKind::NotConnected, "UDP socket not connected"))
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.connected().map(SocketAddr::V4)
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.addrs().map(|(l, _)| l)
    }

    pub fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.0.recv_from(buf, 0)
    }

    pub fn peek_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.0.recv_from(buf, flag::PEEK)
    }

    pub fn send_to(&self, buf: &[u8], to: &SocketAddr) -> io::Result<usize> {
        self.0.send_to(buf, v4(to)?)
    }

    pub fn duplicate(&self) -> io::Result<UdpSocket> {
        Ok(UdpSocket(Arc::clone(&self.0)))
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.read_ns.store(ns(t)?, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.write_ns.store(ns(t)?, Ordering::Relaxed);
        Ok(())
    }

    pub fn read_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(duration(self.0.read_ns.load(Ordering::Relaxed)))
    }

    pub fn write_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(duration(self.0.write_ns.load(Ordering::Relaxed)))
    }

    pub fn set_broadcast(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn broadcast(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn set_multicast_loop_v4(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn multicast_loop_v4(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn set_multicast_ttl_v4(&self, _: u32) -> io::Result<()> {
        unsupported()
    }

    pub fn multicast_ttl_v4(&self) -> io::Result<u32> {
        unsupported()
    }

    pub fn set_multicast_loop_v6(&self, _: bool) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn multicast_loop_v6(&self) -> io::Result<bool> {
        Err(NO_IPV6)
    }

    pub fn join_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> {
        unsupported()
    }

    pub fn join_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn leave_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> {
        unsupported()
    }

    pub fn leave_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_ttl(ttl)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        Ok(self.0.ttl.load(Ordering::Relaxed))
    }

    pub fn set_hop_limit_v6(&self, _: u8) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn hop_limit_v6(&self) -> io::Result<u8> {
        Err(NO_IPV6)
    }

    pub fn set_multicast_hop_limit_v6(&self, _: u8) -> io::Result<()> {
        Err(NO_IPV6)
    }

    pub fn multicast_hop_limit_v6(&self) -> io::Result<u8> {
        Err(NO_IPV6)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        Ok(None)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.nonblocking.store(nonblocking, Ordering::Relaxed);
        Ok(())
    }

    /// Datagrams from the connected peer only (others are dropped).
    fn recv_peer(&self, buf: &mut [u8], flags: u32) -> io::Result<usize> {
        let peer = SocketAddr::V4(self.connected()?);
        loop {
            let (n, from) = self.0.recv_from(buf, flags)?;
            if from == peer {
                return Ok(n);
            }
            if flags & flag::PEEK != 0 {
                // Take the stranger's datagram off the queue.
                self.0.recv_from(&mut [], 0)?;
            }
        }
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.recv_peer(buf, 0)
    }

    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.recv_peer(buf, flag::PEEK)
    }

    pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.send_to(buf, self.connected()?)
    }

    pub fn connect<A: ToSocketAddrs>(&self, addr: A) -> io::Result<()> {
        each_addr(addr, |a| {
            let a = v4(a)?;
            if let Ok(mut p) = self.0.peer.lock() {
                *p = Some(a);
            }
            Ok(())
        })
    }
}

impl fmt::Debug for UdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub struct LookupHost(IntoIter<SocketAddr>);

impl Iterator for LookupHost {
    type Item = SocketAddr;
    fn next(&mut self) -> Option<SocketAddr> {
        self.0.next()
    }
}

pub fn lookup_host(host: &str, port: u16) -> io::Result<LookupHost> {
    if host.len() > 253 {
        return Err(io::const_error!(io::ErrorKind::InvalidInput, "host name too long"));
    }
    let b = request(Head { op: op::RESOLVE, ..Head::default() }, host.as_bytes(), 4 + 4 * 64)?;
    let count = u32_at(&b, 0)? as usize;
    let addrs: Vec<SocketAddr> = (0..count)
        .filter_map(|i| b.get(4 + 4 * i..8 + 4 * i))
        .map(|a| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(a[0], a[1], a[2], a[3]), port)))
        .collect();
    Ok(LookupHost(addrs.into_iter()))
}
