//! How much the pictures may take of the network, from how soon the client confirms them.
//!
//! A picture that waits behind others comes late. What counts is how much later than the fastest one, so a long way to the
//! client alone changes nothing. The agent never has more than a few pictures on the way ([`link::IN_FLIGHT`]), so a slow
//! network shows in larger steps between them at first, and here in smaller pictures soon after.

use std::time::Duration;

use tokio::time::Instant;

/// Bits per second of all monitors together, at 60 pictures a second.
pub const START: u32 = 30_000_000;
const LEAST: u32 = 1_000_000;
const MOST: u32 = 60_000_000;
const FPS: u64 = 60;
/// How often it can change.
const PERIOD: Duration = Duration::from_millis(300);
/// Pictures that wait this long are too large, and with less than this they may grow.
const LATE: Duration = Duration::from_millis(50);
const IN_TIME: Duration = Duration::from_millis(25);
/// The fastest picture of the last one or two of these counts: the way to the client can change.
const FASTEST: Duration = Duration::from_secs(15);
/// Most clients need up to this long for a picture, besides the way there and back. More is a queue.
const DECODES: Duration = Duration::from_millis(40);
/// After this many smaller bitrates that didn't help, the client is just slower than that.
const IN_VAIN: u32 = 3;
/// Without more pictures on the way, a client this far away can't see all of them.
const NEAR: Duration = Duration::from_millis(33);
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
    confirmations: u32,
    late: Duration,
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
    bitrate: u32,
    /// Pictures from before that are as large as they were then.
    changed: Instant,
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
            bitrate: START,
            changed: Instant::now(),
            confirmed: None,
            fastest: (None, None),
            fastest_since: Instant::now(),
            period: Period::default(),
        }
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
        (self.confirmed, self.period) = (None, Period::default());
    }

    /// The client has confirmed these with one message. True if the bitrate changes.
    pub fn seen(&mut self, pictures: &[Picture]) -> bool {
        let (Some(first), Some(last)) = (pictures.first(), pictures.last()) else { return false };
        let now = Instant::now();
        let took = now - last.sent;
        if now - self.fastest_since > FASTEST {
            (self.fastest, self.fastest_since) = ((None, self.fastest.0), now);
        }
        self.fastest.0 = Some(self.fastest.0.map_or(took, |fastest| fastest.min(took)));
        let known = self.round_trip.filter(|_| self.was_late.1 < IN_VAIN).map(|way| way + DECODES);
        let fastest = [self.fastest.0, self.fastest.1, known].into_iter().flatten().min().unwrap_or(took);
        let before = self.confirmed.replace(now);
        if first.sent < self.changed {
            return false;
        }

        let period = &mut self.period;
        let since = *period.since.get_or_insert(first.sent);
        period.confirmations += 1;
        period.late += took - fastest.min(took);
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
        // It hardly rests, and still takes fewer pictures than there are.
        let full = period.busy > (now - since) / 10 * 7 && through < f64::from(self.bitrate) * 0.75;
        if late > LATE || late > IN_TIME && full {
            let in_vain = late > self.was_late.0 / 10 * 8;
            self.was_late = (late, if in_vain && self.was_late.0 > LATE { self.was_late.1 + 1 } else { self.was_late.1 });
            // A little less than what gets through, so that the queue goes away.
            return self.change((through * 0.85).min(f64::from(self.bitrate)));
        }
        self.was_late.0 = Duration::ZERO;
        // It isn't what makes the pictures small if they are smaller than they could be.
        let used = period.in_pictures * 8 * FPS > u64::from(self.bitrate) / 10 * 6 * period.pictures;
        if late < IN_TIME && period.pictures > 0 && used {
            return self.change(f64::from(self.bitrate) * 1.15);
        }
        false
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
        let bitrate = (bitrate as u32).clamp(LEAST, MOST);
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
        /// Pictures, and when their confirmations come.
        on_the_way: VecDeque<(Picture, Instant)>,
        free: Instant,
        /// The part of the bitrate that the pictures use.
        moves: f64,
        shown: u32,
    }

    impl Network {
        fn new(bits: f64, round_trip: u64) -> Self {
            let round_trip = Duration::from_millis(round_trip);
            let speed = Speed::new(Some(round_trip));
            Self { speed, round_trip, bits, on_the_way: VecDeque::new(), free: Instant::now(), moves: 1.0, shown: 0 }
        }

        fn send(&mut self, bytes: usize, key: bool) {
            let sent = Instant::now();
            self.free = self.free.max(sent) + Duration::from_secs_f64(bytes as f64 * 8.0 / self.bits);
            self.on_the_way.push_back((Picture { sent, bytes, key }, self.free + self.round_trip));
        }

        /// The longest wait of the last second.
        async fn runs(&mut self, seconds: u64) -> Duration {
            let start = Instant::now();
            let mut longest = Duration::ZERO;
            for tick in 0..seconds * 1000 {
                tokio::time::advance(Duration::from_millis(1)).await;
                while let Some((picture, _)) = self.on_the_way.pop_front_if(|(_, at)| *at <= Instant::now()) {
                    self.shown += 1;
                    if start.elapsed() > Duration::from_secs(seconds - 1) {
                        longest = longest.max(picture.sent.elapsed());
                    }
                    self.speed.seen(&[picture]);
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
            assert!(bitrate > bits * 0.5 && bitrate < bits * 1.5, "{bits} {round_trip}: {bitrate}");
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
    async fn a_fast_network_gives_more_only_when_it_is_used() {
        let mut network = Network::new(1e9, 2);
        network.moves = 0.2;
        network.runs(5).await;
        assert_eq!(network.speed.bitrate(), START);
        network.moves = 1.0;
        network.runs(5).await;
        assert!(network.speed.bitrate() > MOST / 10 * 9);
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
        speed.seen(&[picture]);
        assert!(speed.lost(picture));
        // Those from before this change don't count again.
        tokio::time::advance(PERIOD).await;
        assert!(!speed.lost(Picture { sent: speed.changed - PERIOD, ..picture }));
        assert_eq!((speed.bitrate(), speed.ahead()), (START / 2, 0));
    }
}
