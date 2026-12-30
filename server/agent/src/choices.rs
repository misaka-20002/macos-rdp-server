//! What this person chose for the keyboard and the wheel in the app "macOS RDP" (setup/Person.swift). It has the App ID of
//! this program, so both have the same preferences, which macOS keeps for each account.

use std::time::{Duration, Instant};

use objc2_foundation::{NSString, NSUserDefaults};
use tracing::info;

use crate::input;

/// A list of the names of options, without their "--". Missing for someone who hasn't changed anything.
const KEY: &str = "Keyboard";
const EVERY: Duration = Duration::from_secs(1);

pub struct Choices {
    /// For someone who hasn't chosen, as the options of this program say.
    usual: Vec<String>,
    /// There is a person, and not only the login window.
    own: bool,
    now: Option<Vec<String>>,
    looked: Option<Instant>,
}

impl Choices {
    pub fn new(options: &[String], own: bool) -> Self {
        let usual = options.iter().filter_map(|option| option.strip_prefix("--")).map(str::to_owned).collect();
        let mut choices = Self { usual, own, now: None, looked: None };
        choices.look();
        choices
    }

    /// Takes over what has changed. It is cheap to call this often.
    pub fn look(&mut self) {
        if self.looked.is_some_and(|looked| looked.elapsed() < EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        let chosen = self.own.then(chosen).flatten();
        let own = chosen.is_some();
        let names = chosen.unwrap_or_else(|| self.usual.clone());
        if self.now.as_ref() != Some(&names) {
            info!(own, ?names, "the keyboard and the wheel");
            apply(&names);
            self.now = Some(names);
        }
    }
}

fn chosen() -> Option<Vec<String>> {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: they have no preconditions, and any thread may use them.
        let names = unsafe { NSUserDefaults::standardUserDefaults().stringArrayForKey(&NSString::from_str(KEY)) }?;
        Some(names.iter().map(|name| name.to_string()).collect())
    })
}

/// The names are those of macrdp. Unknown ones do nothing.
fn apply(names: &[String]) {
    let on = |name: &str| names.iter().any(|one| one == name);
    input::set_map_ctrl_to_cmd(on("map-ctrl-to-cmd"));
    input::set_windows_shortcuts(on("windows-shortcuts"));
    input::set_unminimize_on_switch(on("unminimize-on-switch"));
    input::set_alt_tab_switch(on("alt-tab-switch"));
    input::set_alt_backtick_switch(on("alt-backtick-switch"));
    input::set_alt_space_spotlight(on("alt-space-spotlight"));
    input::set_alt_q_quit(on("alt-q-quit"));
    input::set_reverse_scroll(on("reverse-scroll"));
}
