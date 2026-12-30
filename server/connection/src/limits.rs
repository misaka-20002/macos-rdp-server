//! How long a client may stay, as an administrator can set it for a Windows host. A while before the end, it sees a
//! warning over its desktop.

use std::time::Duration;

use link::control::Page;
use tokio::time::Instant;

/// As a Windows host does.
const WARNS: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    /// Without a key, a click or a touch.
    Idle,
    /// Since it connected.
    Session,
}

/// None is no limit.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub idle: Option<Duration>,
    pub session: Option<Duration>,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// The client sees this page.
    Warn(Page),
    End(Limit),
}

/// The time of one client.
pub struct Time {
    since: Instant,
    input: Instant,
    /// The page is on its screen.
    warned: bool,
    /// It has seen that its session ends.
    knows_end: bool,
}

impl Time {
    pub fn new() -> Self {
        Self { since: Instant::now(), input: Instant::now(), warned: false, knows_end: false }
    }

    /// The person did something. True if a warning can go away.
    pub fn input(&mut self) -> bool {
        self.input = Instant::now();
        std::mem::take(&mut self.warned)
    }

    pub fn look(&mut self, limits: &Limits) -> Option<Step> {
        let both = [(Limit::Session, limits.session, self.since), (Limit::Idle, limits.idle, self.input)];
        for (limit, most, since) in both {
            let Some(left) = most.map(|most| most.saturating_sub(since.elapsed())) else { continue };
            if left.is_zero() {
                return Some(Step::End(limit));
            }
            if left > WARNS || self.warned || (limit == Limit::Session && self.knows_end) {
                continue;
            }
            self.warned = true;
            self.knows_end |= limit == Limit::Session;
            return Some(Step::Warn(Page::Ends { idle: limit == Limit::Idle }));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::advance;

    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[tokio::test(start_paused = true)]
    async fn who_does_nothing_is_warned_and_then_leaves() {
        let limits = Limits { idle: Some(MINUTE * 10), session: None };
        let mut time = Time::new();
        advance(MINUTE * 7).await;
        assert_eq!((time.look(&limits), time.input()), (None, false));
        advance(MINUTE * 8).await;
        assert_eq!(time.look(&limits), Some(Step::Warn(Page::Ends { idle: true })));
        assert_eq!(time.look(&limits), None);
        assert!(time.input());
        assert_eq!(time.look(&limits), None);
        advance(MINUTE * 9).await;
        assert!(time.look(&limits).is_some());
        advance(MINUTE).await;
        assert_eq!(time.look(&limits), Some(Step::End(Limit::Idle)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_session_ends_whatever_the_person_does() {
        let limits = Limits { idle: None, session: Some(MINUTE * 60) };
        let mut time = Time::new();
        advance(MINUTE * 58).await;
        assert_eq!(time.look(&limits), Some(Step::Warn(Page::Ends { idle: false })));
        assert!(time.input());
        assert_eq!(time.look(&limits), None);
        advance(MINUTE * 2).await;
        assert_eq!(time.look(&limits), Some(Step::End(Limit::Session)));
        assert_eq!(Time::new().look(&Limits::default()), None);
    }
}
