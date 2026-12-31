//! How much the pictures may take of the network, from how soon they arrive, or how soon the client confirms them if
//! nobody knows when they arrived.
//!
//! A picture that waits behind others comes late. What counts is how much later than the fastest one, so a long way to the
//! client alone changes nothing. The agent never has more than a few pictures on the way ([`link::IN_FLIGHT`]), so a slow
//! network shows in larger steps between them at first, and here in smaller pictures soon after.

use std::time::Duration;

use tokio::time::Instant;

/// Bits per second of all monitors together, at 60 pictures a second. Large ones start with more, and all can get twice
/// as much as they start with.
pub const START: u32 = 30_000_000;
const MOST_AT_START: u32 = 80_000_000;
const FOR_A_PIXEL: u64 = 8;
const LEAST: u32 = 1_000_000;
const FPS: u64 = 60;
/// How often it can change.
const PERIOD: Duration = Duration::from_millis(300);
/// Pictures that wait this long are too large, and with less than this they may grow.
const LATE: Duration = Duration::from_millis(50);
const IN_TIME: Duration = Duration::from_millis(25);
/// mstsc takes more than a second to get up to speed when a desktop starts, whatever the network.
const WARMS_UP: Duration = Duration::from_secs(2);
/// It is slow only if this many periods in a row say so: something else can hold up a few pictures.
const PERIODS: u32 = 2;
/// The fastest picture of the last one or two of these counts: the way to the client can change.
const FASTEST: Duration = Duration::from_secs(15);
/// Most clients need up to this long for a picture, besides the way there and back. More is a queue.
const DECODES: Duration = Duration::from_millis(40);
/// After this many smaller bitrates that didn't help, the client is just slower than that.
const IN_VAIN: u32 = 3;
/// Without more pictures on the way, a client this far away can't see all of them.
pub const NEAR: Duration = Duration::from_millis(33);
const MOST_AHEAD: usize = 10;

#[derive(Clone, Copy)]
pub struct Picture {
    pub sent: Instant,
    pub bytes: usize,
    pub key: bool,
}

/// What was confirmed since the last look.
#[derive(Default)]
struct Period {
    since: Option<Instant>,
    /// The last one before it, or the first picture if that was sent later.
    from: Option<Instant>,
    confirmations: u32,
    late: Duration,
    /// What the client took for them after they had arrived.
    shows: Duration,
    bytes: u64,
    /// While these were on the way.
    busy: Duration,
    /// Key frames say nothing about how large the others are.
    pictures: u64,
    in_pictures: u64,
}

pub struct Speed {
    /// To the client and back, before there was anything to wait for. None if macOS didn't say.
    round_trip: Option<Duration>,
    /// How late pictures were when they had to get smaller, and how often that didn't help.
    was_late: (Duration, u32),
    /// Periods in a row in which the pictures were too large.
    slow: u32,
    start: u32,
    bitrate: u32,
    /// Pictures from before that are as large as they were then.
    changed: Instant,
    /// The first one of this desktop, and the last one.
    first: Option<Instant>,
    confirmed: Option<Instant>,
    /// Now, and in the time before.
    fastest: (Option<Duration>, Option<Duration>),
    fastest_since: Instant,
    period: Period,
}

impl Speed {
    pub fn new(round_trip: Option<Duration>) -> Self {
        Self {
            round_trip,
            was_late: (Duration::ZERO, 0),
            slow: 0,
            start: START,
            bitrate: START,
            changed: Instant::now(),
            first: None,
            confirmed: None,
            fastest: (None, None),
            fastest_since: Instant::now(),
            period: Period::default(),
        }
    }

    /// The monitors have this many pixels.
    pub fn set_pixels(&mut self, pixels: u64) {
        let start = (pixels * FOR_A_PIXEL).clamp(START.into(), MOST_AT_START.into()) as u32;
        // What was learned about the network stays.
        if self.bitrate == self.start {
            self.bitrate = start;
        }
        self.start = start;
        self.bitrate = self.bitrate.min(start * 2);
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// How many pictures of a monitor may be on the way besides [`link::IN_FLIGHT`]. The way there and back would leave
    /// the network idle otherwise.
    pub fn ahead(&self) -> usize {
        let far = self.round_trip.unwrap_or_default().saturating_sub(NEAR);
        (far.as_millis() as usize * FPS as usize / 1000).min(MOST_AHEAD)
    }

    /// Something else is shown: what is on the way is gone.
    pub fn starts(&mut self) {
        (self.first, self.confirmed, self.period, self.slow) = (None, None, Period::default(), 0);
    }

    /// The client has confirmed these with one message, and the last one had `arrived` before. True if the bitrate changes.
    pub fn seen(&mut self, pictures: &[Picture], arrived: Option<Instant>) -> bool {
        let (Some(first), Some(last)) = (pictures.first(), pictures.last()) else { return false };
        // A client that needs long to show a picture would need as long for a smaller one.
        let now = arrived.unwrap_or_else(Instant::now).max(last.sent);
        let shows = now.elapsed();
        let took = now - last.sent;
        if now - self.fastest_since > FASTEST {
            (self.fastest, self.fastest_since) = ((None, self.fastest.0), now);
        }
        self.fastest.0 = Some(self.fastest.0.map_or(took, |fastest| fastest.min(took)));
        let known = self.round_trip.filter(|_| self.was_late.1 < IN_VAIN).map(|way| way + DECODES);
        let fastest = [self.fastest.0, self.fastest.1, known].into_iter().flatten().min().unwrap_or(took);
        let before = self.confirmed.replace(now);
        if first.sent < self.changed || now - *self.first.get_or_insert(now) < WARMS_UP {
            return false;
        }

        let period = &mut self.period;
        let since = *period.since.get_or_insert(first.sent);
        let from = *period.from.get_or_insert(before.map_or(first.sent, |before| before.max(first.sent)));
        period.confirmations += 1;
        period.late += took - fastest.min(took);
        period.shows += shows;
        let on_the_way = first.sent + fastest;
        period.busy += now.saturating_duration_since(before.map_or(on_the_way, |before| before.max(on_the_way)));
        for picture in pictures {
            period.bytes += picture.bytes as u64;
            if !picture.key {
                period.pictures += 1;
                period.in_pictures += picture.bytes as u64;
            }
        }
        if now - since < PERIOD {
            return false;
        }
        let period = std::mem::take(period);
        let late = period.late / period.confirmations;
        let through = period.bytes as f64 * 8.0 / period.busy.as_secs_f64().max(0.001);
        // It hardly rests. Otherwise there was too little to tell what gets through.
        let busy = period.busy > (now - from) / 10 * 7;
        // It still takes fewer pictures than there are.
        let full = through < f64::from(self.bitrate) * 0.75;
        if busy && (late > LATE || late > IN_TIME && full) {
            self.slow += 1;
            if self.slow < PERIODS {
                return false;
            }
            let in_vain = late > self.was_late.0 / 10 * 8;
            self.was_late = (late, if in_vain && self.was_late.0 > LATE { self.was_late.1 + 1 } else { self.was_late.1 });
            // A little less than what gets through, so that the queue goes away.
            let bitrate = f64::from(self.bitrate);
            return self.change((through * 0.85).clamp(bitrate / 2.0, bitrate));
        }
        self.slow = 0;
        self.was_late.0 = Duration::ZERO;
        // It isn't what makes the pictures small if they are smaller than they could be.
        let used = period.in_pictures * 8 * FPS > u64::from(self.bitrate) / 10 * 6 * period.pictures;
        if late > IN_TIME || period.pictures == 0 {
            return false;
        }
        if self.bitrate < self.start {
            // A quiet desktop would stay blurred otherwise.
            return self.change((f64::from(self.bitrate) * if used { 1.15 } else { 1.3 }).min(self.start.into()));
        }
        // Even larger ones may be too much for a slow client.
        used && period.shows / period.confirmations < DECODES && self.change(f64::from(self.bitrate) * 1.15)
    }

    /// The client took too long for a picture. True if the bitrate changes.
    pub fn lost(&mut self, picture: Picture) -> bool {
        // One that never confirms any says nothing about the network.
        if self.confirmed.is_none() || picture.sent < self.changed {
            return false;
        }
        self.change(f64::from(self.bitrate) / 2.0)
    }

    fn change(&mut self, bitrate: f64) -> bool {
        let bitrate = (bitrate as u32).clamp(LEAST, self.start * 2);
        // Not for every small step.
        if bitrate.abs_diff(self.bitrate) < self.bitrate / 20 {
            return false;
        }
        (self.bitrate, self.changed, self.period) = (bitrate, Instant::now(), Period::default());
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A desktop on which everything moves, over a network of so many bits a second. Pictures arrive one after the other.
    struct Network {
        speed: Speed,
        round_trip: Duration,
        bits: f64,
        /// Pictures, when they arrive, and when their confirmations come.
        on_the_way: VecDeque<(Picture, Instant, Instant)>,
        free: Instant,
        /// The client takes this long for a picture, one after the other, and somebody knows when it had arrived.
        shows: Option<Duration>,
        shown_at: Instant,
        /// The part of the bitrate that the pictures use.
        moves: f64,
        shown: u32,
    }

    impl Network {
        fn new(bits: f64, round_trip: u64) -> Self {
            let round_trip = Duration::from_millis(round_trip);
            let speed = Speed::new(Some(round_trip));
            Self { speed, round_trip, bits, on_the_way: VecDeque::new(), free: Instant::now(), shows: None, shown_at: Instant::now(), moves: 1.0, shown: 0 }
        }

        fn send(&mut self, bytes: usize, key: bool) {
            let sent = Instant::now();
            self.free = self.free.max(sent) + Duration::from_secs_f64(bytes as f64 * 8.0 / self.bits);
            let arrives = self.free + self.round_trip;
            self.shown_at = self.shown_at.max(arrives) + self.shows.unwrap_or_default();
            self.on_the_way.push_back((Picture { sent, bytes, key }, arrives, self.shown_at));
        }

        /// The longest wait of the last second.
        async fn runs(&mut self, seconds: u64) -> Duration {
            let start = Instant::now();
            let mut longest = Duration::ZERO;
            for tick in 0..seconds * 1000 {
                tokio::time::advance(Duration::from_millis(1)).await;
                while let Some((picture, arrived, _)) = self.on_the_way.pop_front_if(|(.., at)| *at <= Instant::now()) {
                    self.shown += 1;
                    if start.elapsed() > Duration::from_secs(seconds - 1) {
                        longest = longest.max(picture.sent.elapsed());
                    }
                    self.speed.seen(&[picture], self.shows.map(|_| arrived));
                }
                if tick % 17 == 0 && self.on_the_way.len() < link::IN_FLIGHT + self.speed.ahead() {
                    let bytes = f64::from(self.speed.bitrate()) * self.moves / 8.0 / FPS as f64;
                    self.send(bytes as usize, false);
                }
            }
            longest
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_pictures_get_as_large_as_the_network_can_take() {
        for (bits, round_trip) in [(4e6, 5), (4e6, 150), (15e6, 30), (15e6, 200), (45e6, 20)] {
            let mut network = Network::new(bits, round_trip);
            network.send(500_000, true);
            network.runs(20).await;
            network.shown = 0;
            let longest = network.runs(10).await.as_millis() as u64;
            let (bitrate, shown) = (f64::from(network.speed.bitrate()), network.shown);
            assert!(bitrate > bits * 0.5 && bitrate < bits * 1.75, "{bits} {round_trip}: {bitrate}");
            assert!(longest < round_trip + 200, "{bits} {round_trip}: {longest} ms");
            assert!(shown > 350, "{bits} {round_trip}: {shown} pictures in 10 s");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_client_isn_t_a_slow_network() {
        let mut network = Network::new(1e8, 10);
        network.round_trip = Duration::from_millis(130);
        network.runs(30).await;
        assert!(network.speed.bitrate() > START, "{}", network.speed.bitrate());
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_way_to_a_slow_client_counts() {
        for shows in [30, 60, 150] {
            let mut network = Network::new(1e8, 5);
            network.shows = Some(Duration::from_millis(shows));
            network.runs(30).await;
            assert!(network.speed.bitrate() >= START, "{shows}: {}", network.speed.bitrate());
            network.bits = 3e6;
            network.runs(20).await;
            // The slower the client, the fewer pictures there are, which can be larger.
            assert!(network.speed.bitrate() < START / 2, "{shows}: {}", network.speed.bitrate());
            network.bits = 1e8;
            network.runs(20).await;
            assert!(network.speed.bitrate() >= START, "{shows}: {}", network.speed.bitrate());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_fast_network_gives_more_only_when_it_is_used() {
        let mut network = Network::new(1e9, 2);
        network.moves = 0.2;
        network.runs(5).await;
        assert_eq!(network.speed.bitrate(), START);
        network.moves = 1.0;
        network.runs(5).await;
        assert!(network.speed.bitrate() > START * 2 / 10 * 9);
    }

    #[tokio::test(start_paused = true)]
    async fn something_that_holds_up_a_few_pictures_isn_t_a_slow_network() {
        for moves in [0.05, 1.0] {
            let mut network = Network::new(1e8, 5);
            network.moves = moves;
            network.runs(5).await;
            let before = network.speed.bitrate();
            network.free = Instant::now() + Duration::from_millis(400);
            network.runs(1).await;
            assert!(network.speed.bitrate() >= before / 10 * 9, "{moves}: {}", network.speed.bitrate());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_starts_slowly_isn_t_a_slow_network() {
        let mut network = Network::new(1e7, 5);
        network.send(500_000, true);
        network.runs(1).await;
        network.bits = 1e8;
        network.runs(2).await;
        assert!(network.speed.bitrate() >= START, "{}", network.speed.bitrate());
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_desktop_becomes_sharp_again() {
        let mut network = Network::new(3e6, 5);
        network.runs(5).await;
        assert!(network.speed.bitrate() < 4_500_000, "{}", network.speed.bitrate());
        (network.bits, network.moves) = (1e8, 0.05);
        network.runs(6).await;
        assert!(network.speed.bitrate() > START / 10 * 9, "{}", network.speed.bitrate());
    }

    #[test]
    fn large_monitors_get_more() {
        let mut speed = Speed::new(None);
        for (pixels, bitrate) in [(1920 * 1080, START), (2880 * 1920, 44_236_800), (2880 * 1920 + 3840 * 2160, MOST_AT_START)] {
            speed.set_pixels(pixels);
            assert_eq!(speed.bitrate(), bitrate);
        }
        // A slow network is still slow with another window.
        speed.change(5e6);
        speed.set_pixels(1920 * 1080);
        assert_eq!(speed.bitrate(), 5_000_000);
    }

    #[tokio::test(start_paused = true)]
    async fn it_follows_a_network_that_changes() {
        let mut network = Network::new(1e8, 10);
        network.runs(3).await;
        network.bits = 3e6;
        network.runs(5).await;
        assert!(network.speed.bitrate() < 4_500_000, "{}", network.speed.bitrate());
        network.bits = 1e8;
        network.runs(15).await;
        assert!(network.speed.bitrate() > START, "{}", network.speed.bitrate());
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_confirms_nothing_changes_nothing() {
        let mut speed = Speed::new(None);
        let picture = Picture { sent: Instant::now(), bytes: 1000, key: false };
        assert!(!speed.lost(picture));
        speed.seen(&[picture], None);
        assert!(speed.lost(picture));
        // Those from before this change don't count again.
        tokio::time::advance(PERIOD).await;
        assert!(!speed.lost(Picture { sent: speed.changed - PERIOD, ..picture }));
        assert_eq!((speed.bitrate(), speed.ahead()), (START / 2, 0));
    }
}
