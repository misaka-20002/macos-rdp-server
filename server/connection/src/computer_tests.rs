use std::cell::Cell;
use std::future::Future as _;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use super::*;

const START: u64 = 1_800_000_000;

/// How the domain misbehaves.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    Nothing,
    Silent,
    /// The change is made, but its answer is lost.
    AnswerLost,
    ChangeRefused,
}

/// A domain that has one password. Each message takes one step to get there and one to come back.
struct FakeDomain {
    password: Rc<Cell<String>>,
    fault: Fault,
    changes: usize,
}

impl FakeDomain {
    fn new(password: &str) -> Self {
        Self { password: Rc::new(Cell::new(password.to_owned())), fault: Fault::Nothing, changes: 0 }
    }

    fn password(&self) -> String {
        let password = self.password.take();
        self.password.set(password.clone());
        password
    }
}

impl Domain for FakeDomain {
    fn start(&mut self) {}

    async fn log_on(&mut self, _: &Account, password: &Password) -> Result<String, Trouble> {
        tokio::task::yield_now().await;
        if self.fault == Fault::Silent {
            return Err(Trouble::Silent("test".into()));
        }
        let right = self.password() == password.as_str();
        tokio::task::yield_now().await;
        if right { Ok("salt".into()) } else { Err(Trouble::Refused("wrong password".into())) }
    }

    async fn change(&mut self, account: &Account, new: &Password) -> Result<(), Trouble> {
        tokio::task::yield_now().await;
        if self.fault == Fault::ChangeRefused {
            return Err(Trouble::Refused("no".into()));
        }
        assert_eq!(self.password(), account.password.as_str());
        self.password.set(new.as_str().to_owned());
        self.changes += 1;
        tokio::task::yield_now().await;
        if self.fault == Fault::AnswerLost { Err(Trouble::Silent("lost".into())) } else { Ok(()) }
    }
}

/// A folder with an account that the administrator has just made.
struct Disk(PathBuf);

impl Disk {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("computer-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let disk = Self(folder);
        joining().save(&disk.path()).unwrap();
        disk
    }

    fn path(&self) -> PathBuf {
        self.0.join("computer")
    }

    fn account(&self) -> Account {
        Account::load(&self.path()).unwrap()
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn joining() -> Account {
    Account {
        name: "mac.example.com".into(),
        realm: "EXAMPLE.COM".into(),
        account: "MAC".into(),
        password: Zeroizing::new("one-time".into()),
        next: None,
        previous: None,
        changed: None,
    }
}

fn knows(account: &Account, password: &str) -> bool {
    account.password.as_str() == password || account.next.as_ref().is_some_and(|next| next.as_str() == password)
}

#[tokio::test]
async fn the_one_time_password_is_replaced_at_once_and_the_next_after_a_month() {
    let disk = Disk::new("replaced");
    let mut domain = FakeDomain::new("one-time");
    let mut account = disk.account();

    keep(&mut account, &disk.path(), &mut domain, START).await.1.unwrap();
    let first = domain.password();
    assert_ne!(first, "one-time");
    assert_eq!(disk.account().password.as_str(), first);

    keep(&mut account, &disk.path(), &mut domain, START + PASSWORD_AGE - 1).await.1.unwrap();
    assert_eq!(domain.password(), first);
    keep(&mut account, &disk.path(), &mut domain, START + PASSWORD_AGE).await.1.unwrap();
    assert_ne!(domain.password(), first);
    assert_eq!(disk.account().previous.unwrap().password.as_str(), first);
}

#[tokio::test]
async fn the_previous_password_is_forgotten_after_its_tickets() {
    let disk = Disk::new("previous");
    let mut domain = FakeDomain::new("one-time");
    let mut account = disk.account();
    keep(&mut account, &disk.path(), &mut domain, START).await.1.unwrap();

    keep(&mut account, &disk.path(), &mut domain, START + OLD_TICKETS - 1).await.1.unwrap();
    assert!(disk.account().previous.is_some());
    keep(&mut account, &disk.path(), &mut domain, START + OLD_TICKETS).await.1.unwrap();
    assert!(disk.account().previous.is_none());
}

/// Stops at each step in turn, as if the power went, and starts again from what is on disk.
#[tokio::test]
async fn whenever_it_is_interrupted_the_password_isnt_lost() {
    let mut stops = 0;
    loop {
        let disk = Disk::new("interrupted");
        let mut domain = FakeDomain::new("one-time");
        let now_there = Rc::clone(&domain.password);
        let ended = {
            let (mut account, path) = (disk.account(), disk.path());
            let mut work = pin!(keep(&mut account, &path, &mut domain, START));
            let mut ended = false;
            for _ in 0..=stops {
                ended = matches!(work.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(_));
                let password = now_there.take();
                assert!(knows(&disk.account(), &password), "after {stops} steps the disk doesn't have the password");
                now_there.set(password);
            }
            ended
        };

        let mut account = disk.account();
        let (salt, end) = keep(&mut account, &disk.path(), &mut domain, START + 1).await;
        end.unwrap();
        assert!(salt.is_some());
        assert_eq!(disk.account().password.as_str(), domain.password());
        assert!(disk.account().next.is_none());
        assert_ne!(domain.password(), "one-time");
        assert_eq!(domain.changes, 1, "after {stops} steps");
        if ended {
            assert!(stops >= 6);
            return;
        }
        stops += 1;
    }
}

#[tokio::test]
async fn a_change_whose_answer_is_lost_counts() {
    let disk = Disk::new("lost");
    let mut domain = FakeDomain::new("one-time");
    domain.fault = Fault::AnswerLost;
    let mut account = disk.account();

    keep(&mut account, &disk.path(), &mut domain, START).await.1.unwrap();

    assert_eq!(disk.account().password.as_str(), domain.password());
}

#[tokio::test]
async fn a_refused_change_leaves_the_password_that_works() {
    let disk = Disk::new("refused");
    let mut domain = FakeDomain::new("one-time");
    domain.fault = Fault::ChangeRefused;
    let mut account = disk.account();

    let (salt, end) = keep(&mut account, &disk.path(), &mut domain, START).await;
    assert!(salt.is_some());
    assert!(matches!(end, Err(Trouble::Refused(text)) if text == "no"));
    assert_eq!(account.password.as_str(), "one-time");

    let sent = disk.account().next.unwrap();
    domain.fault = Fault::Nothing;
    keep(&mut account, &disk.path(), &mut domain, START).await.1.unwrap();
    assert_eq!(domain.password(), sent.as_str());
}

#[tokio::test]
async fn while_the_domain_is_silent_nothing_is_dropped() {
    let disk = Disk::new("silent");
    let mut domain = FakeDomain::new("new");
    domain.fault = Fault::Silent;
    let mut account = Account { next: Some(Zeroizing::new("new".into())), ..joining() };
    account.save(&disk.path()).unwrap();

    let (salt, end) = keep(&mut account, &disk.path(), &mut domain, START).await;

    assert!(salt.is_none());
    assert!(matches!(end, Err(Trouble::Silent(_))));
    assert!(knows(&disk.account(), "one-time") && knows(&disk.account(), "new"));
}

#[tokio::test]
async fn nothing_is_sent_that_isnt_on_disk() {
    let disk = Disk::new("full");
    let mut domain = FakeDomain::new("one-time");
    let mut account = disk.account();

    let (salt, end) = keep(&mut account, &disk.0.join("missing/computer"), &mut domain, START).await;

    assert!(salt.is_some());
    assert!(matches!(end, Err(Trouble::Here(_))));
    assert_eq!(domain.password(), "one-time");
}

#[test]
fn a_wrong_clock_doesnt_put_the_change_off() {
    let changed = |changed| Account { changed: Some(changed), ..joining() };
    assert!(!changed(START).is_due(START));
    assert!(!changed(START + HOUR).is_due(START));
    assert!(changed(START + 100 * PASSWORD_AGE).is_due(START));
}

#[test]
fn only_its_owner_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let disk = Disk::new("mode");
    assert_eq!(fs::metadata(disk.path()).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn tickets_for_the_previous_password_are_still_good() {
    let disk = Disk::new("tickets");
    let mut account = joining();
    account.adopt(Zeroizing::new("new".into()), START);
    account.save(&disk.path()).unwrap();
    let keeper = Keeper::open(disk.path()).unwrap();
    let names = ["mac.example.com".to_owned(), "mac".to_owned()];

    let config = keeper.config_with(&names, None, Some("EXAMPLE.COMhostmac.example.com")).unwrap();

    // Two names, each with two keys.
    assert_eq!(config.server_properties.additional_service_keys.len(), 4);
    assert!(keeper.config(&["not a name".into()], None).is_err());
}

/// Takes the account's file, and changes the password twice; and and the domain controller:
/// `COMPUTER_ACCOUNT=… COMPUTER_KDC=… cargo test -p connection a_real_domain -- --ignored`
#[tokio::test]
#[ignore = "needs a domain with a computer account"]
async fn a_real_domain_takes_the_account_and_its_tickets() {
    let kdc = std::env::var("COMPUTER_KDC").unwrap();
    let mut keeper = Keeper::open(std::env::var_os("COMPUTER_ACCOUNT").unwrap().into()).unwrap();
    let names = [keeper.name().to_owned()];
    let mut domain = Controllers::new(Some(&kdc)).unwrap();

    // Before anything is known but the password.
    let config = keeper.config(&names, Some(&kdc)).unwrap();
    log_on(&keeper, &config, Client::new(&keeper, &kdc), true, None).await;

    keeper.account.changed = None;
    let (salt, end) = keep(&mut keeper.account, &keeper.path, &mut domain, now()).await;
    end.unwrap();
    let config = keeper.config_with(&names, Some(&kdc), Some(&salt.unwrap())).unwrap();
    log_on(&keeper, &config, Client::new(&keeper, &kdc), true, None).await;
    log_on(&keeper, &config, Client::new(&keeper, &kdc), false, None).await;

    // This client has its ticket before the password changes.
    let mut client = Client::new(&keeper, &kdc);
    let (token, _) = client.step(&names[0], Vec::new(), false).await;
    keeper.account.changed = None;
    let (salt, end) = keep(&mut keeper.account, &keeper.path, &mut domain, now()).await;
    end.unwrap();
    let config = keeper.config_with(&names, Some(&kdc), Some(&salt.unwrap())).unwrap();
    log_on(&keeper, &config, client, false, Some(token)).await;
}

/// The account itself: any would do.
struct Client {
    kerberos: Kerberos,
    credentials: Option<CredentialsBuffers>,
}

impl Client {
    fn new(keeper: &Keeper, kdc: &str) -> Self {
        let config = KerberosConfig::new(KdcResolution::KdcUrl(Some(kdc_url(kdc).unwrap())), "client".into());
        let credentials = properties(&keeper.account, &keeper.account.password, Arc::default()).unwrap().user;
        Self { kerberos: Kerberos::new_client_from_config(config).unwrap(), credentials }
    }

    async fn step(&mut self, name: &str, token: Vec<u8>, user_to_user: bool) -> (Vec<u8>, sspi::SecurityStatus) {
        use sspi::{BufferType::Token, ClientRequestFlags as Flags, SecurityBuffer, SspiImpl as _};

        let mut flags = Flags::MUTUAL_AUTH;
        flags.set(Flags::USE_SESSION_KEY, user_to_user);
        let target = format!("{SERVICE}/{name}");
        let mut input = [SecurityBuffer::new(token, Token)];
        let mut output = [SecurityBuffer::new(Vec::new(), Token)];
        let mut step = self
            .kerberos
            .initialize_security_context()
            .with_credentials_handle(&mut self.credentials)
            .with_context_requirements(flags)
            .with_target_data_representation(sspi::DataRepresentation::Native)
            .with_target_name(&target)
            .with_input(&mut input)
            .with_output(&mut output);
        let asks = self.kerberos.initialize_security_context_impl(&mut step).unwrap();
        let status = answer(asks).await.unwrap().status;
        let [token] = output;
        (token.buffer, status)
    }
}

async fn log_on(keeper: &Keeper, config: &KerberosServerConfig, mut client: Client, user_to_user: bool, token: Option<Vec<u8>>) {
    use sspi::{BufferType::Token, SecurityBuffer, SecurityStatus, ServerRequestFlags as Flags, SspiImpl as _};

    let config = config.clone();
    let mut credentials = config.server_properties.user.clone();
    let mut service = Kerberos::new_server_from_config(config.kerberos_config, config.server_properties).unwrap();
    let mut to_service = match token {
        Some(token) => token,
        None => client.step(keeper.name(), Vec::new(), user_to_user).await.0,
    };
    for _ in 0..4 {
        let mut input = [SecurityBuffer::new(std::mem::take(&mut to_service), Token)];
        let mut output = [SecurityBuffer::new(Vec::new(), Token)];
        let mut flags = Flags::MUTUAL_AUTH;
        flags.set(Flags::USE_SESSION_KEY, user_to_user);
        let step = service
            .accept_security_context()
            .with_credentials_handle(&mut credentials)
            .with_context_requirements(flags)
            .with_target_data_representation(sspi::DataRepresentation::Native)
            .with_input(&mut input)
            .with_output(&mut output);
        let status = answer(service.accept_security_context_impl(step).unwrap()).await.unwrap().status;
        let [token] = output;
        let client_status = if token.buffer.is_empty() {
            SecurityStatus::Ok
        } else {
            let (token, status) = client.step(keeper.name(), token.buffer, user_to_user).await;
            to_service = token;
            if to_service.is_empty() { status } else { SecurityStatus::ContinueNeeded }
        };
        if status == SecurityStatus::Ok && client_status == SecurityStatus::Ok {
            let who = service.client_principal().unwrap();
            assert_eq!(who.components(), [keeper.account.user()]);
            return;
        }
        if to_service.is_empty() {
            break;
        }
    }
    panic!("the logon doesn't end");
}
