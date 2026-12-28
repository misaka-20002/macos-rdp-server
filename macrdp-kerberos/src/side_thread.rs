//! Runs a side feature (clipboard, camera, microphone, touch, drives) on a thread of its own.
//!
//! The server calls every channel's handler on the one thread that also runs the picture, the
//! mouse and the keyboard. macOS can hold a call for a long time: until someone answers a
//! permission question, or while a driver or another app hangs. A [`Side`] takes the call and
//! returns at once, so only that feature stops.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

type Job = Box<dyn FnOnce() + Send>;

/// Runs jobs one after another. Starts with the first one.
#[derive(Clone, Debug)]
pub struct SideThread(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    name: &'static str,
    /// Jobs that may wait. More are dropped, so that a stuck feature doesn't fill the memory.
    room: usize,
    jobs: OnceLock<SyncSender<Job>>,
    full: AtomicBool,
}

impl SideThread {
    pub fn new(name: &'static str, room: usize) -> Self {
        Self(Arc::new(Inner {
            name,
            room,
            jobs: OnceLock::new(),
            full: AtomicBool::new(false),
        }))
    }

    fn jobs(&self) -> &SyncSender<Job> {
        self.0.jobs.get_or_init(|| {
            let (jobs, waiting) = sync_channel(self.0.room);
            let name = self.0.name;
            let runtime = tokio::runtime::Handle::try_current().ok();
            let started = std::thread::Builder::new()
                .name(format!("macrdp-{name}"))
                .spawn(move || work(name, &waiting, runtime));
            if let Err(e) = started {
                tracing::error!("{name}: no thread for it: {e}");
            }
            jobs
        })
    }

    /// False if the job was dropped.
    fn run(&self, job: Job) -> bool {
        let name = self.0.name;
        match self.jobs().try_send(job) {
            Ok(()) => {
                self.0.full.store(false, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Full(_)) => {
                if !self.0.full.swap(true, Ordering::Relaxed) {
                    tracing::warn!("{name}: stuck or too slow, so some of it is dropped");
                }
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// For a job that mustn't be dropped, nor run here.
    fn run_surely(&self, job: Job) {
        if let Err(TrySendError::Full(job)) = self.jobs().try_send(job) {
            let jobs = self.jobs().clone();
            let _ = std::thread::Builder::new().spawn(move || jobs.send(job));
        }
    }
}

fn work(name: &str, jobs: &Receiver<Job>, runtime: Option<tokio::runtime::Handle>) {
    #[cfg(target_os = "macos")]
    crate::boost_thread_qos();
    let _runtime = runtime.as_ref().map(|r| r.enter());
    for job in jobs {
        let job = AssertUnwindSafe(job);
        #[cfg(target_os = "macos")]
        let result = catch_unwind(|| objc2::rc::autoreleasepool(|_| ({ job }.0)()));
        #[cfg(not(target_os = "macos"))]
        let result = catch_unwind(|| ({ job }.0)());
        if result.is_err() {
            tracing::error!("{name}: a call panicked");
        }
    }
}

/// A value that is only used, and dropped, on its thread.
#[derive(Debug)]
pub struct Side<T: Send + 'static> {
    thread: SideThread,
    value: Arc<Mutex<Option<T>>>,
}

impl<T: Send + 'static> Side<T> {
    pub fn new(thread: SideThread, value: T) -> Self {
        Self {
            thread,
            value: Arc::new(Mutex::new(Some(value))),
        }
    }

    /// Calls come in order. False if there was no room for this one.
    pub fn call(&self, f: impl FnOnce(&mut T) + Send + 'static) -> bool {
        let value = self.value.clone();
        self.thread.run(Box::new(move || {
            if let Some(value) = value
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
            {
                f(value);
            }
        }))
    }
}

impl<T: Send + 'static> Drop for Side<T> {
    fn drop(&mut self) {
        // Handlers are also built for connections that never sign in.
        if self.thread.0.jobs.get().is_none() {
            return;
        }
        let value = self.value.clone();
        self.thread.run_surely(Box::new(move || {
            let value = value.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(value);
        }));
    }
}

/// Runs a task on a thread of its own, for one that calls into macOS.
pub fn spawn(name: &'static str, task: impl std::future::Future<Output = ()> + Send + 'static) {
    let runtime = tokio::runtime::Handle::current();
    let started = std::thread::Builder::new()
        .name(format!("macrdp-{name}"))
        .spawn(move || runtime.block_on(task));
    if let Err(e) = started {
        tracing::error!("{name}: no thread for it: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    const SOON: Duration = Duration::from_secs(10);

    #[test]
    fn a_stuck_call_holds_up_nobody_and_the_rest_follow_in_order() {
        let side = Side::new(SideThread::new("test", 2), Vec::new());
        let (stuck, is_stuck) = channel();
        let (release, released) = channel::<()>();
        side.call(move |seen: &mut Vec<u32>| {
            stuck.send(()).unwrap();
            released.recv().unwrap();
            seen.push(0);
        });
        is_stuck.recv_timeout(SOON).unwrap();
        // Two fit; the others are dropped.
        for n in 1..=5 {
            side.call(move |seen| seen.push(n));
        }
        release.send(()).unwrap();
        let (done, result) = channel();
        // There is room again once the thread has caught up.
        let result = loop {
            let done = done.clone();
            side.call(move |seen| done.send(seen.clone()).unwrap());
            if let Ok(seen) = result.recv_timeout(Duration::from_millis(50)) {
                break seen;
            }
        };
        assert_eq!(result, [0, 1, 2]);
    }

    struct Tell(std::sync::mpsc::Sender<Option<String>>);
    impl Drop for Tell {
        fn drop(&mut self) {
            let name = std::thread::current().name().map(str::to_owned);
            let _ = self.0.send(name);
        }
    }

    #[test]
    fn the_value_is_dropped_on_its_thread_even_with_no_room_left() {
        let (tell, told) = channel();
        let side = Side::new(SideThread::new("test", 1), Tell(tell));
        let (release, released) = channel::<()>();
        side.call(move |_| released.recv().unwrap());
        side.call(|_| {});
        side.call(|_| {});
        drop(side);
        release.send(()).unwrap();
        let name = told.recv_timeout(SOON).unwrap();
        assert_eq!(name.as_deref(), Some("macrdp-test"));
    }

    #[test]
    fn a_panic_ends_only_that_call() {
        let side = Side::new(SideThread::new("test", 8), 1);
        side.call(|_| panic!("on purpose"));
        let (done, result) = channel();
        side.call(move |n| done.send(*n).unwrap());
        assert_eq!(result.recv_timeout(SOON), Ok(1));
    }
}
