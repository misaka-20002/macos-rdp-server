//! Pictures over UDP, as with a Windows host: a client that knows it opens a second way to the same port (MS-RDPEMT),
//! which a lost packet holds up for a shorter time than TCP. Everything else stays on TCP. If nothing gets through, the
//! pictures go back to TCP, and the client stays connected.
//!
//! Whoever opens that way has to show a number that only the client got, inside its own encrypted connection.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ironrdp_pdu::rdp::multitransport::RequestedProtocol;
use ironrdp_server::{
    tunnel_channel, CookieRegistry, ListenerConfig, MultitransportProvider, RdpServer, TunnelSender,
    UdpMultitransportListener,
};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_rustls::rustls::ServerConfig;
use tracing::{info, warn};

/// How long the client may take to confirm a picture that came over UDP.
const STUCK: Duration = Duration::from_secs(3);
/// How long nobody is offered UDP after that. Some clients end the connection when the pictures go back to TCP, and must
/// not run into it again when they come back.
const PAUSE: Duration = Duration::from_secs(10 * 60);

/// How often it looks whether pictures have arrived.
const LOOK: Duration = Duration::from_millis(5);
/// Less than two packets: the client may take its time to confirm the last one.
const LAST: i32 = 2 * 1400;
/// How many pictures it remembers.
const MOST: usize = 64;

type Trouble = Arc<Mutex<Option<Instant>>>;

/// The port, and the ways that clients have opened to it.
pub struct Udp {
    clients: CookieRegistry,
    to_clients: TunnelSender,
    trouble: Trouble,
    listener: UdpMultitransportListener,
}

struct Reliable;

impl MultitransportProvider for Reliable {
    fn requested_protocol(&self) -> RequestedProtocol {
        RequestedProtocol::UdpFecR
    }
}

impl Udp {
    pub async fn listen(address: SocketAddr, tls: Arc<ServerConfig>) -> std::io::Result<Self> {
        let clients = CookieRegistry::new();
        let (to_clients, outgoing) = tunnel_channel();
        let (config, known) = (ListenerConfig::default(), Some(clients.clone()));
        let listener = UdpMultitransportListener::bind(address, config, Some(tls), known, Some(outgoing), None, None).await?;
        Ok(Self { clients, to_clients, trouble: Trouble::default(), listener })
    }

    pub fn way(&self) -> Way {
        Way { trouble: Arc::clone(&self.trouble), udp: self.listener.waiting(), ..Way::default() }
    }

    /// Offers it to the client of this connection, unless the network is slow: there it holds up more than it helps.
    pub fn offer(&self, server: &mut RdpServer, way: &Way) {
        if lock(&self.trouble).is_some_and(|at| at.elapsed() < PAUSE) {
            info!("no UDP: nothing got through a short time ago");
            return;
        }
        server.set_multitransport_provider(Some(Box::new(Reliable)));
        server.set_multitransport_cookie_registry(Some(self.clients.clone()));
        server.set_multitransport_tunnel_sender(Some(self.to_clients.clone()));
        server.set_migrate_egfx(true);
        server.set_egfx_on_udp_handle(Some(Arc::clone(&way.over_udp)));
        server.set_demigrate_request_handle(Some(Arc::clone(&way.back)));
    }
}

/// The way that the pictures of one client take.
#[derive(Default)]
pub struct Way {
    /// Set by the server when they change to UDP.
    over_udp: Arc<AtomicBool>,
    /// Tells it to go back to TCP.
    back: Arc<AtomicBool>,
    pictures: Mutex<Pictures>,
    /// To the client and back before the login, in milliseconds. 0 if macOS doesn't say.
    round_trip: Arc<AtomicU32>,
    trouble: Trouble,
    /// How many packets over UDP wait for an answer.
    udp: Arc<AtomicUsize>,
    /// Until the client confirms them: when each was sent, and when it had arrived.
    on_the_way: Mutex<VecDeque<(u32, Instant, Option<Instant>)>>,
    sends: Notify,
}

#[derive(Default)]
struct Pictures {
    since: Option<Instant>,
    /// Sent over UDP, and not confirmed.
    unseen: VecDeque<(u32, Instant)>,
    /// The client doesn't confirm pictures.
    silent: bool,
    /// Is set while the client's window is minimized.
    minimized: Option<Arc<AtomicBool>>,
    was_minimized: bool,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many bytes the other side hasn't confirmed.
fn waiting(line: &OwnedFd) -> Option<i32> {
    let mut bytes = 0;
    #[cfg(target_os = "macos")]
    // SAFETY: the option is an int, and `size` says so.
    let failed = unsafe {
        let mut size = size_of::<libc::c_int>() as libc::socklen_t;
        libc::getsockopt(line.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NWRITE, (&raw mut bytes).cast(), &raw mut size)
    };
    #[cfg(not(target_os = "macos"))]
    // SAFETY: it writes an int.
    let failed = unsafe { libc::ioctl(line.as_raw_fd(), libc::TIOCOUTQ, &raw mut bytes) };
    (failed == 0).then_some(bytes)
}

impl Way {
    fn is_udp(&self) -> bool {
        self.over_udp.load(Ordering::Relaxed) && !self.back.load(Ordering::Relaxed)
    }

    /// Before the login: later, pictures hold up the answers.
    pub fn measure(&self, server: &mut RdpServer, stream: &TcpStream) {
        server.set_link_rtt_handle(Arc::clone(&self.round_trip));
        server.sample_link_rtt(stream);
    }

    pub fn round_trip(&self) -> Option<Duration> {
        let known = Some(self.round_trip.load(Ordering::Relaxed)).filter(|ms| *ms > 0);
        known.map(|ms| Duration::from_millis(ms.into()))
    }

    pub fn has_window(&self, minimized: Arc<AtomicBool>) {
        lock(&self.pictures).minimized = Some(minimized);
    }

    /// Finds out when pictures have arrived, from what still waits in `line`. What a client takes to show them says nothing
    /// about the network. One that is far away always has something waiting while the desktop moves: there it stays unknown.
    pub async fn watch(&self, line: Option<OwnedFd>) -> Infallible {
        let Some(line) = line else { std::future::pending().await };
        let mut looks = tokio::time::interval(LOOK);
        looks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if lock(&self.on_the_way).iter().all(|(.., arrived)| arrived.is_some()) {
                self.sends.notified().await;
            }
            looks.tick().await;
            let is_clear = if self.is_udp() { self.udp.load(Ordering::Relaxed) <= 1 } else { waiting(&line).is_some_and(|bytes| bytes < LAST) };
            if is_clear {
                self.is_clear();
            }
        }
    }

    fn is_clear(&self) {
        let now = Instant::now();
        for (_, sent, arrived) in lock(&self.on_the_way).iter_mut() {
            // One that was sent just now may not have come to the line yet.
            if arrived.is_none() && now - *sent >= LOOK {
                *arrived = Some(now);
            }
        }
    }

    pub fn has_arrived(&self, number: u32) -> bool {
        lock(&self.on_the_way).iter().any(|(sent, _, arrived)| *sent == number && arrived.is_some())
    }

    pub fn sent(&self, number: u32) {
        let mut on_the_way = lock(&self.on_the_way);
        // Not every client confirms them.
        if on_the_way.len() == MOST {
            on_the_way.pop_front();
        }
        on_the_way.push_back((number, Instant::now(), None));
        drop(on_the_way);
        self.sends.notify_one();
        if self.is_udp() {
            lock(&self.pictures).unseen.push_back((number, Instant::now()));
        }
    }

    /// When this picture had arrived, if that is known.
    pub fn seen(&self, number: u32, silent: bool) -> Option<Instant> {
        let mut pictures = lock(&self.pictures);
        pictures.silent = silent;
        while pictures.unseen.pop_front_if(|(sent, _)| silent || *sent <= number).is_some() {}
        let (mut on_the_way, mut arrived) = (lock(&self.on_the_way), None);
        while let Some((sent, _, at)) = on_the_way.pop_front_if(|(sent, ..)| silent || *sent <= number) {
            arrived = at.filter(|_| sent == number);
        }
        arrived
    }

    /// Whether the pictures have just changed back to TCP. What was on its way is lost, so everything has to be drawn
    /// again.
    pub fn changes_back(&self) -> bool {
        if !self.is_udp() {
            return false;
        }
        let mut pictures = lock(&self.pictures);
        if pictures.since.is_none() {
            info!("the pictures go over UDP");
            pictures.since = Some(Instant::now());
        }
        // mstsc shows nothing that comes over UDP after its window was minimized.
        if pictures.minimized.as_ref().is_some_and(|minimized| minimized.load(Ordering::Relaxed)) {
            pictures.was_minimized = true;
            pictures.unseen.clear();
            return false;
        }
        let stuck = !pictures.silent && pictures.unseen.front().is_some_and(|(_, at)| at.elapsed() > STUCK);
        if !stuck && !pictures.was_minimized {
            return false;
        }
        let seconds = pictures.since.map(|since| since.elapsed().as_secs());
        if stuck {
            warn!(seconds, waiting = pictures.unseen.len(), "nothing gets through over UDP: the pictures go back to TCP");
            *lock(&self.trouble) = Some(Instant::now());
        } else {
            info!(seconds, "the client's window is back: the pictures go back to TCP");
        }
        pictures.unseen.clear();
        self.back.store(true, Ordering::Relaxed);
        true
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::advance;

    use super::*;

    #[tokio::test]
    async fn pictures_arrive_when_the_other_side_has_them() {
        use std::os::fd::AsFd as _;
        use tokio::io::AsyncReadExt as _;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ours = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut theirs, _) = listener.accept().await.unwrap();
        let way = Way::default();
        let work = async {
            way.sent(1);
            ours.try_write(&[1; 1000]).unwrap();
            tokio::time::sleep(LOOK * 6).await;
            assert!(way.has_arrived(1), "nobody has to read it for that");
            // More than the other side takes before it reads. macOS lets it take more after a while.
            let mut bytes = 0;
            while tokio::time::timeout(LOOK * 20, ours.writable()).await.is_ok() {
                bytes += ours.try_write(&[2; 100_000]).unwrap_or(0);
            }
            way.sent(2);
            tokio::time::sleep(LOOK * 20).await;
            assert!(!way.has_arrived(2));
            assert!(way.seen(1, false).is_some());
            assert!(way.seen(2, false).is_none());
            way.sent(3);
            theirs.read_exact(&mut vec![0; bytes]).await.unwrap();
            tokio::time::sleep(LOOK * 20).await;
            assert!(way.seen(3, false).is_some());
        };
        tokio::select! {
            () = work => {}
            never = way.watch(ours.as_fd().try_clone_to_owned().ok()) => match never {},
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stuck_pictures_go_back_to_tcp_once() {
        let way = Way::default();
        way.sent(1);
        advance(STUCK * 2).await;
        assert!(!way.changes_back(), "they went over TCP");
        way.over_udp.store(true, Ordering::Relaxed);
        way.sent(2);
        way.sent(3);
        advance(STUCK / 2).await;
        way.seen(2, false);
        advance(STUCK / 2).await;
        assert!(!way.changes_back());
        advance(STUCK).await;
        assert!(way.changes_back());
        assert!(!way.changes_back(), "once is enough");
    }

    #[tokio::test(start_paused = true)]
    async fn a_minimized_window_confirms_nothing_and_comes_back_over_tcp() {
        let (way, minimized) = (Way::default(), Arc::new(AtomicBool::new(true)));
        way.has_window(Arc::clone(&minimized));
        way.over_udp.store(true, Ordering::Relaxed);
        way.sent(1);
        advance(STUCK * 2).await;
        assert!(!way.changes_back());
        minimized.store(false, Ordering::Relaxed);
        assert!(way.changes_back());
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_confirms_nothing_stays() {
        let way = Way::default();
        way.over_udp.store(true, Ordering::Relaxed);
        way.sent(1);
        way.seen(1, true);
        way.sent(2);
        advance(STUCK * 2).await;
        assert!(!way.changes_back());
    }
}
