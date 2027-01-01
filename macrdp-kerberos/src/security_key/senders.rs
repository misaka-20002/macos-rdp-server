//! Who sent a report. Every program on the Mac can open a security key, those of other people too, and macOS doesn't say
//! who a report is from. But it counts for each program that has the key open what that one has sent, and the count goes up
//! once the key has taken the report. So each report is taken alone: the next one waits until the count of this one's
//! sender has gone up.
//!
//! A program can also have its reports counted early (sent without waiting) or not at all (sent as the value of an
//! element). Browsers and ssh do neither. Such a report is refused, or it makes the counts go up at a time when they
//! can't, and then nothing that was said before counts any more.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// For the count to go up after the key has taken a report. It takes about a millisecond.
const COUNTED: Duration = Duration::from_millis(100);
/// macOS keeps the user IDs below this for itself.
const FIRST_PERSON: u32 = 500;

/// A program's connection to the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Client {
    /// Never used again for another one.
    pub id: u64,
    pub pid: i32,
    /// How many reports it has sent.
    pub sent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    /// The effective and the real one.
    pub uids: [u32; 2],
    /// Seconds and microseconds.
    pub started: (u64, u64),
}

/// What macOS says.
pub trait Mac: Send + Sync + 'static {
    /// Those that have the key open.
    fn clients(&self) -> Vec<Client>;
    fn process(&self, pid: i32) -> Option<Process>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event<R> {
    /// From the client with this ID, which may use the key.
    Report(u64, R),
    /// Earlier reports may have been somebody else's.
    Confused,
}

#[derive(Debug, PartialEq, Eq)]
enum Moved {
    Nobody,
    /// One report of this client.
    One(u64),
    More,
}

#[derive(Default)]
struct State {
    sent: HashMap<u64, u32>,
    /// Who opened it, when it was first seen. A client can outlive its process, and the process ID then become another's.
    openers: HashMap<u64, (i32, Option<Process>)>,
    /// A report was taken, and its sender isn't known yet.
    busy: bool,
}

struct Shared<M> {
    mac: M,
    /// Whose programs may use the key, besides macOS's.
    uid: u32,
    state: Mutex<State>,
    free: Condvar,
    warned: AtomicBool,
}

impl<M: Mac> Shared<M> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn meet(&self, state: &mut State, clients: &[Client]) {
        state.openers.retain(|id, _| clients.iter().any(|client| client.id == *id));
        for client in clients {
            state.openers.entry(client.id).or_insert_with(|| (client.pid, self.mac.process(client.pid)));
        }
    }

    /// Whose count has gone up since the last time.
    fn moved(&self, state: &mut State) -> Moved {
        let clients = self.mac.clients();
        self.meet(state, &clients);
        let mut moved = Moved::Nobody;
        for client in &clients {
            let more = client.sent.wrapping_sub(state.sent.get(&client.id).copied().unwrap_or(0));
            moved = match (more, moved) {
                (0, moved) => moved,
                (1, Moved::Nobody) => Moved::One(client.id),
                _ => Moved::More,
            };
        }
        state.sent = clients.iter().map(|client| (client.id, client.sent)).collect();
        moved
    }

    fn may_send(&self, state: &State, id: u64) -> bool {
        let Some(&(pid, Some(opener))) = state.openers.get(&id) else {
            return false;
        };
        opener.uids.iter().all(|&uid| uid == self.uid || uid < FIRST_PERSON) && self.mac.process(pid) == Some(opener)
    }

    /// Once the key has taken a report, whose it was. `early`: a count had gone up before that.
    fn settle<R>(&self, early: bool, report: Option<R>) -> Option<Event<R>> {
        let end = Instant::now() + COUNTED;
        let mut pause = Duration::from_micros(50);
        let (moved, allowed) = loop {
            {
                let mut state = self.state();
                let moved = self.moved(&mut state);
                if moved != Moved::Nobody || Instant::now() >= end {
                    let allowed = matches!(moved, Moved::One(id) if self.may_send(&state, id));
                    break (moved, allowed);
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(5));
        };
        match moved {
            Moved::More => Some(Event::Confused),
            _ if early => Some(Event::Confused),
            Moved::One(id) if allowed => report.map(|report| Event::Report(id, report)),
            _ => {
                self.refused("its sender is another person's program, or unknown");
                None
            }
        }
    }

    /// Once for each key, or a program could fill the log.
    fn refused(&self, why: &str) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!("security key: a report was refused: {why}");
        }
    }
}

/// Finds out whose the reports are.
pub struct Senders<M>(Arc<Shared<M>>);

impl<M> Clone for Senders<M> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<M: Mac> Senders<M> {
    pub fn new(mac: M, uid: u32) -> Self {
        let (state, free, warned) = Default::default();
        Self(Arc::new(Shared { mac, uid, state, free, warned }))
    }

    /// What macOS calls with each report, one after the other, None for one that isn't for the key. The sender waits until
    /// it returns. `events` gets what comes of it.
    pub fn receiver<R: Send + 'static>(
        &self,
        events: impl Fn(Event<R>) + Send + 'static,
    ) -> std::io::Result<impl Fn(Option<R>) + Send + 'static> {
        let (taken, reports) = mpsc::channel::<(bool, Option<R>)>();
        let shared = Arc::clone(&self.0);
        std::thread::Builder::new().name("security-key".into()).spawn(move || {
            for (early, report) in reports {
                if let Some(event) = shared.settle(early, report) {
                    events(event);
                }
                shared.state().busy = false;
                shared.free.notify_all();
            }
        })?;
        let shared = Arc::clone(&self.0);
        Ok(move |report| {
            let state = shared.state();
            let waited = shared.free.wait_timeout_while(state, COUNTED * 5, |state| state.busy);
            let (mut state, late) = waited.unwrap_or_else(PoisonError::into_inner);
            if late.timed_out() {
                return;
            }
            let early = shared.moved(&mut state) != Moved::Nobody;
            state.busy = taken.send((early, report)).is_ok();
        })
    }

    /// To be called from time to time, sooner than process IDs come round again.
    pub fn look(&self) {
        let mut state = self.0.state();
        let clients = self.0.mac.clients();
        self.0.meet(&mut state, &clients);
    }

    pub fn refused(&self, why: &str) {
        self.0.refused(why);
    }
}

#[cfg(test)]
#[path = "senders_tests.rs"]
mod tests;
