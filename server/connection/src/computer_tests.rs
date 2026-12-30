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
    /// What it says when asked for the name.
    has_name: bool,
}

impl FakeDomain {
    fn new(password: &str) -> Self {
        Self { password: Rc::new(Cell::new(password.to_owned())), fault: Fault::Nothing, changes: 0, has_name: false }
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

    async fn has_name(&mut self, account: &Account) -> Result<(), Trouble> {
        self.log_on(account, &account.password).await?;
        if self.has_name { Ok(()) } else { Err(Trouble::Refused("not yours".into())) }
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
        has_name: false,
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

const SALT: &str = "EXAMPLE.COMhostmac.example.com";

fn keytab() -> KerberosServerConfig {
    let other = Account { account: "svc-mac".into(), ..joining() };
    KerberosServerConfig {
        kerberos_config: KerberosConfig::new(KdcResolution::KdcUrl(None), "keytab".into()),
        server_properties: properties(&other, &other.password, Arc::default()).unwrap(),
    }
}

/// Whether a client would log on with the keytab.
fn uses_keytab(keeper: &Keeper) -> bool {
    let uses = keeper.config().unwrap().kerberos_config.client_computer_name == "keytab";
    assert_eq!(uses, !keeper.state().is_some_and(|state| state.in_use));
    uses
}

#[test]
fn tickets_for_the_previous_password_are_still_good() {
    let disk = Disk::new("tickets");
    let mut account = joining();
    account.adopt(Zeroizing::new("new".into()), START);
    account.save(&disk.path()).unwrap();
    let mut keeper = Keeper::open(disk.path(), None, vec![], None).unwrap();
    keeper.salt = Some(SALT.into());

    // Two names, each with two keys.
    assert_eq!(keeper.config().unwrap().server_properties.additional_service_keys.len(), 4);
    keeper.names = vec!["not a name".into()];
    assert!(keeper.config().is_err());
}

#[tokio::test]
async fn whoever_has_the_name_in_the_domain_is_used() {
    let disk = Disk::new("name");
    let mut domain = FakeDomain::new("one-time");
    let mut keeper = Keeper::open(disk.path(), Some(keytab()), vec![], None).unwrap();
    assert!(uses_keytab(&keeper));
    keeper.look(&mut domain, START).await;
    keeper.look(&mut domain, START + 60).await;
    assert!(uses_keytab(&keeper));

    domain.has_name = true;
    keeper.look(&mut domain, START + 120).await;
    assert!(!uses_keytab(&keeper));
    let old = keytab().kerberos_config.client_computer_name;
    assert!(keeper.names().contains(&old), "clients go on using the keytab's name");
    // Also after a restart while the domain is silent.
    assert!(!uses_keytab(&Keeper::open(disk.path(), Some(keytab()), vec![], None).unwrap()));
    domain.fault = Fault::Silent;
    keeper.look(&mut domain, START + 180).await;
    keeper.look(&mut domain, START + 240).await;
    assert!(!uses_keytab(&keeper));

    // The administrator takes the name back.
    (domain.fault, domain.has_name) = (Fault::Nothing, false);
    keeper.look(&mut domain, START + 300).await;
    assert!(!uses_keytab(&keeper), "one refusal can be a mistake");
    keeper.look(&mut domain, START + 360).await;
    assert!(uses_keytab(&keeper));
    assert_eq!(domain.changes, 1);
}

#[tokio::test]
async fn a_mac_can_join_while_the_service_runs() {
    let disk = Disk::new("join");
    let (from, mut domain) = (disk.0.join("from"), FakeDomain::new("one-time"));
    fs::rename(disk.path(), &from).unwrap();
    assert!(Keeper::open(disk.path(), None, vec![], None).is_err());
    let mut keeper = Keeper::open(disk.path(), Some(keytab()), vec![], None).unwrap();
    keeper.look(&mut domain, START).await;
    assert!(keeper.state().is_none() && uses_keytab(&keeper));

    // The command hasn't run in the domain yet.
    domain.password.set("something else".into());
    assert!(join_with(&from, &disk.path(), &mut domain, START).await.is_err());
    assert!(!disk.path().exists());

    domain.password.set("one-time".into());
    domain.has_name = true;
    assert!(join_with(&from, &disk.path(), &mut domain, START).await.unwrap());
    assert_eq!(disk.account().password.as_str(), domain.password());
    keeper.look(&mut domain, START + 60).await;
    assert!(!uses_keytab(&keeper));
    assert_eq!(domain.changes, 1);
}

#[tokio::test]
async fn a_join_that_was_interrupted_goes_on() {
    let disk = Disk::new("join-again");
    let (from, mut domain) = (disk.0.join("from"), FakeDomain::new("one-time"));
    fs::rename(disk.path(), &from).unwrap();
    // The domain took the new password, and then the power went.
    let next = Zeroizing::new("next".to_owned());
    Account { next: Some(next), ..joining() }.save(&disk.0.join("computer.joining")).unwrap();
    domain.password.set("next".into());

    join_with(&from, &disk.path(), &mut domain, START).await.unwrap();

    assert_eq!(disk.account().password.as_str(), "next");
}

#[tokio::test]
async fn the_service_leaves_the_file_alone_during_a_join() {
    let disk = Disk::new("lock");
    let mut domain = FakeDomain::new("one-time");
    let mut keeper = Keeper::open(disk.path(), None, vec![], None).unwrap();
    let join = lock(&disk.path(), true).unwrap();
    keeper.look(&mut domain, START).await;
    assert_eq!(domain.changes, 0);
    drop(join);
    keeper.look(&mut domain, START).await;
    assert_eq!(domain.changes, 1);
}

/// Takes the account's file, and changes the password twice; and the domain controller:
/// `COMPUTER_ACCOUNT=… COMPUTER_KDC=… cargo test -p connection a_real_domain -- --ignored`
#[tokio::test]
#[ignore = "needs a domain with a computer account"]
async fn a_real_domain_takes_the_account_and_its_tickets() {
    let kdc = std::env::var("COMPUTER_KDC").unwrap();
    let path = PathBuf::from(std::env::var_os("COMPUTER_ACCOUNT").unwrap());
    let mut keeper = Keeper::open(path, None, vec![], Some(kdc.clone())).unwrap();
    let name = keeper.names()[0].to_owned();
    let mut domain = Controllers::new(Some(&kdc)).unwrap();
    let mut changes = async |keeper: &mut Keeper| {
        let account = keeper.account.as_mut().unwrap();
        account.changed = None;
        account.save(&keeper.path).unwrap();
        keeper.again = 0;
        keeper.look(&mut domain, now()).await;
        assert_eq!(keeper.trouble, None);
    };

    // Before anything is known but the password.
    log_on(&keeper, Client::new(&keeper, &kdc), true, None).await;

    changes(&mut keeper).await;
    log_on(&keeper, Client::new(&keeper, &kdc), true, None).await;
    log_on(&keeper, Client::new(&keeper, &kdc), false, None).await;

    // This client has its ticket before the password changes.
    let mut client = Client::new(&keeper, &kdc);
    let (token, _) = client.step(&name, Vec::new(), false).await;
    changes(&mut keeper).await;
    log_on(&keeper, client, false, Some(token)).await;
}

/// The account itself: any would do.
struct Client {
    kerberos: Kerberos,
    credentials: Option<CredentialsBuffers>,
}

impl Client {
    fn new(keeper: &Keeper, kdc: &str) -> Self {
        let config = KerberosConfig::new(KdcResolution::KdcUrl(Some(kdc_url(kdc).unwrap())), "client".into());
        let account = keeper.account.as_ref().unwrap();
        let credentials = properties(account, &account.password, Arc::default()).unwrap().user;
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

async fn log_on(keeper: &Keeper, mut client: Client, user_to_user: bool, token: Option<Vec<u8>>) {
    use sspi::{BufferType::Token, SecurityBuffer, SecurityStatus, ServerRequestFlags as Flags, SspiImpl as _};

    let config = keeper.config().unwrap();
    let (name, user) = (&*keeper.names()[0], keeper.account.as_ref().unwrap().user());
    let mut credentials = config.server_properties.user.clone();
    let mut service = Kerberos::new_server_from_config(config.kerberos_config, config.server_properties).unwrap();
    let mut to_service = match token {
        Some(token) => token,
        None => client.step(name, Vec::new(), user_to_user).await.0,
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
            let (token, status) = client.step(name, token.buffer, user_to_user).await;
            to_service = token;
            if to_service.is_empty() { status } else { SecurityStatus::ContinueNeeded }
        };
        if status == SecurityStatus::Ok && client_status == SecurityStatus::Ok {
            let who = service.client_principal().unwrap();
            assert_eq!(who.components(), [user]);
            return;
        }
        if to_service.is_empty() {
            break;
        }
    }
    panic!("the logon doesn't end");
}
