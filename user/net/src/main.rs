//! `net`: the network service (M9, docs/plans/M9.md). It opens the first
//! driver of class `net` through `devmgr` (frame protocol), runs a TCP/IP
//! stack (`smoltcp`) over it, configures itself by DHCP, resolves names
//! with a small DNS client, and serves sockets to its clients
//! (`vros_abi::netproto::sock`): each client channel is a network
//! capability. One thread does everything; requests that cannot be
//! answered yet are held and answered when they can be.
//!
//! Arguments: `--dns <address>[:<port>]` uses that DNS server instead of
//! the one DHCP names. Capabilities: `connect:devmgr`, `accept`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod dns;
mod nic;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::net::Ipv4Addr;
use nic::Nic;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::{dhcpv4, tcp, udp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint, Ipv4Cidr};
use vros_block::Client;
use vros_rt::netproto::frame;
use vros_rt::netproto::sock::{DATA_MAX, HEAD, Head, flag, op, opt, shut};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, MESSAGE_BYTES_MAX, WaitResult, clock_ns, env, println, process, signal};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_ACCEPT: u64 = 0;
const KEY_NIC: u64 = 1;
const KEY_DRIVER: u64 = 2;
const KEY_CLIENT: u64 = 1 << 32;

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;
/// How long a connect may take when the caller set no timeout.
const CONNECT_NS: u64 = 75 * SECOND;
/// How long a request waits for the first DHCP lease.
const CONFIGURE_NS: u64 = 10 * SECOND;
/// Listening sockets kept ready per listener (the backlog).
const BACKLOG: usize = 4;
const TCP_RX: usize = 256 << 10;
const TCP_TX: usize = 128 << 10;
const UDP_PACKETS: usize = 64;
const UDP_BYTES: usize = 128 << 10;
/// The resolver's own UDP port (below the ephemeral range).
const DNS_PORT: u16 = 49151;
const DNS_TRIES: u32 = 3;
/// How long a failed lookup is remembered.
const NEGATIVE_NS: u64 = 5 * SECOND;
/// How long a closing TCP connection may linger before it is aborted.
const LINGER_NS: u64 = 30 * SECOND;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(e) => {
            println!("net: {e}");
            1
        }
    }
}

struct Peer {
    channel: Handle,
    name: String,
    /// The client's charge (`sock::op::CHARGE`), if it gave one.
    charge: Option<Handle>,
    /// Payload bytes received for it and sent for it.
    rx: u64,
    tx: u64,
}

enum Kind {
    Tcp(SocketHandle),
    Listener {
        port: u16,
        backlog: Vec<SocketHandle>,
    },
    Udp(SocketHandle),
}

struct Sock {
    owner: u64,
    kind: Kind,
    shut_read: bool,
    rx: u64,
    tx: u64,
}

/// A request not answered yet.
struct Held {
    client: u64,
    call: u64,
    head: Head,
    data: Vec<u8>,
    arrived: u64,
    /// 0: none.
    deadline: u64,
    /// `TCP_CONNECT`: the socket made for it.
    made: Option<u32>,
}

struct Lookup {
    id: u16,
    name: String,
    sent_at: u64,
    tries: u32,
}

struct Net {
    iface: Interface,
    sockets: SocketSet<'static>,
    nic: Option<Nic>,
    devmgr: Handle,
    reconnect_at: u64,
    waitset: Handle,
    mac: [u8; 6],
    dhcp: SocketHandle,
    lease: Option<(Ipv4Cidr, Option<Ipv4Addr>)>,
    resolver: SocketHandle,
    dns: Option<(Ipv4Addr, u16)>,
    dns_fixed: bool,
    cache: BTreeMap<String, (Result<Vec<Ipv4Addr>, Error>, u64)>,
    lookups: Vec<Lookup>,
    next_query: u16,
    peers: BTreeMap<u64, Peer>,
    next_peer: u64,
    socks: BTreeMap<u32, Sock>,
    next_sock: u32,
    next_port: u16,
    held: Vec<Held>,
    /// TCP connections closed by their owner, still finishing: handle and
    /// when to give up on them.
    closing: Vec<(SocketHandle, u64)>,
}

fn now_of(ns: u64) -> Instant {
    Instant::from_micros((ns / 1000) as i64)
}

fn ip(addr: [u8; 4]) -> Ipv4Addr {
    Ipv4Addr::from(addr)
}

fn v4(a: IpAddress) -> [u8; 4] {
    match a {
        IpAddress::Ipv4(a) => a.octets(),
    }
}

fn run() -> Result<(), String> {
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let accept = env::capability("accept").ok_or("no accept channel")?;
    let mut dns = None;
    let mut args = env::args();
    while let Some(a) = args.next() {
        if a == b"--dns"
            && let Some(v) = args.next()
        {
            dns = parse_endpoint(&String::from_utf8_lossy(v));
            if dns.is_none() {
                return Err("--dns wants <address>[:<port>]".into());
            }
        }
    }
    let waitset = sys::waitset_create().map_err(|_| "no waitset")?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(|_| "cannot wait")?;
    let mut nic = connect_nic(devmgr, waitset, clock_ns() + 10 * SECOND)?;
    let mac = nic.client.info.mac;
    let mut config = Config::new(EthernetAddress(mac).into());
    let mut seed = [0u8; 8];
    let _ = sys::random_get(&mut seed);
    config.random_seed = u64::from_le_bytes(seed);
    let iface = Interface::new(config, &mut nic, now_of(clock_ns()));
    let mut sockets = SocketSet::new(vec![]);
    let dhcp = sockets.add(dhcpv4::Socket::new());
    let mut resolver = udp::Socket::new(
        udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 16], vec![0; 8192]),
        udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 16], vec![0; 8192]),
    );
    resolver
        .bind(DNS_PORT)
        .map_err(|e| format!("resolver port: {e:?}"))?;
    let resolver = sockets.add(resolver);
    let m = mac;
    println!(
        "net: link {} on {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}{}",
        if nic.client.info.link_up {
            "up"
        } else {
            "down"
        },
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5],
        match dns {
            Some((a, p)) => format!(", DNS server {a}:{p} (fixed)"),
            None => String::new(),
        }
    );
    let mut net = Net {
        iface,
        sockets,
        nic: Some(nic),
        devmgr,
        reconnect_at: 0,
        waitset,
        mac,
        dhcp,
        lease: None,
        resolver,
        dns,
        dns_fixed: dns.is_some(),
        cache: BTreeMap::new(),
        lookups: Vec::new(),
        next_query: (u64::from_le_bytes(seed) >> 48) as u16,
        peers: BTreeMap::new(),
        next_peer: 0,
        socks: BTreeMap::new(),
        next_sock: 1,
        next_port: 49152,
        held: Vec::new(),
        closing: Vec::new(),
    };
    let mut buf = vec![0u8; HEAD + DATA_MAX];
    let mut results = [WaitResult::default(); 32];
    loop {
        net.step();
        let deadline = net.deadline();
        let n = match sys::waitset_wait(waitset, &mut results, deadline) {
            Ok(n) => n,
            Err(Error::TimedOut) => 0,
            Err(e) => return Err(format!("waitset_wait: {e:?}")),
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => net.accept(accept),
                KEY_NIC => {}
                KEY_DRIVER => net.driver_gone(),
                k => net.receive(k, &mut buf),
            }
        }
    }
}

fn parse_endpoint(s: &str) -> Option<(Ipv4Addr, u16)> {
    match s.split_once(':') {
        Some((a, p)) => Some((a.parse().ok()?, p.parse().ok()?)),
        None => Some((s.parse().ok()?, 53)),
    }
}

/// Opens the first network driver, retrying until `until`.
fn connect_nic(devmgr: Handle, waitset: Handle, until: u64) -> Result<Nic, String> {
    loop {
        let opened = process::open_device(devmgr, "net").and_then(|ch| {
            Client::<frame::Info>::connect(ch).inspect_err(|_| {
                let _ = sys::handle_close(ch);
            })
        });
        match opened {
            Ok(client) => {
                sys::waitset_add(waitset, client.complete_event(), signal::SIGNALED, KEY_NIC)
                    .and_then(|()| {
                        sys::waitset_add(waitset, client.channel(), signal::PEER_CLOSED, KEY_DRIVER)
                    })
                    .map_err(|e| format!("cannot wait for the driver: {e:?}"))?;
                return Ok(Nic::new(client));
            }
            Err(e) if clock_ns() >= until => {
                return Err(format!("no network driver: {e:?}"));
            }
            Err(_) => {
                vros_rt::thread::sleep_until(clock_ns() + 100 * MS);
            }
        }
    }
}

impl Net {
    /// Moves frames, runs the stack and answers what can be answered.
    fn step(&mut self) {
        let now = clock_ns();
        if self.nic.is_none() && self.reconnect_at <= now {
            match connect_nic(self.devmgr, self.waitset, 0) {
                Ok(n) => {
                    println!("net: driver back");
                    self.nic = Some(n);
                }
                Err(_) => self.reconnect_at = now + 250 * MS,
            }
        }
        for _ in 0..8 {
            let now = clock_ns();
            // While one client owns every socket, the stack's work is its.
            let sole = self.sole_charge();
            if let Some(c) = sole {
                let _ = sys::thread_bill_to(c);
            }
            if let Some(nic) = self.nic.as_mut() {
                nic.reap();
                self.iface.poll(now_of(now), nic, &mut self.sockets);
                nic.kick();
            }
            if sole.is_some() {
                let _ = sys::thread_bill_to(0);
            }
            self.dhcp_events();
            self.dns_answers(now);
            let progress = self.serve(now);
            self.reap_closing(now);
            if !progress {
                break;
            }
        }
    }

    /// The charge of the one client that owns every open socket, if so.
    fn sole_charge(&self) -> Option<Handle> {
        let mut owners = self.socks.values().map(|s| s.owner);
        let first = owners.next()?;
        if owners.all(|o| o == first) {
            self.peers.get(&first)?.charge
        } else {
            None
        }
    }

    /// When the loop must run again without an event.
    fn deadline(&mut self) -> u64 {
        let now = clock_ns();
        let mut at = u64::MAX;
        if self.nic.is_some() {
            if let Some(d) = self.iface.poll_delay(now_of(now), &self.sockets) {
                at = at.min(now + d.total_micros() * 1000);
            }
        } else {
            at = at.min(self.reconnect_at);
        }
        for h in &self.held {
            if h.deadline != 0 {
                at = at.min(h.deadline);
            }
            if h.head.op == op::TCP_CONNECT && h.made.is_none() {
                at = at.min(h.arrived + CONFIGURE_NS);
            }
        }
        for l in &self.lookups {
            at = at.min(l.sent_at + SECOND);
        }
        for (_, until) in &self.closing {
            at = at.min(*until);
        }
        if at == u64::MAX { 0 } else { at.max(now + 1) }
    }

    fn driver_gone(&mut self) {
        if let Some(nic) = self.nic.take() {
            let _ = sys::waitset_remove(self.waitset, KEY_NIC);
            let _ = sys::waitset_remove(self.waitset, KEY_DRIVER);
            println!(
                "net: driver gone after {} frames in, {} out; reconnecting",
                nic.rx_frames, nic.tx_frames
            );
            nic.client.close();
            self.reconnect_at = clock_ns() + 100 * MS;
        }
    }

    fn dhcp_events(&mut self) {
        let event = self.sockets.get_mut::<dhcpv4::Socket>(self.dhcp).poll();
        match event {
            Some(dhcpv4::Event::Configured(c)) => {
                self.iface.update_ip_addrs(|a| {
                    a.clear();
                    let _ = a.push(IpCidr::Ipv4(c.address));
                });
                match c.router {
                    Some(r) => {
                        let _ = self.iface.routes_mut().add_default_ipv4_route(r);
                    }
                    None => {
                        self.iface.routes_mut().remove_default_ipv4_route();
                    }
                }
                if !self.dns_fixed {
                    self.dns = c.dns_servers.first().map(|a| (*a, 53));
                }
                self.lease = Some((c.address, c.router));
                println!(
                    "net: DHCP lease {}, router {}, DNS {}",
                    c.address,
                    c.router.map_or("none".into(), |r| format!("{r}")),
                    self.dns.map_or("none".into(), |(a, p)| format!("{a}:{p}"))
                );
            }
            Some(dhcpv4::Event::Deconfigured) => {
                self.iface.update_ip_addrs(|a| a.clear());
                self.iface.routes_mut().remove_default_ipv4_route();
                if self.lease.take().is_some() {
                    println!("net: DHCP lease lost");
                }
            }
            None => {}
        }
    }

    /// Takes DNS responses, and resends or gives up on queries.
    fn dns_answers(&mut self, now: u64) {
        let mut msg = [0u8; 1500];
        loop {
            let s = self.sockets.get_mut::<udp::Socket>(self.resolver);
            let Ok((n, _)) = s.recv_slice(&mut msg) else {
                break;
            };
            let Some((id, answer)) = dns::parse(&msg[..n]) else {
                continue;
            };
            let Some(i) = self.lookups.iter().position(|l| l.id == id) else {
                continue;
            };
            let l = self.lookups.swap_remove(i);
            let entry = match answer {
                dns::Answer::Found(a, ttl) => (Ok(a), now + u64::from(ttl.max(1)) * SECOND),
                dns::Answer::NotFound => (Err(Error::NotFound), now + NEGATIVE_NS),
                dns::Answer::Failed => (Err(Error::HostUnreachable), now + NEGATIVE_NS),
            };
            self.cache.insert(l.name, entry);
        }
        let mut i = 0;
        while i < self.lookups.len() {
            if now < self.lookups[i].sent_at + SECOND {
                i += 1;
                continue;
            }
            if self.lookups[i].tries >= DNS_TRIES {
                let l = self.lookups.swap_remove(i);
                self.cache
                    .insert(l.name, (Err(Error::TimedOut), now + NEGATIVE_NS));
                continue;
            }
            let (id, name) = (self.lookups[i].id, self.lookups[i].name.clone());
            self.send_query(id, &name);
            self.lookups[i].sent_at = now;
            self.lookups[i].tries += 1;
            i += 1;
        }
    }

    fn send_query(&mut self, id: u16, name: &str) {
        let (Some((server, port)), Some(q)) = (self.dns, dns::query(id, name)) else {
            return;
        };
        let s = self.sockets.get_mut::<udp::Socket>(self.resolver);
        let _ = s.send_slice(&q, IpEndpoint::new(IpAddress::Ipv4(server), port));
    }

    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            let key = KEY_CLIENT + self.next_peer;
            self.next_peer += 1;
            if sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                key,
            )
            .is_err()
            {
                let _ = sys::handle_close(handles[0]);
                continue;
            }
            self.peers.insert(
                key,
                Peer {
                    channel: handles[0],
                    name: String::from_utf8_lossy(&name[..got.bytes]).into_owned(),
                    charge: None,
                    rx: 0,
                    tx: 0,
                },
            );
        }
    }

    /// Requests from client `key`, or its channel closed.
    fn receive(&mut self, key: u64, buf: &mut [u8]) {
        let Some(channel) = self.peers.get(&key).map(|p| p.channel) else {
            return;
        };
        let mut handles = [0 as Handle; 1];
        loop {
            // Deadline 1: already passed, so an empty channel answers at once.
            match sys::channel_recv(channel, buf, &mut handles, 1) {
                Ok(got) => {
                    let head = Head::decode(&buf[..got.bytes]);
                    if let Some(Head { op: op::CHARGE, .. }) = head
                        && got.handles == 1
                    {
                        self.set_charge(key, handles[0]);
                        let _ = reply(channel, got.call_id, Ok(Vec::new()));
                        continue;
                    }
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                    if let Some(Head { op: op::OPEN, .. }) = head {
                        let name = String::from_utf8_lossy(&buf[HEAD.min(got.bytes)..got.bytes])
                            .into_owned();
                        match self.open_for(key, &name) {
                            Ok(theirs) => {
                                let ok = 0i32.to_le_bytes();
                                if sys::channel_reply(channel, got.call_id, &ok, &[theirs]).is_err()
                                {
                                    let _ = sys::handle_close(theirs);
                                }
                            }
                            Err(e) => {
                                let _ = reply(channel, got.call_id, Err(e));
                            }
                        }
                        continue;
                    }
                    let Some(head) = head else {
                        let _ = reply(channel, got.call_id, Err(Error::InvalidArgument));
                        continue;
                    };
                    let now = clock_ns();
                    let mut deadline = if head.timeout_ns > 0 {
                        now.saturating_add(head.timeout_ns)
                    } else {
                        0
                    };
                    if head.op == op::TCP_CONNECT && deadline == 0 {
                        deadline = now + CONNECT_NS;
                    }
                    self.held.push(Held {
                        client: key,
                        call: got.call_id,
                        head,
                        data: buf[HEAD.min(got.bytes)..got.bytes].to_vec(),
                        arrived: now,
                        deadline,
                        made: None,
                    });
                }
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => return self.drop_peer(key),
            }
        }
    }

    /// A new connection for a program client `key` starts; returns the
    /// end to give it.
    fn open_for(&mut self, key: u64, name: &str) -> Result<Handle, Error> {
        let parent = self.peers.get(&key).ok_or(Error::BadHandle)?.name.clone();
        let (ours, theirs) = sys::channel_create()?;
        let new = KEY_CLIENT + self.next_peer;
        self.next_peer += 1;
        if let Err(e) = sys::waitset_add(
            self.waitset,
            ours,
            signal::READABLE | signal::PEER_CLOSED,
            new,
        ) {
            let _ = sys::handle_close(ours);
            let _ = sys::handle_close(theirs);
            return Err(e);
        }
        self.peers.insert(
            new,
            Peer {
                channel: ours,
                name: format!("{parent}/{name}"),
                charge: None,
                rx: 0,
                tx: 0,
            },
        );
        Ok(theirs)
    }

    fn set_charge(&mut self, key: u64, charge: Handle) {
        match self.peers.get_mut(&key) {
            Some(p) => {
                if let Some(old) = p.charge.replace(charge) {
                    let _ = sys::handle_close(old);
                }
            }
            None => {
                let _ = sys::handle_close(charge);
            }
        }
    }

    fn drop_peer(&mut self, key: u64) {
        let Some(peer) = self.peers.remove(&key) else {
            return;
        };
        let _ = sys::waitset_remove(self.waitset, key);
        let _ = sys::handle_close(peer.channel);
        if let Some(c) = peer.charge {
            let _ = sys::handle_close(c);
        }
        self.held.retain(|h| h.client != key);
        let ids: Vec<u32> = self
            .socks
            .iter()
            .filter(|(_, s)| s.owner == key)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.close(id, true);
        }
    }

    /// Tries every held request; true if any was answered.
    fn serve(&mut self, now: u64) -> bool {
        let mut held = core::mem::take(&mut self.held);
        let mut answered = false;
        held.retain_mut(|h| {
            let charge = self.peers.get(&h.client).and_then(|p| p.charge);
            if let Some(c) = charge {
                let _ = sys::thread_bill_to(c);
            }
            let mut outcome = self.attempt(h, now);
            if charge.is_some() {
                let _ = sys::thread_bill_to(0);
            }
            if outcome.is_none() && h.deadline != 0 && now >= h.deadline {
                if let Some(id) = h.made.take() {
                    self.close(id, true);
                }
                outcome = Some(Err(Error::TimedOut));
            }
            if outcome.is_none() && h.head.flags & flag::NONBLOCK != 0 && h.made.is_none() {
                outcome = Some(Err(Error::ShouldWait));
            }
            match outcome {
                Some(result) => {
                    if let Some(p) = self.peers.get(&h.client) {
                        let _ = reply(p.channel, h.call, result);
                    }
                    answered = true;
                    false
                }
                None => true,
            }
        });
        // Requests that arrived while serving stay after the older ones.
        held.append(&mut self.held);
        self.held = held;
        answered
    }

    fn sock(&self, h: &Held) -> Result<&Sock, Error> {
        self.socks
            .get(&h.head.socket)
            .filter(|s| s.owner == h.client)
            .ok_or(Error::BadHandle)
    }

    /// Answers `h` if it can be answered now.
    fn attempt(&mut self, h: &mut Held, now: u64) -> Option<Result<Vec<u8>, Error>> {
        let head = h.head;
        match head.op {
            op::RESOLVE => self.resolve(h, now),
            op::TCP_CONNECT => self.connect(h, now),
            op::TCP_LISTEN => Some(self.listen(h)),
            op::ACCEPT => self.accept_conn(h),
            op::SEND => self.send(h),
            op::RECV => self.recv(h),
            op::SHUTDOWN => Some(self.shutdown(h)),
            op::CLOSE => Some(match self.sock(h) {
                Ok(_) => {
                    self.close(head.socket, false);
                    Ok(Vec::new())
                }
                Err(e) => Err(e),
            }),
            op::UDP_BIND => Some(self.bind(h)),
            op::SEND_TO => self.send_to(h),
            op::RECV_FROM => self.recv_from(h),
            op::ADDRS => Some(self.addrs(h)),
            op::STATUS => Some(Ok(self.status(h.client).into_bytes())),
            op::SET => Some(self.set(h)),
            _ => Some(Err(Error::InvalidArgument)),
        }
    }

    fn resolve(&mut self, h: &Held, now: u64) -> Option<Result<Vec<u8>, Error>> {
        let Ok(name) = core::str::from_utf8(&h.data) else {
            return Some(Err(Error::InvalidArgument));
        };
        let name = dns::normal(name);
        let found = if let Ok(a) = name.parse::<Ipv4Addr>() {
            Ok(vec![a])
        } else if name == "localhost" {
            Ok(vec![Ipv4Addr::LOCALHOST])
        } else {
            match self.cache.get(&name) {
                Some((r, until)) if *until > now => r.clone(),
                _ => {
                    // No queries before the address is configured.
                    if self.lease.is_none() {
                        return (now >= h.arrived + CONFIGURE_NS)
                            .then_some(Err(Error::HostUnreachable));
                    }
                    if self.dns.is_none() {
                        return Some(Err(Error::HostUnreachable));
                    }
                    if !self.lookups.iter().any(|l| l.name == name) {
                        let id = self.next_query;
                        self.next_query = self.next_query.wrapping_add(1);
                        let Some(_) = dns::query(id, &name) else {
                            return Some(Err(Error::InvalidArgument));
                        };
                        self.send_query(id, &name);
                        self.lookups.push(Lookup {
                            id,
                            name,
                            sent_at: now,
                            tries: 1,
                        });
                    }
                    return None;
                }
            }
        };
        Some(found.map(|addrs| {
            let mut body = (addrs.len() as u32).to_le_bytes().to_vec();
            for a in addrs {
                body.extend_from_slice(&a.octets());
            }
            body
        }))
    }

    fn ephemeral(&mut self) -> u16 {
        let p = self.next_port;
        self.next_port = p.checked_add(1).unwrap_or(49152);
        p
    }

    fn add_sock(&mut self, owner: u64, kind: Kind) -> u32 {
        let id = self.next_sock;
        self.next_sock = self.next_sock.wrapping_add(1).max(1);
        self.socks.insert(
            id,
            Sock {
                owner,
                kind,
                shut_read: false,
                rx: 0,
                tx: 0,
            },
        );
        id
    }

    fn new_tcp() -> tcp::Socket<'static> {
        tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; TCP_RX]),
            tcp::SocketBuffer::new(vec![0; TCP_TX]),
        )
    }

    fn connect(&mut self, h: &mut Held, now: u64) -> Option<Result<Vec<u8>, Error>> {
        let Some(id) = h.made else {
            if self.lease.is_none() {
                return (now >= h.arrived + CONFIGURE_NS).then_some(Err(Error::HostUnreachable));
            }
            let mut s = Self::new_tcp();
            let port = self.ephemeral();
            let remote = IpEndpoint::new(IpAddress::Ipv4(ip(h.head.addr)), h.head.port);
            if let Err(e) = s.connect(self.iface.context(), remote, port) {
                return Some(Err(match e {
                    tcp::ConnectError::Unaddressable => Error::HostUnreachable,
                    tcp::ConnectError::InvalidState => Error::InvalidArgument,
                }));
            }
            let handle = self.sockets.add(s);
            h.made = Some(self.add_sock(h.client, Kind::Tcp(handle)));
            return None;
        };
        let Some(Sock {
            kind: Kind::Tcp(handle),
            ..
        }) = self.socks.get(&id)
        else {
            return Some(Err(Error::NotConnected));
        };
        match self.sockets.get::<tcp::Socket>(*handle).state() {
            tcp::State::SynSent | tcp::State::SynReceived => None,
            tcp::State::Closed => {
                h.made = None;
                self.close(id, true);
                Some(Err(Error::ConnectionRefused))
            }
            _ => {
                h.made = None;
                Some(Ok(id.to_le_bytes().to_vec()))
            }
        }
    }

    fn listen(&mut self, h: &Held) -> Result<Vec<u8>, Error> {
        let port = if h.head.port == 0 {
            self.ephemeral()
        } else {
            h.head.port
        };
        let taken = self.socks.values().any(|s| match &s.kind {
            Kind::Listener { port: p, .. } => *p == port,
            Kind::Tcp(t) => self.sockets.get::<tcp::Socket>(*t).listen_endpoint().port == port,
            Kind::Udp(_) => false,
        });
        if taken {
            return Err(Error::AddressInUse);
        }
        let endpoint = listen_endpoint(h.head.addr, port);
        let mut backlog = Vec::new();
        for _ in 0..BACKLOG {
            let mut s = Self::new_tcp();
            s.listen(endpoint).map_err(|_| Error::InvalidArgument)?;
            backlog.push(self.sockets.add(s));
        }
        let id = self.add_sock(h.client, Kind::Listener { port, backlog });
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(&port.to_le_bytes());
        Ok(body)
    }

    fn accept_conn(&mut self, h: &Held) -> Option<Result<Vec<u8>, Error>> {
        let sock = match self.sock(h) {
            Ok(s) => s,
            Err(e) => return Some(Err(e)),
        };
        let Kind::Listener { port, backlog } = &sock.kind else {
            return Some(Err(Error::InvalidArgument));
        };
        let port = *port;
        let ready = backlog.iter().position(|t| {
            !matches!(
                self.sockets.get::<tcp::Socket>(*t).state(),
                tcp::State::Listen | tcp::State::SynReceived
            )
        })?;
        let mut fresh = Self::new_tcp();
        let endpoint = self
            .sockets
            .get::<tcp::Socket>(backlog[ready])
            .listen_endpoint();
        let _ = fresh.listen(IpListenEndpoint {
            addr: endpoint.addr,
            port,
        });
        let fresh = self.sockets.add(fresh);
        let Some(Sock {
            kind: Kind::Listener { backlog, .. },
            ..
        }) = self.socks.get_mut(&h.head.socket)
        else {
            return Some(Err(Error::BadHandle));
        };
        let conn = core::mem::replace(&mut backlog[ready], fresh);
        let remote = self.sockets.get::<tcp::Socket>(conn).remote_endpoint();
        let id = self.add_sock(h.client, Kind::Tcp(conn));
        let mut body = id.to_le_bytes().to_vec();
        match remote {
            Some(r) => {
                body.extend_from_slice(&v4(r.addr));
                body.extend_from_slice(&r.port.to_le_bytes());
            }
            None => body.extend_from_slice(&[0; 6]),
        }
        Some(Ok(body))
    }

    fn tcp_of(&self, h: &Held) -> Result<SocketHandle, Error> {
        match self.sock(h)?.kind {
            Kind::Tcp(t) => Ok(t),
            _ => Err(Error::NotConnected),
        }
    }

    fn udp_of(&self, h: &Held) -> Result<SocketHandle, Error> {
        match self.sock(h)?.kind {
            Kind::Udp(u) => Ok(u),
            _ => Err(Error::InvalidArgument),
        }
    }

    fn count(&mut self, h: &Held, rx: usize, tx: usize) {
        if let Some(s) = self.socks.get_mut(&h.head.socket) {
            s.rx += rx as u64;
            s.tx += tx as u64;
        }
        if let Some(p) = self.peers.get_mut(&h.client) {
            p.rx += rx as u64;
            p.tx += tx as u64;
            if let Some(c) = p.charge {
                let _ = sys::charge_report(c, rx as u64, tx as u64);
            }
        }
    }

    fn send(&mut self, h: &Held) -> Option<Result<Vec<u8>, Error>> {
        let t = match self.tcp_of(h) {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        let s = self.sockets.get_mut::<tcp::Socket>(t);
        if !s.may_send() {
            return Some(Err(match s.state() {
                tcp::State::SynSent | tcp::State::SynReceived => return None,
                tcp::State::Closed => Error::NotConnected,
                _ => Error::PeerClosed,
            }));
        }
        if h.data.is_empty() {
            return Some(Ok(0u32.to_le_bytes().to_vec()));
        }
        match s.send_slice(&h.data) {
            Ok(0) => None,
            Ok(n) => {
                self.count(h, 0, n);
                Some(Ok((n as u32).to_le_bytes().to_vec()))
            }
            Err(_) => Some(Err(Error::NotConnected)),
        }
    }

    fn recv(&mut self, h: &Held) -> Option<Result<Vec<u8>, Error>> {
        let t = match self.tcp_of(h) {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        if self.socks.get(&h.head.socket).is_some_and(|s| s.shut_read) {
            return Some(Ok(Vec::new()));
        }
        let s = self.sockets.get_mut::<tcp::Socket>(t);
        if s.can_recv() {
            let want = (h.head.len as usize).clamp(1, DATA_MAX);
            let mut body = vec![0u8; want];
            let got = if h.head.flags & flag::PEEK != 0 {
                s.peek_slice(&mut body)
            } else {
                s.recv_slice(&mut body)
            };
            let n = got.unwrap_or(0);
            body.truncate(n);
            if h.head.flags & flag::PEEK == 0 {
                self.count(h, n, 0);
            }
            return Some(Ok(body));
        }
        match s.state() {
            tcp::State::SynSent | tcp::State::SynReceived => None,
            _ if s.may_recv() => None,
            // The peer closed (or reset): end of stream.
            _ => Some(Ok(Vec::new())),
        }
    }

    fn shutdown(&mut self, h: &Held) -> Result<Vec<u8>, Error> {
        let t = self.tcp_of(h)?;
        if h.head.flags & shut::WRITE != 0 {
            self.sockets.get_mut::<tcp::Socket>(t).close();
        }
        if h.head.flags & shut::READ != 0
            && let Some(s) = self.socks.get_mut(&h.head.socket)
        {
            s.shut_read = true;
        }
        Ok(Vec::new())
    }

    /// Closes socket `id`: a TCP connection gracefully (`abort`: at once).
    fn close(&mut self, id: u32, abort: bool) {
        let Some(s) = self.socks.remove(&id) else {
            return;
        };
        match s.kind {
            Kind::Tcp(t) => {
                let sock = self.sockets.get_mut::<tcp::Socket>(t);
                if abort {
                    sock.abort();
                } else {
                    sock.close();
                }
                self.closing.push((t, clock_ns() + LINGER_NS));
            }
            Kind::Listener { backlog, .. } => {
                for t in backlog {
                    self.sockets.remove(t);
                }
            }
            Kind::Udp(u) => {
                self.sockets.remove(u);
            }
        }
    }

    /// Frees closed connections (aborting those that linger too long).
    fn reap_closing(&mut self, now: u64) {
        let sockets = &mut self.sockets;
        self.closing.retain(|&(t, until)| {
            let s = sockets.get_mut::<tcp::Socket>(t);
            if now >= until && s.state() != tcp::State::Closed {
                s.abort();
                return true;
            }
            if matches!(s.state(), tcp::State::Closed | tcp::State::TimeWait) {
                sockets.remove(t);
                false
            } else {
                true
            }
        });
    }

    fn bind(&mut self, h: &Held) -> Result<Vec<u8>, Error> {
        let port = if h.head.port == 0 {
            self.ephemeral()
        } else {
            h.head.port
        };
        let taken = port == DNS_PORT
            || self.socks.values().any(|s| match s.kind {
                Kind::Udp(u) => self.sockets.get::<udp::Socket>(u).endpoint().port == port,
                _ => false,
            });
        if taken {
            return Err(Error::AddressInUse);
        }
        let mut s = udp::Socket::new(
            udp::PacketBuffer::new(
                vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
                vec![0; UDP_BYTES],
            ),
            udp::PacketBuffer::new(
                vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
                vec![0; UDP_BYTES],
            ),
        );
        s.bind(listen_endpoint(h.head.addr, port))
            .map_err(|_| Error::InvalidArgument)?;
        let u = self.sockets.add(s);
        let id = self.add_sock(h.client, Kind::Udp(u));
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(&port.to_le_bytes());
        Ok(body)
    }

    fn send_to(&mut self, h: &Held) -> Option<Result<Vec<u8>, Error>> {
        let u = match self.udp_of(h) {
            Ok(u) => u,
            Err(e) => return Some(Err(e)),
        };
        if self.lease.is_none() && h.head.addr != [127, 0, 0, 1] {
            return Some(Err(Error::HostUnreachable));
        }
        let to = IpEndpoint::new(IpAddress::Ipv4(ip(h.head.addr)), h.head.port);
        let s = self.sockets.get_mut::<udp::Socket>(u);
        match s.send_slice(&h.data, to) {
            Ok(()) => {
                let n = h.data.len();
                self.count(h, 0, n);
                Some(Ok((n as u32).to_le_bytes().to_vec()))
            }
            Err(udp::SendError::BufferFull) => None,
            Err(udp::SendError::Unaddressable) => Some(Err(Error::HostUnreachable)),
        }
    }

    fn recv_from(&mut self, h: &Held) -> Option<Result<Vec<u8>, Error>> {
        let u = match self.udp_of(h) {
            Ok(u) => u,
            Err(e) => return Some(Err(e)),
        };
        let s = self.sockets.get_mut::<udp::Socket>(u);
        let (payload, from) = if h.head.flags & flag::PEEK != 0 {
            let (p, m) = s.peek().ok()?;
            (p, m.endpoint)
        } else {
            let (p, m) = s.recv().ok()?;
            (p, m.endpoint)
        };
        let n = payload.len().min(h.head.len as usize).min(DATA_MAX);
        let mut body = Vec::with_capacity(8 + n);
        body.extend_from_slice(&v4(from.addr));
        body.extend_from_slice(&from.port.to_le_bytes());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&payload[..n]);
        if h.head.flags & flag::PEEK == 0 {
            self.count(h, n, 0);
        }
        Some(Ok(body))
    }

    fn addrs(&self, h: &Held) -> Result<Vec<u8>, Error> {
        let sock = self.sock(h)?;
        let me = self.iface.ipv4_addr().map_or([0; 4], |a| a.octets());
        let (local, peer) = match &sock.kind {
            Kind::Tcp(t) => {
                let s = self.sockets.get::<tcp::Socket>(*t);
                (
                    s.local_endpoint().map(|e| (v4(e.addr), e.port)),
                    s.remote_endpoint().map(|e| (v4(e.addr), e.port)),
                )
            }
            Kind::Listener { port, .. } => (Some((me, *port)), None),
            Kind::Udp(u) => {
                let e = self.sockets.get::<udp::Socket>(*u).endpoint();
                let a = e.addr.map_or(me, v4);
                (Some((a, e.port)), None)
            }
        };
        let mut body = Vec::with_capacity(16);
        for e in [local, peer] {
            let (a, p) = e.unwrap_or(([0; 4], 0));
            body.extend_from_slice(&a);
            body.extend_from_slice(&p.to_le_bytes());
            body.extend_from_slice(&[0, 0]);
        }
        Ok(body)
    }

    fn set(&mut self, h: &Held) -> Result<Vec<u8>, Error> {
        // (TCP?, handle) of every smoltcp socket behind this one.
        let parts: Vec<(bool, SocketHandle)> = match &self.sock(h)?.kind {
            Kind::Tcp(t) => vec![(true, *t)],
            Kind::Udp(u) => vec![(false, *u)],
            Kind::Listener { backlog, .. } => backlog.iter().map(|t| (true, *t)).collect(),
        };
        let value = h.head.len;
        match h.head.flags {
            opt::NODELAY => {
                for (tcp, t) in parts {
                    if !tcp {
                        return Err(Error::InvalidArgument);
                    }
                    self.sockets
                        .get_mut::<tcp::Socket>(t)
                        .set_nagle_enabled(value == 0);
                }
            }
            opt::TTL if (1..=255).contains(&value) => {
                let ttl = Some(value as u8);
                for (tcp, t) in parts {
                    if tcp {
                        self.sockets.get_mut::<tcp::Socket>(t).set_hop_limit(ttl);
                    } else {
                        self.sockets.get_mut::<udp::Socket>(t).set_hop_limit(ttl);
                    }
                }
            }
            _ => return Err(Error::InvalidArgument),
        }
        Ok(Vec::new())
    }

    /// The network panel's text. The shell (the system's own panel) sees
    /// every client; any other client sees its own sockets.
    fn status(&self, viewer: u64) -> String {
        let all = self.peers.get(&viewer).is_some_and(|p| p.name == "shell");
        let mut t = String::new();
        let m = self.mac;
        let (frames_in, frames_out) = self
            .nic
            .as_ref()
            .map_or((0, 0), |n| (n.rx_frames, n.tx_frames));
        let _ = writeln!(
            t,
            "link {} {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} frames in {frames_in} out {frames_out}",
            if self.nic.is_some() { "up" } else { "down" },
            m[0],
            m[1],
            m[2],
            m[3],
            m[4],
            m[5]
        );
        match self.lease {
            Some((a, r)) => {
                let _ = write!(t, "address {a}");
                if let Some(r) = r {
                    let _ = write!(t, " router {r}");
                }
            }
            None => t.push_str("address none (waiting for DHCP)"),
        }
        match self.dns {
            Some((a, p)) => {
                let _ = writeln!(t, " dns {a}:{p}");
            }
            None => t.push_str(" dns none\n"),
        }
        for (key, p) in self.peers.iter().filter(|(k, _)| all || **k == viewer) {
            let _ = writeln!(t, "client {} in {} out {}", p.name, p.rx, p.tx);
            for (id, s) in self.socks.iter().filter(|(_, s)| s.owner == *key) {
                let what = match &s.kind {
                    Kind::Tcp(h) => {
                        let s = self.sockets.get::<tcp::Socket>(*h);
                        match (s.local_endpoint(), s.remote_endpoint()) {
                            (Some(l), Some(r)) => format!("tcp {l} -> {r} {}", s.state()),
                            _ => format!("tcp {}", s.state()),
                        }
                    }
                    Kind::Listener { port, .. } => format!("tcp listening on {port}"),
                    Kind::Udp(u) => {
                        format!("udp {}", self.sockets.get::<udp::Socket>(*u).endpoint())
                    }
                };
                let _ = writeln!(t, "  socket {id} {what} in {} out {}", s.rx, s.tx);
            }
        }
        t
    }
}

fn listen_endpoint(addr: [u8; 4], port: u16) -> IpListenEndpoint {
    IpListenEndpoint {
        addr: (addr != [0; 4]).then(|| IpAddress::Ipv4(ip(addr))),
        port,
    }
}

/// Answers call `call`: status, then the body.
fn reply(channel: Handle, call: u64, result: Result<Vec<u8>, Error>) -> Result<(), Error> {
    let msg = match result {
        Ok(body) => {
            let mut m = Vec::with_capacity(4 + body.len());
            m.extend_from_slice(&0i32.to_le_bytes());
            m.extend_from_slice(&body[..body.len().min(MESSAGE_BYTES_MAX - 4)]);
            m
        }
        Err(e) => e.code().to_le_bytes().to_vec(),
    };
    sys::channel_reply(channel, call, &msg, &[])
}
