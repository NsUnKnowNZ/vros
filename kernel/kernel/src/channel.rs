//! Channels: bidirectional message pipes carrying bytes and handles
//! (ARCHITECTURE.md §6.3).
//!
//! Each endpoint has an inbox, bounded at [`QUEUE_MESSAGES`] messages or
//! [`QUEUE_BYTES`] bytes. A queued message's bytes are committed to the
//! sender's account until it is received or dropped. Every message carries
//! the sender's process and account ids, stamped here, not by the sender.
//!
//! `channel_call` registers a pending call in the caller's inbox, sends the
//! request marked with the call's id, and sleeps until a reply naming that
//! id arrives; replies go straight to the waiting caller instead of the
//! inbox. Both the request and the reply wake their receiver with a
//! hand-off, so on one CPU the server runs as soon as the caller sleeps and
//! the caller as soon as the server waits again. While a server thread
//! handles a call, its CPU time is billed to the caller's account.

use crate::account::Account;
use crate::object::Handle;
use crate::sched::{self, Thread};
use crate::wait::{Signals, WaitError, signal};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_abi::Error;
use vros_keel::sync::{SpinGuard, SpinLock};

/// Most messages queued for one endpoint.
pub const QUEUE_MESSAGES: usize = 64;
/// Most bytes queued for one endpoint.
pub const QUEUE_BYTES: usize = 256 * 1024;

/// A message in flight.
pub struct Message {
    /// The bytes.
    pub bytes: Vec<u8>,
    /// Handles moving to the receiver.
    pub handles: Vec<Handle>,
    /// Sender's process id.
    pub sender_pid: u64,
    /// Sender's account, charged for `bytes` while the message is queued.
    pub sender_account: Arc<Account>,
    /// Non-zero: a call waiting for a reply with this id.
    pub call_id: u64,
}

impl Message {
    /// A message from the current process; commits its bytes to `account`.
    pub fn new(
        bytes: Vec<u8>,
        handles: Vec<Handle>,
        sender_pid: u64,
        account: Arc<Account>,
    ) -> Result<Self, Error> {
        account.commit(bytes.len() as u64)?;
        Ok(Self {
            bytes,
            handles,
            sender_pid,
            sender_account: account,
            call_id: 0,
        })
    }
}

impl Drop for Message {
    fn drop(&mut self) {
        self.sender_account.uncommit(self.bytes.len() as u64);
    }
}

struct Pending {
    id: u64,
    thread: Arc<Thread>,
    reply: Option<Message>,
}

/// Messages for one endpoint, and the calls made from it.
struct Inbox {
    messages: VecDeque<Message>,
    bytes: usize,
    pending: Vec<Pending>,
    /// The endpoint still exists.
    open: bool,
}

impl Inbox {
    fn full_for(&self, len: usize) -> bool {
        self.messages.len() >= QUEUE_MESSAGES || self.bytes + len > QUEUE_BYTES
    }
}

struct Side {
    inbox: SpinLock<Inbox>,
    signals: Signals,
}

/// The two inboxes of a channel.
pub struct Channel {
    sides: [Side; 2],
}

/// One end of a channel.
pub struct Endpoint {
    channel: Arc<Channel>,
    side: usize,
}

/// Both inboxes of a channel, locked. Side 1's guard is the first field so
/// that it is released first: guards restore the interrupt state they
/// found, which only works if they go in the reverse order of locking.
struct Both<'a> {
    one: SpinGuard<'a, Inbox>,
    zero: SpinGuard<'a, Inbox>,
    side: usize,
}

impl Both<'_> {
    /// (This end's inbox, the peer's).
    fn parts(&mut self) -> (&mut Inbox, &mut Inbox) {
        if self.side == 0 {
            (&mut self.zero, &mut self.one)
        } else {
            (&mut self.one, &mut self.zero)
        }
    }
}

static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

/// Why a receive did not return a message.
#[derive(Debug)]
pub enum RecvError {
    /// The first message is larger than the buffers: (bytes, handles).
    TooSmall(usize, usize),
    /// Other failure.
    Failed(Error),
}

impl From<Error> for RecvError {
    fn from(e: Error) -> Self {
        RecvError::Failed(e)
    }
}

fn wait_error(e: WaitError) -> Error {
    crate::wait::to_error(e)
}

impl Endpoint {
    /// A new channel's two endpoints.
    pub fn pair() -> (Arc<Endpoint>, Arc<Endpoint>) {
        let side = || Side {
            inbox: SpinLock::new(Inbox {
                messages: VecDeque::new(),
                bytes: 0,
                pending: Vec::new(),
                open: true,
            }),
            signals: Signals::new(),
        };
        let channel = Arc::new(Channel {
            sides: [side(), side()],
        });
        for s in &channel.sides {
            s.signals.set(signal::WRITABLE);
        }
        (
            Arc::new(Endpoint {
                channel: channel.clone(),
                side: 0,
            }),
            Arc::new(Endpoint { channel, side: 1 }),
        )
    }

    fn me(&self) -> &Side {
        &self.channel.sides[self.side]
    }

    fn peer(&self) -> &Side {
        &self.channel.sides[1 - self.side]
    }

    /// This endpoint's signals (`READABLE`, `WRITABLE`, `PEER_CLOSED`).
    pub fn signals(&self) -> &Signals {
        &self.me().signals
    }

    /// Whether `other` is an end of the same channel.
    pub fn same_channel(&self, other: &Endpoint) -> bool {
        Arc::ptr_eq(&self.channel, &other.channel)
    }

    /// Both inboxes, locked in a fixed order (side 0 first, so two ends
    /// doing this at once cannot wait for each other).
    fn both(&self) -> Both<'_> {
        let zero = self.channel.sides[0].inbox.lock();
        let one = self.channel.sides[1].inbox.lock();
        Both {
            one,
            zero,
            side: self.side,
        }
    }

    /// Puts `msg` in the peer's inbox `theirs` (locked by the caller) and
    /// returns whether that filled it. Fails with `PeerClosed` or, if the
    /// inbox is full, `ShouldWait`; the message is handed back so the
    /// caller drops it (and closes its handles) outside the lock.
    fn enqueue(&self, theirs: &mut Inbox, msg: Message) -> Result<bool, (Error, Message)> {
        let len = msg.bytes.len();
        if !theirs.open {
            return Err((Error::PeerClosed, msg));
        }
        if theirs.full_for(len) {
            // Cleared under the lock, so the next `try_recv` (which sets
            // it after taking a message) cannot be missed, and a sender
            // waiting for room for a large message sleeps until a message
            // is taken instead of spinning.
            self.me().signals.clear(signal::WRITABLE);
            return Err((Error::ShouldWait, msg));
        }
        theirs.bytes += len;
        theirs.messages.push_back(msg);
        Ok(theirs.full_for(0))
    }

    /// After [`Endpoint::enqueue`], outside the lock: the signals.
    fn announce(&self, full_now: bool, handoff: bool) {
        if full_now {
            self.me().signals.clear(signal::WRITABLE);
        }
        if handoff {
            self.peer().signals.set_handoff(signal::READABLE);
        } else {
            self.peer().signals.set(signal::READABLE);
        }
    }

    /// Queues `msg` for the peer. Fails with `PeerClosed` or, if the peer's
    /// inbox is full, `ShouldWait` (the message and its handles are dropped
    /// either way). With `handoff`, a peer thread woken by it runs next here.
    pub fn send(&self, msg: Message, handoff: bool) -> Result<(), Error> {
        let queued = {
            let mut theirs = self.peer().inbox.lock();
            self.enqueue(&mut theirs, msg)
        };
        match queued {
            Ok(full_now) => {
                self.announce(full_now, handoff);
                Ok(())
            }
            Err((e, msg)) => {
                drop(msg);
                Err(e)
            }
        }
    }

    /// The calls made from the peer that still wait for a reply although
    /// their request is no longer queued here: a receiver took each and
    /// never answered (it ended). Whoever serves this end now answers them
    /// ([`Endpoint::reply`]). A call's wait and its request are registered
    /// under both inboxes' locks ([`Endpoint::call`]), and both are held
    /// here, so a call being made at this moment is either wholly seen
    /// (waiting, request queued: no orphan) or not at all.
    pub fn orphans(&self) -> Vec<u64> {
        let mut both = self.both();
        let (mine, theirs) = both.parts();
        theirs
            .pending
            .iter()
            .map(|p| p.id)
            .filter(|id| !mine.messages.iter().any(|m| m.call_id == *id))
            .collect()
    }

    /// Delivers `msg` as the reply to call `id`, made from the peer.
    /// `NotFound` if no such call is waiting (it timed out or ended).
    pub fn reply(&self, id: u64, msg: Message) -> Result<(), Error> {
        let caller = {
            let mut inbox = self.peer().inbox.lock();
            let Some(p) = inbox.pending.iter_mut().find(|p| p.id == id) else {
                drop(inbox);
                drop(msg);
                return Err(Error::NotFound);
            };
            p.reply = Some(msg);
            p.thread.clone()
        };
        sched::wake_handoff(&caller);
        Ok(())
    }

    /// Takes the first message if it fits `max_bytes` and `max_handles`.
    fn try_recv(&self, max_bytes: usize, max_handles: usize) -> Result<Option<Message>, RecvError> {
        let (msg, now_empty) = {
            let mut inbox = self.me().inbox.lock();
            let Some(first) = inbox.messages.front() else {
                drop(inbox);
                // Not nested in this inbox's lock: the peer may be taking
                // the locks the other way round.
                let open = self.peer().inbox.lock().open;
                return if open {
                    Ok(None)
                } else {
                    Err(RecvError::Failed(Error::PeerClosed))
                };
            };
            if first.bytes.len() > max_bytes || first.handles.len() > max_handles {
                return Err(RecvError::TooSmall(first.bytes.len(), first.handles.len()));
            }
            let msg = inbox.messages.pop_front();
            if let Some(m) = &msg {
                inbox.bytes -= m.bytes.len();
            }
            (msg, inbox.messages.is_empty())
        };
        if now_empty {
            self.me().signals.clear(signal::READABLE);
        }
        // There is room in this inbox again.
        self.peer().signals.set(signal::WRITABLE);
        Ok(msg)
    }

    /// Waits until a message is available (or `deadline`, TSC) and takes it.
    pub fn recv(
        &self,
        max_bytes: usize,
        max_handles: usize,
        deadline: Option<u64>,
    ) -> Result<Message, RecvError> {
        loop {
            if let Some(m) = self.try_recv(max_bytes, max_handles)? {
                return Ok(m);
            }
            self.signals()
                .wait(signal::READABLE | signal::PEER_CLOSED, deadline)
                .map_err(wait_error)?;
        }
    }

    /// Sends `msg` as a call and waits for its reply.
    pub fn call(&self, mut msg: Message, deadline: Option<u64>) -> Result<Message, Error> {
        let id = NEXT_CALL.fetch_add(1, Ordering::Relaxed);
        msg.call_id = id;
        let me = sched::current();
        // The wait is registered and the request queued in one step (see
        // `orphans`).
        let queued = {
            let mut both = self.both();
            let (mine, theirs) = both.parts();
            let queued = self.enqueue(theirs, msg);
            if queued.is_ok() {
                mine.pending.push(Pending {
                    id,
                    thread: me.clone(),
                    reply: None,
                });
            }
            queued
        };
        match queued {
            Ok(full_now) => self.announce(full_now, true),
            Err((e, msg)) => {
                drop(msg);
                return Err(e);
            }
        }
        loop {
            {
                let mut inbox = self.me().inbox.lock();
                let i = inbox.pending.iter().position(|p| p.id == id);
                if let Some(reply) = i.and_then(|i| inbox.pending[i].reply.take()) {
                    inbox.pending.retain(|p| p.id != id);
                    return Ok(reply);
                }
                sched::prepare_to_block();
            }
            let open = self.peer().inbox.lock().open;
            let stop = sched::stop_requested(&me);
            if !open || stop {
                sched::cancel_block();
                self.forget(id);
                return Err(if stop {
                    Error::TimedOut
                } else {
                    Error::PeerClosed
                });
            }
            let timed_out = sched::block_until(deadline, sched::ns_to_tsc(sched::DEFAULT_SLACK_NS));
            if timed_out {
                // A reply may have arrived just in time.
                let mut inbox = self.me().inbox.lock();
                if let Some(i) = inbox.pending.iter().position(|p| p.id == id)
                    && let Some(reply) = inbox.pending[i].reply.take()
                {
                    inbox.pending.retain(|p| p.id != id);
                    return Ok(reply);
                }
                inbox.pending.retain(|p| p.id != id);
                return Err(Error::TimedOut);
            }
        }
    }

    fn forget(&self, id: u64) {
        let gone: Vec<Pending> = {
            let mut inbox = self.me().inbox.lock();
            let (gone, keep) = core::mem::take(&mut inbox.pending)
                .into_iter()
                .partition(|p| p.id == id);
            inbox.pending = keep;
            gone
        };
        drop(gone);
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // Messages to a closed endpoint are dropped (their handles close);
        // calls waiting on the peer for a reply from here are woken.
        let messages = {
            let mut inbox = self.me().inbox.lock();
            inbox.open = false;
            inbox.bytes = 0;
            core::mem::take(&mut inbox.messages)
        };
        drop(messages);
        let callers: Vec<Arc<Thread>> = self
            .peer()
            .inbox
            .lock()
            .pending
            .iter()
            .map(|p| p.thread.clone())
            .collect();
        self.peer()
            .signals
            .update(signal::WRITABLE, signal::PEER_CLOSED);
        for t in callers {
            sched::wake(&t);
        }
    }
}
