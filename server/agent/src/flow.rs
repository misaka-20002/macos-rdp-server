//! Holds pictures back while the client has enough of them on the way.

use std::time::Duration;

use link::IN_FLIGHT;
use tokio::time::Instant;

/// The connection service answers for every picture within a second, whether the client has seen it or not. After this
/// long, a picture or its answer was lost.
const LOST: Duration = Duration::from_secs(2);

/// Each function gives the picture to send now, if there is one.
pub struct Flow<P> {
    in_flight: usize,
    /// The newest picture that had to wait.
    waiting: Option<P>,
    sent: Instant,
}

impl<P> Default for Flow<P> {
    fn default() -> Self {
        Self { in_flight: 0, waiting: None, sent: Instant::now() }
    }
}

impl<P> Flow<P> {
    pub fn picture(&mut self, picture: P) -> Option<P> {
        if self.in_flight >= IN_FLIGHT {
            self.waiting = Some(picture);
            return None;
        }
        self.waiting = None;
        self.in_flight += 1;
        self.sent = Instant::now();
        Some(picture)
    }

    /// The last one needn't be sent.
    pub fn not_sent(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// The client has enough of them for now.
    pub fn is_full(&self) -> bool {
        self.in_flight >= IN_FLIGHT || self.waiting.is_some()
    }

    pub fn seen(&mut self) -> Option<P> {
        self.in_flight = self.in_flight.saturating_sub(1);
        let picture = self.waiting.take()?;
        self.picture(picture)
    }

    /// To be asked now and then: without this, a lost answer would stop the picture for good.
    pub fn lost(&mut self) -> Option<P> {
        if self.waiting.is_none() || self.sent.elapsed() < LOST {
            return None;
        }
        self.in_flight = 0;
        self.seen()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_newest_picture_waits_until_the_client_has_seen_one() {
        let mut flow = Flow::default();
        let sent: Vec<_> = (0..6).filter_map(|n| flow.picture(n)).collect();
        assert_eq!(sent, [0, 1, 2]);
        assert_eq!((flow.seen(), flow.seen()), (Some(5), None));
        assert_eq!((flow.picture(6), flow.picture(7)), (Some(6), None));
        assert!(flow.is_full());
        assert_eq!(flow.seen(), Some(7));
        flow.not_sent();
        assert!(!flow.is_full());
    }

    #[tokio::test(start_paused = true)]
    async fn lost_answers_don_t_stop_the_picture() {
        let mut flow = Flow::default();
        assert_eq!((0..3).filter_map(|n| flow.picture(n)).count(), 3);
        tokio::time::advance(LOST * 2).await;
        // Nothing has changed on the screen since.
        assert_eq!(flow.lost(), None);
        assert_eq!((flow.picture(3), flow.lost(), flow.lost()), (None, Some(3), None));
        assert_eq!(flow.picture(4), Some(4));
    }
}
