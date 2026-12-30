//! A manager without a Mac, for trying the connection service with a real client: it knows `alice`, whose desktop never
//! comes, and nobody else. See ../../.claude/skills/verify.
//!
//!   fake_mac <folder of the sockets>

use anyhow::{bail, Result};
use manager::check::{Account, System};
use link::control::Places;
use manager::turns::{Facts, Person, Screen};
use manager::Card;
use tokio::net::UnixStream;

struct FakeMac;

impl Facts for FakeMac {
    fn has_card(&self, _: u32) -> bool {
        false
    }
    fn has_desktop(&self, _: u32) -> bool {
        false
    }
    fn may_confirm(&self, _: u32) -> bool {
        false
    }
}

#[async_trait::async_trait(?Send)]
impl manager::Mac for FakeMac {
    fn screen(&self) -> Option<Screen> {
        Some(Screen::LoginWindow)
    }
    fn person(&self, name: &[String], _: &str) -> Result<Person> {
        match name {
            [name] if name == "alice" => Ok(Person { uid: 501, account: name.clone(), name: "Alice".into() }),
            _ => bail!("no such account"),
        }
    }
    fn is_service(&self, _: &UnixStream) -> bool {
        true
    }
    fn agent(&self, _: &UnixStream) -> Option<u32> {
        None
    }
    async fn insert_card(&self, _: &Person) -> Result<Box<dyn Card + Send>> {
        bail!("no card")
    }
    fn may_check(&self, _: &UnixStream) -> bool {
        true
    }
    fn look(&self) -> (Result<Vec<Account>>, System) {
        (Ok(vec![]), System::default())
    }
    fn start_agent(&self, _: u32) {}
    fn end_session(&self, _: u32) {}
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).init();
    let Some(folder) = std::env::args_os().nth(1) else { bail!("fake_mac <folder>") };
    let places = Places::new(folder.as_ref());
    tokio::task::LocalSet::new().run_until(manager::run(FakeMac, &places)).await
}
