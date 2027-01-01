use std::sync::atomic::AtomicU32;

use super::*;

const ME: u32 = 501;
const OTHER: u32 = 510;

/// macOS, as far as the key sees it.
#[derive(Clone, Default)]
struct Fake(Arc<FakeState>);

#[derive(Default)]
struct FakeState {
    clients: Mutex<Vec<Client>>,
    processes: Mutex<HashMap<i32, Process>>,
    asked: AtomicU32,
}

impl Mac for Fake {
    fn clients(&self) -> Vec<Client> {
        self.0.asked.fetch_add(1, Ordering::Relaxed);
        self.0.clients.lock().unwrap().clone()
    }

    fn process(&self, pid: i32) -> Option<Process> {
        self.0.processes.lock().unwrap().get(&pid).copied()
    }
}

fn process(uid: u32, started: u64) -> Process {
    Process { uids: [uid; 2], started: (started, 0) }
}

impl Fake {
    /// The process `pid` of `uid` opens the key.
    fn open(&self, id: u64, pid: i32, uid: u32) {
        self.0.processes.lock().unwrap().insert(pid, process(uid, 1));
        self.0.clients.lock().unwrap().push(Client { id, pid, sent: 0 });
    }

    fn count(&self, id: u64) {
        self.0.clients.lock().unwrap().iter_mut().find(|client| client.id == id).unwrap().sent += 1;
    }
}

struct Key {
    mac: Fake,
    senders: Senders<Fake>,
    take: Box<dyn Fn(Option<u32>) + Send>,
    events: mpsc::Receiver<Event<u32>>,
}

impl Key {
    fn new() -> Self {
        let mac = Fake::default();
        let senders = Senders::new(mac.clone(), ME);
        let (out, events) = mpsc::channel();
        let take = senders.receiver(move |event| drop(out.send(event))).unwrap();
        Self { mac, senders, take: Box::new(take), events }
    }

    /// As browsers do: counted when the key has taken it.
    fn send(&self, id: u64, report: u32) {
        (self.take)(Some(report));
        self.mac.count(id);
    }

    fn event(&self) -> Option<Event<u32>> {
        self.events.recv_timeout(COUNTED * 3).ok()
    }
}

#[test]
fn only_this_persons_programs_and_macos_may_send() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    key.mac.open(2, 12, OTHER);
    key.mac.open(3, 13, 0);
    key.send(1, 100);
    assert_eq!(key.event(), Some(Event::Report(1, 100)));
    key.send(2, 200);
    key.send(3, 300);
    assert_eq!(key.event(), Some(Event::Report(3, 300)));
    // Started by another person with more rights.
    key.mac.0.processes.lock().unwrap().insert(14, Process { uids: [0, OTHER], started: (1, 0) });
    key.mac.0.clients.lock().unwrap().push(Client { id: 4, pid: 14, sent: 0 });
    key.send(4, 400);
    key.send(1, 101);
    assert_eq!(key.event(), Some(Event::Report(1, 101)));
}

#[test]
fn two_at_the_same_time_are_told_apart() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    key.mac.open(2, 12, ME);
    let (mac, take) = (key.mac.clone(), Arc::new(Mutex::new(key.take)));
    let senders: Vec<_> = [1u64, 2]
        .into_iter()
        .map(|id| {
            let (mac, take) = (mac.clone(), Arc::clone(&take));
            std::thread::spawn(move || {
                for n in 0..200 {
                    // macOS hands them over one by one, and each sender goes on in its own time.
                    (take.lock().unwrap())(Some(id as u32 * 1000 + n));
                    if n % 7 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    mac.count(id);
                }
            })
        })
        .collect();
    senders.into_iter().for_each(|sender| sender.join().unwrap());
    for _ in 0..400 {
        match key.events.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::Report(id, report) => assert_eq!(u64::from(report / 1000), id),
            Event::Confused => panic!("nobody did anything odd"),
        }
    }
}

#[test]
fn a_report_that_is_not_counted_is_refused() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    (key.take)(Some(666));
    assert_eq!(key.event(), None);
    // It can't take the count of the next one either.
    (key.take)(Some(667));
    key.send(1, 100);
    assert_eq!(key.event(), Some(Event::Report(1, 100)));
}

#[test]
fn a_report_that_is_counted_early_passes_for_nobody_elses() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    key.mac.open(2, 12, OTHER);
    // Before the key has it.
    key.mac.count(2);
    (key.take)(Some(200));
    assert_eq!(key.event(), Some(Event::Confused));

    // In the moment between: this person's report passes for the other's, and is refused. The other's would pass for this
    // person's, but by then the counts give it away.
    (key.take)(Some(100));
    key.mac.count(2);
    assert_eq!(key.event(), None);
    key.mac.count(1);
    (key.take)(Some(200));
    assert_eq!(key.event(), Some(Event::Confused));

    // Both at once.
    (key.take)(Some(100));
    key.mac.0.clients.lock().unwrap().iter_mut().for_each(|client| client.sent += 1);
    assert_eq!(key.event(), Some(Event::Confused));
    key.send(1, 101);
    assert_eq!(key.event(), Some(Event::Report(1, 101)));
}

#[test]
fn a_process_id_that_became_anothers_opens_nothing() {
    let key = Key::new();
    key.mac.open(1, 11, OTHER);
    key.senders.look();
    // The other person's process has passed its connection on and ended.
    key.mac.0.processes.lock().unwrap().insert(11, process(ME, 2));
    key.send(1, 200);
    assert_eq!(key.event(), None);
    // The same for a program of this person, which nobody can vouch for then.
    key.mac.open(2, 12, ME);
    key.senders.look();
    key.mac.0.processes.lock().unwrap().insert(12, process(ME, 2));
    key.send(2, 100);
    assert_eq!(key.event(), None);
}

#[test]
fn what_is_not_for_the_key_changes_nothing() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    (key.take)(None);
    key.mac.count(1);
    // Nor does looking from time to time take a count away.
    (key.take)(Some(100));
    key.mac.count(1);
    key.senders.look();
    assert_eq!(key.event(), Some(Event::Report(1, 100)));
}

/// Nobody is asked anything while nothing is sent.
#[test]
fn an_idle_key_costs_nothing() {
    let key = Key::new();
    key.mac.open(1, 11, ME);
    key.send(1, 100);
    key.event().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let asked = key.mac.0.asked.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(key.mac.0.asked.load(Ordering::Relaxed), asked);
}
