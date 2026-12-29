//! (macrdp 40) A feature that fails goes missing; the session doesn't end with it.

use std::panic::{AssertUnwindSafe, catch_unwind};

/// Runs `make`, code of the optional feature `name`. `None` if it panics: the panic hook has logged where, and the
/// caller goes on without the feature. What `make` has shared with others must stay usable after a panic halfway.
pub fn optional<T>(name: &str, make: impl FnOnce() -> T) -> Option<T> {
    let made = catch_unwind(AssertUnwindSafe(make)).ok();
    if made.is_none() {
        tracing::error!("{name}: it failed to start, so it is off; everything else goes on");
    }
    made
}

#[cfg(test)]
mod tests {
    use super::optional;

    #[test]
    fn a_feature_that_panics_is_left_out() {
        assert_eq!(optional("works", || 1), Some(1));
        assert_eq!(optional::<u8>("fails", || panic!("on purpose")), None);
    }
}
