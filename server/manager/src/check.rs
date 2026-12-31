//! The check of the whole setup: what the manager, the connection service and the agents know, put into words. Only
//! this has them, for the Terminal (`manager check`) and for the settings window.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Result};
use link::check::{l, Answer, Certificate, Computer, Domain, Finding, Level, Text};
use link::control::{FromSettings, Places, ToSettings, VERSION};
use tokio::net::UnixStream;
use x509_cert::der::DateTime;

use crate::turns::LOGIN_WINDOW;

/// See service.sh, which installs it there.
const SERVICE: &str = "/Library/Application Support/macrdp-main-service/service.sh";

/// A Mac account that a domain account belongs to, or that may be used remotely.
#[derive(Clone, Debug)]
pub struct Account {
    pub uid: u32,
    pub account: String,
    /// The domain accounts that open it.
    pub users: Vec<String>,
    pub may_log_on: bool,
    pub has_card: bool,
    /// It has a desktop right now.
    pub logged_in: bool,
}

/// What macOS says about itself. None where it doesn't.
#[derive(Clone, Debug, Default)]
pub struct System {
    /// People log on as their Mac accounts, without a domain.
    pub local: bool,
    pub file_vault: Option<bool>,
    /// Minutes, with the power adapter. 0 is never.
    pub sleeps_after: Option<u32>,
    /// The reader of the login cards.
    pub card_reader: bool,
    /// The drivers for the client's microphone and camera, which the installed app brings.
    pub microphone: Option<bool>,
    pub camera: Option<bool>,
}

/// What macOS lets an agent do.
#[derive(Clone, Copy, Debug)]
pub struct Permissions {
    pub screen: bool,
    pub input: bool,
}

pub struct Known {
    /// None if there is no connection service.
    pub service: Option<Service>,
    /// Why it didn't start the last time.
    pub cant_start: Option<String>,
    pub accounts: Result<Vec<Account>, String>,
    pub system: System,
    /// By user ID. None if the agent didn't answer.
    pub agents: BTreeMap<u32, Option<Permissions>>,
}

pub enum Service {
    Silent,
    Says(Domain),
}

fn finding(level: Level, what: Text) -> Finding {
    Finding { level, what, more: None, fix: Vec::new(), person: None }
}

fn more(level: Level, what: Text, more: Text) -> Finding {
    Finding { more: Some(more), ..finding(level, what) }
}

/// None for an account whose name could mean something else in a shell.
fn safe(account: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    account.chars().all(plain).then(|| account.to_owned())
}

/// The arguments for service.sh, if there can be any.
fn fix(what: &str, account: &str) -> Vec<String> {
    safe(account).map_or_else(Vec::new, |account| vec![what.to_owned(), account])
}

/// What to show if the manager itself can't be asked.
pub fn no_manager(error: &str) -> Vec<Finding> {
    vec![more(
        Level::Bad,
        l("主服务没有运行", "The main service isn't running"),
        l(format!("重新安装它。（{error}）"), format!("Install it again. ({error})")),
    )]
}

pub fn findings(known: &Known) -> Vec<Finding> {
    let mut found = Vec::new();
    service(known, &mut found);
    if let Some(Service::Says(domain)) = &known.service {
        found.extend(domain.certificate.iter().flat_map(|shown| certificate(shown, &domain.names, SystemTime::now())));
    }
    people(known, &mut found);
    permissions(known, &mut found);
    system(known, &mut found);
    found
}

fn service(known: &Known, found: &mut Vec<Finding>) {
    let domain = match (&known.service, &known.cant_start) {
        (Some(Service::Says(domain)), _) => domain,
        (Some(Service::Silent), _) => {
            found.push(finding(Level::Bad, l("连接服务没有回应", "The connection service doesn't answer")));
            return;
        }
        (None, Some(why)) => {
            let what = l("连接服务启动不了", "The connection service can't start");
            found.push(more(Level::Bad, what, l(why, why)));
            return;
        }
        (None, None) => {
            found.push(finding(Level::Bad, l("连接服务没有运行", "The connection service isn't running")));
            return;
        }
    };
    let (port, names) = (domain.port, domain.names.join(", "));
    found.push(more(
        Level::Good,
        l(format!("正在端口 {port} 等待连接"), format!("Waiting for clients on port {port}")),
        if names.is_empty() {
            l("客户端可以用这台 Mac 的名字或 IP 地址。", "Clients can use this Mac's name or IP address.")
        } else {
            l(format!("客户端可以用这些名字：{names}"), format!("Clients can use these names: {names}"))
        },
    ));
    if domain.local.is_some() {
        found.push(more(
            Level::Good,
            l("用本地认证登录，不用域", "People log on without a domain"),
            l(
                "每个人用 Mac 账户名和自己的远程密码登录。",
                "With the name of their Mac account and a remote password of their own.",
            ),
        ));
        return;
    }
    let realm = domain.realm.as_deref().unwrap_or("?");
    let account = domain.computer.as_ref();
    let named = account.map_or("?", |computer| computer.account.as_str());
    found.push(match &domain.answer {
        Answer::Works { ahead: 0 } => Finding {
            more: account.and_then(|account| account.days).map(|days| {
                l(
                    format!("密码是 {days} 天前自动更换的，每 30 天换一次。"),
                    format!("Its password was changed {days} days ago. That happens by itself every 30 days."),
                )
            }),
            ..finding(
                Level::Good,
                l(
                    format!("域 {realm} 接受这台 Mac 的计算机账户 {named}"),
                    format!("The domain {realm} accepts this Mac's computer account {named}"),
                ),
            )
        },
        Answer::Works { ahead } => {
            let minutes = ahead.unsigned_abs().div_ceil(60);
            let (zh, en) = if *ahead > 0 { ("慢", "behind") } else { ("快", "ahead of") };
            more(
                Level::Bad,
                l(
                    format!("这台 Mac 的时钟比域{zh}约 {minutes} 分钟"),
                    format!("This Mac's clock is about {minutes} minutes {en} the domain's"),
                ),
                l(
                    "相差超过 5 分钟就不能登录。在“系统设置 → 通用 → 日期与时间”里打开自动设置。",
                    "Nobody can log on if it is more than 5 minutes. Have it set automatically in System Settings → \
                     General → Date & Time.",
                ),
            )
        }
        Answer::Silent => more(
            Level::Bad,
            l(format!("找不到域 {realm} 的域控制器"), format!("No domain controller of {realm} answers")),
            l(
                "检查网络，以及这台 Mac 的 DNS 服务器是不是域的。",
                "Check the network, and that this Mac uses the DNS server of the domain.",
            ),
        ),
        Answer::Refused(why) => more(
            Level::Bad,
            l(
                format!("域 {realm} 不接受这台 Mac 的计算机账户 {named}"),
                format!("The domain {realm} refuses this Mac's computer account {named}"),
            ),
            l(
                format!("它可能被删除、停用或重设过密码。在 Admin Console 里点“重新加入…”。（{why}）"),
                format!("It may be deleted, turned off, or have another password. Choose Join Again in the Admin Console. ({why})"),
            ),
        ),
    });
    if let Some(Computer { account, name, trouble, has_name, .. }) = &domain.computer {
        // Unless the domain refuses the account itself, which says enough.
        if !has_name && matches!(domain.answer, Answer::Works { .. }) {
            found.push(more(
                Level::Bad,
                l(
                    format!("域里 {name} 不属于 {account}，客户端登录不了"),
                    format!("In the domain, {name} doesn't belong to {account}, so clients can't log on"),
                ),
                l(
                    "在 Admin Console 里重新加入，并选“名字被别的账户占用时，移交过来”。",
                    "Join again in the Admin Console, and choose to take the names from the account that has them.",
                ),
            ));
        }
        if let Some(why) = trouble {
            let what = l(format!("计算机账户 {account} 的密码更换不了"), format!("The password of {account} can't be changed"));
            found.push(more(Level::Note, what, l(format!("现在的密码继续用。（{why}）"), format!("The last one stays. ({why})"))));
        }
    }
}

/// Days before the end of a chosen certificate, which nobody renews by itself.
const ENDS_SOON: u64 = 30;

/// What clients see of this Mac before anybody has logged on.
fn certificate(shown: &Certificate, names: &[String], now: SystemTime) -> Vec<Finding> {
    let date = DateTime::from_unix_duration(Duration::from_secs(shown.until))
        .map_or_else(|_| "?".into(), |date| format!("{}-{:02}-{:02}", date.year(), date.month(), date.day()));
    let prints = format!("SHA-1 {}, SHA-256 {}", shown.sha1, shown.sha256);
    if !shown.chosen {
        let mut found = vec![more(
            Level::Good,
            l(format!("证书由这台 Mac 自己签名，用到 {date}"), format!("This Mac signed its certificate itself, until {date}")),
            l(
                format!("客户端问要不要相信它时，先核对指纹：{prints}"),
                format!("When a client asks whether to trust it, compare the fingerprint first: {prints}"),
            ),
        )];
        if let Some(why) = &shown.trouble {
            let what = l("选的证书用不了，先用这台 Mac 自己签名的", "The chosen certificate can't be used; this Mac's own takes its place");
            let instead = l(format!("在 Admin Console 的“服务”里换一张。（{why}）"), format!("Choose another one under Service in the Admin Console. ({why})"));
            found.push(more(Level::Note, what, instead));
        }
        return found;
    }
    let mut found = vec![more(
        Level::Good,
        l(format!("证书由 {} 签发，用到 {date}", shown.issuer), format!("{} issued the certificate, until {date}", shown.issuer)),
        l(format!("指纹：{prints}"), format!("Its fingerprint: {prints}")),
    )];
    let days = shown.until.saturating_sub(now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()) / (24 * 60 * 60);
    if days < ENDS_SOON {
        found.push(more(
            Level::Note,
            l(format!("证书再过 {days} 天就到期"), format!("The certificate ends in {days} days")),
            l(
                "在 Admin Console 的“服务”里换上新的。到期以后，服务下次启动时改用这台 Mac 自己签名的。",
                "Choose a new one under Service in the Admin Console. Once it has ended, this Mac's own takes its place at the next start.",
            ),
        ));
    }
    // Nobody issues one for a short name.
    let missing = names.iter().filter(|name| name.contains('.') && !shown.names.iter().any(|shown| covers(shown, name)));
    let missing = missing.map(String::as_str).collect::<Vec<_>>().join(", ");
    if !missing.is_empty() {
        found.push(more(
            Level::Note,
            l(format!("证书里没有这些名字：{missing}"), format!("The certificate isn't for these names: {missing}")),
            l("用它们连接的客户端可能会看到警告。", "Clients that connect to them may see a warning."),
        ));
    }
    found
}

/// Whether the name in a certificate, which can start with a wildcard, is good for this one.
fn covers(shown: &str, name: &str) -> bool {
    match (shown.strip_prefix("*."), name.split_once('.')) {
        (Some(shown), Some((_, domain))) => shown.eq_ignore_ascii_case(domain),
        _ => shown.eq_ignore_ascii_case(name),
    }
}

fn people(known: &Known, found: &mut Vec<Finding>) {
    let accounts = match &known.accounts {
        Ok(accounts) => accounts,
        Err(why) => {
            let what = l("读不出谁可以连接", "Can't read who may connect");
            found.push(more(Level::Bad, what, l(why, why)));
            return;
        }
    };
    if known.system.local {
        return local_people(known, accounts, found);
    }
    for person in accounts {
        let (account, users) = (&person.account, person.users.join(", "));
        found.push(match (person.users.is_empty(), person.may_log_on, person.has_card) {
            (true, false, _) => continue,
            (true, true, _) => more(
                Level::Note,
                l(format!("{account} 没有对应的域账户"), format!("No domain account belongs to {account}")),
                l(
                    "这个 Mac 账户只能在本机用。要远程用，就在这里加上它的域账户，或在它里面设置 Platform SSO。",
                    "It can only be used at the Mac. Add its domain account in the Admin Console, or set up Platform \
                     SSO in it.",
                ),
            ),
            (false, false, _) => Finding {
                fix: fix("allow", account),
                ..more(
                    Level::Note,
                    l(format!("{account}（{users}）没有远程登录权限"), format!("{account} ({users}) may not log on remotely")),
                    l(
                        "只有管理员和远程用户组的成员可以；停用的账户也不行。",
                        "Only administrators and members of the group for it may, and no account that is turned off.",
                    ),
                )
            },
            (false, true, true) => Finding {
                person: safe(account),
                ..finding(Level::Good, l(format!("{account}（{users}）可以连接"), format!("{account} ({users}) can connect")))
            },
            (false, true, false) => Finding {
                person: safe(account),
                fix: fix("pair", account),
                ..more(
                    Level::Note,
                    l(
                        format!("{account}（{users}）可以连接，但每次要输入 Mac 密码"),
                        format!("{account} ({users}) can connect, but has to type the Mac's password each time"),
                    ),
                    l("给它一张登录卡，就不用再输。", "A login card for the account does it for them."),
                )
            },
        });
    }
    if !accounts.iter().any(|person| person.may_log_on && !person.users.is_empty()) {
        found.push(finding(Level::Bad, l("现在没有人可以连接", "Nobody can connect")));
    }
    card_reader(known, accounts, found);
}

/// Without a domain. Who isn't meant to connect isn't named.
fn local_people(known: &Known, accounts: &[Account], found: &mut Vec<Finding>) {
    let Some(Service::Says(Domain { local: Some(passwords), .. })) = &known.service else { return };
    let has_password = |person: &Account| passwords.contains(&person.account);
    for person in accounts.iter().filter(|person| person.may_log_on || has_password(person)) {
        let account = &person.account;
        found.push(match (has_password(person), person.may_log_on, person.has_card) {
            (false, _, _) => Finding {
                fix: fix("password", account),
                ..finding(
                    Level::Note,
                    l(format!("{account} 还没有远程密码，不能连接"), format!("{account} has no remote password, and can't connect")),
                )
            },
            (true, false, _) => Finding {
                fix: fix("allow", account),
                ..more(
                    Level::Note,
                    l(format!("{account} 没有远程登录权限"), format!("{account} may not log on remotely")),
                    l(
                        "只有管理员和远程用户组的成员可以；停用的账户也不行。",
                        "Only administrators and members of the group for it may, and no account that is turned off.",
                    ),
                )
            },
            (true, true, true) => Finding {
                person: safe(account),
                ..finding(Level::Good, l(format!("{account} 可以连接"), format!("{account} can connect")))
            },
            (true, true, false) => Finding {
                person: safe(account),
                fix: fix("pair", account),
                ..more(
                    Level::Note,
                    l(
                        format!("{account} 可以连接，但每次还要输入 Mac 密码"),
                        format!("{account} can connect, but has to type the Mac's password as well each time"),
                    ),
                    l("给它一张登录卡，就不用再输。", "A login card for the account does it for them."),
                )
            },
        });
    }
    if !accounts.iter().any(|person| person.may_log_on && has_password(person)) {
        found.push(finding(Level::Bad, l("现在没有人可以连接", "Nobody can connect")));
    }
    card_reader(known, accounts, found);
}

fn card_reader(known: &Known, accounts: &[Account], found: &mut Vec<Finding>) {
    if accounts.iter().any(|person| person.has_card) && !known.system.card_reader {
        found.push(Finding {
            fix: vec!["reader".to_owned()],
            ..more(
                Level::Bad,
                l("登录卡的读卡器没有安装", "The reader of the login cards isn't installed"),
                l("没有它，每个人都要输入 Mac 密码。", "Without it, everyone has to type the Mac's password."),
            )
        });
    }
}

fn permissions(known: &Known, found: &mut Vec<Finding>) {
    let accounts = known.accounts.as_deref().unwrap_or_default();
    for person in accounts.iter().filter(|person| person.logged_in && !known.agents.contains_key(&person.uid)) {
        let account = &person.account;
        found.push(more(
            Level::Bad,
            l(format!("{account} 的桌面显示不了"), format!("The desktop of {account} can't be shown")),
            l("它的会话代理没有运行。让这个人注销再登录。", "Its session agent isn't running. Log out there, and in again."),
        ));
    }
    let (mut screen, mut input, mut good) = (false, false, false);
    for (uid, permissions) in &known.agents {
        match permissions {
            None => {
                let whose = accounts.iter().find(|person| person.uid == *uid);
                let (zh, en) = match whose {
                    Some(person) => (format!("{} 的桌面", person.account), format!("The desktop of {}", person.account)),
                    None if *uid == LOGIN_WINDOW => ("登录窗口".to_owned(), "The login window".to_owned()),
                    None => (format!("用户 {uid} 的桌面"), format!("The desktop of user {uid}")),
                };
                found.push(finding(Level::Bad, l(format!("{zh}没有回应"), format!("{en} doesn't answer"))));
            }
            Some(permissions) => {
                // The login window takes keys in another way.
                let no_input = !permissions.input && *uid != LOGIN_WINDOW;
                (screen, input) = (screen || !permissions.screen, input || no_input);
                good |= permissions.screen && !no_input;
            }
        }
    }
    if screen {
        found.push(more(
            Level::Bad,
            l("macOS 不让服务器录制屏幕", "macOS doesn't let the server record the screen"),
            l(
                "在“系统设置 → 隐私与安全性 → 屏幕与系统音频录制”里打开 macOS RDP（也可能叫 macOS RDP Setup、macOS RDP Server 或 Session Agent）。",
                "Turn on macOS RDP (or macOS RDP Setup, macOS RDP Server or Session Agent) in System Settings → Privacy & Security \
                 → Screen & System Audio Recording.",
            ),
        ));
    }
    if input {
        found.push(more(
            Level::Bad,
            l("macOS 不让服务器控制键盘和鼠标", "macOS doesn't let the server use the keyboard and the mouse"),
            l(
                "在“系统设置 → 隐私与安全性”的“辅助功能”（macOS 27.3 起是“系统与 App 保护覆盖”）里打开 macOS RDP（也可能叫 macOS RDP Setup、macOS RDP Server 或 Session Agent）。",
                "Turn on macOS RDP (or macOS RDP Setup, macOS RDP Server or Session Agent) in System Settings → Privacy & Security \
                 → Accessibility, or since macOS 27.3 → System & App Protection Override.",
            ),
        ));
    }
    if good && !screen && !input {
        found.push(finding(Level::Good, l("屏幕录制和控制权限都有", "macOS lets the server see and use the desktop")));
    }
}

fn system(known: &Known, found: &mut Vec<Finding>) {
    let system = &known.system;
    if let Some(minutes @ 1..) = system.sleeps_after {
        found.push(Finding {
            fix: vec!["awake".to_owned()],
            ..more(
                Level::Note,
                l(format!("Mac 闲置 {minutes} 分钟后会睡眠"), format!("The Mac goes to sleep after {minutes} minutes")),
                l("睡眠时谁也连不上。", "Nobody can connect while it sleeps."),
            )
        });
    }
    if system.file_vault == Some(true) {
        found.push(more(
            Level::Note,
            l("文件保险箱已打开", "FileVault is on"),
            l(
                "Mac 重启后，要有人在它面前输入一次密码，才能再连接。",
                "After the Mac restarts, someone has to type a password at it before anyone can connect.",
            ),
        ));
    }
    let missing = |driver: Option<bool>| driver == Some(false);
    let (zh, en) = match (missing(system.microphone), missing(system.camera)) {
        (true, true) => ("麦克风和摄像头", "microphone and camera"),
        (true, false) => ("麦克风", "microphone"),
        (false, true) => ("摄像头", "camera"),
        (false, false) => return,
    };
    found.push(more(
        Level::Note,
        l(format!("客户端的{zh}在 Mac 上用不了"), format!("The client's {en} can't be used on the Mac")),
        l("在 Admin Console 的“设备”里安装它的驱动。", "Install its driver under Devices in the Admin Console."),
    ));
}

/// Has the running manager check everything. It runs as `manager`.
pub async fn ask(places: &Places, manager: u32) -> Result<Vec<Finding>> {
    let peer = UnixStream::connect(places.settings()).await?;
    ensure!(peer.peer_cred()?.uid() == manager, "it isn't the manager");
    let (mut from, mut to) = peer.into_split();
    link::write(&mut to, &FromSettings::Hello { version: VERSION }, &[]).await?;
    link::write(&mut to, &FromSettings::Check, &[]).await?;
    let answer = tokio::time::timeout(crate::CHECK_TIME * 2, link::read(&mut from)).await;
    let Ok(answer) = answer else { bail!("it doesn't answer") };
    let (ToSettings::Checked(found), _) = answer?;
    ensure!(!found.is_empty(), "it found nothing");
    Ok(found)
}

fn command(finding: &Finding) -> Option<String> {
    (!finding.fix.is_empty()).then(|| format!("sudo \"{SERVICE}\" {}", finding.fix.join(" ")))
}

/// For the Terminal.
pub fn print(found: &[Finding], chinese: bool) -> String {
    let text = |text: &Text| if chinese { text.zh.clone() } else { text.en.clone() };
    let mut out = String::new();
    for finding in found {
        let sign = match finding.level {
            Level::Good => "✓",
            Level::Note => "!",
            Level::Bad => "✗",
        };
        out += &format!("{sign} {}\n", text(&finding.what));
        for line in finding.more.iter().map(text).chain(command(finding)) {
            out += &format!("    {line}\n");
        }
    }
    out
}

/// After how many minutes the Mac sleeps with its power adapter, from what `pmset -g custom` prints.
pub fn sleeps_after(printed: &str) -> Option<u32> {
    let adapter = printed.split("AC Power:").nth(1)?;
    adapter.lines().skip(1).take_while(|line| line.starts_with(' ')).find_map(|line| {
        line.trim().strip_prefix("sleep ")?.split_whitespace().next()?.parse().ok()
    })
}

/// Whether the driver runs, from what `systemextensionsctl list` prints.
pub fn is_active(printed: &str, driver: &str) -> bool {
    printed.lines().any(|line| {
        line.contains("[activated enabled]") && line.split_whitespace().any(|word| word == driver)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(account: &str, users: &[&str], may_log_on: bool, has_card: bool) -> Account {
        let users = users.iter().map(|&user| user.to_owned()).collect();
        Account { uid: 501, account: account.into(), users, may_log_on, has_card, logged_in: true }
    }

    fn good() -> Known {
        let names = vec!["mac.example.com".to_owned()];
        let answer = Answer::Works { ahead: 0 };
        Known {
            service: Some(Service::Says(Domain { port: 3389, names, realm: Some("EXAMPLE.COM".into()), answer, computer: None, local: None, certificate: None })),
            cant_start: None,
            accounts: Ok(vec![account("ann", &["ann@EXAMPLE.COM"], true, true), account("guest", &[], false, false)]),
            system: System { sleeps_after: Some(0), card_reader: true, ..System::default() },
            agents: [
                (501, Some(Permissions { screen: true, input: true })),
                (LOGIN_WINDOW, Some(Permissions { screen: true, input: false })),
            ]
            .into(),
        }
    }

    fn not_good(known: &Known) -> Vec<(Level, String)> {
        let found = findings(known).into_iter().filter(|found| found.level != Level::Good);
        found.map(|found| (found.level, found.what.en)).collect()
    }

    #[test]
    fn a_mac_that_is_set_up_has_nothing_to_complain_about() {
        assert_eq!(not_good(&good()), []);
        assert_eq!(findings(&good()).len(), 4);
    }

    #[test]
    fn each_trouble_is_named_once() {
        let mut known = good();
        known.accounts = Ok(vec![account("bob", &["bob@EXAMPLE.COM"], false, false)]);
        known.agents = [(501, Some(Permissions { screen: false, input: false })), (LOGIN_WINDOW, None)].into();
        known.system.sleeps_after = Some(10);
        if let Some(Service::Says(domain)) = &mut known.service {
            domain.answer = Answer::Works { ahead: -601 };
        }
        let expected = [
            (Level::Bad, "This Mac's clock is about 11 minutes ahead of the domain's"),
            (Level::Note, "bob (bob@EXAMPLE.COM) may not log on remotely"),
            (Level::Bad, "Nobody can connect"),
            (Level::Bad, "The login window doesn't answer"),
            (Level::Bad, "macOS doesn't let the server record the screen"),
            (Level::Bad, "macOS doesn't let the server use the keyboard and the mouse"),
            (Level::Note, "The Mac goes to sleep after 10 minutes"),
        ];
        assert_eq!(not_good(&known), expected.map(|(level, what)| (level, what.to_owned())));
    }

    #[test]
    fn the_computer_account_is_checked() {
        let mut known = good();
        let mut computer = Computer {
            account: "MAC".into(),
            name: "mac.example.com".into(),
            realm: "EXAMPLE.COM".into(),
            has_name: false,
            days: Some(3),
            trouble: None,
        };
        let mut with = |computer: &Computer| {
            let Some(Service::Says(domain)) = &mut known.service else { panic!() };
            domain.computer = Some(computer.clone());
            (findings(&known)[1].what.en.clone(), not_good(&known))
        };
        let (accepts, trouble) = with(&computer);
        assert_eq!(accepts, "The domain EXAMPLE.COM accepts this Mac's computer account MAC");
        assert_eq!(trouble.len(), 1);

        computer.has_name = true;
        let (accepts, trouble) = with(&computer);
        assert_eq!(accepts, "The domain EXAMPLE.COM accepts this Mac's computer account MAC");
        assert_eq!(trouble, []);

        computer.trouble = Some("no".into());
        assert_eq!(with(&computer).1, [(Level::Note, "The password of MAC can't be changed".to_owned())]);
    }

    #[test]
    fn without_a_domain_the_remote_passwords_count() {
        let mut known = good();
        known.system.local = true;
        let mut with = |passwords: &[&str]| {
            let Some(Service::Says(domain)) = &mut known.service else { panic!() };
            domain.local = Some(passwords.iter().map(|&account| account.to_owned()).collect());
            // An administrator without a card, and one who may not log on.
            known.accounts = Ok(vec![account("ann", &[], true, false), account("guest", &[], false, false)]);
            findings(&known).into_iter().map(|found| (found.level, found.what.en, found.fix)).skip(1).take(3).collect::<Vec<_>>()
        };
        let fix = |what: &str, account: &str| vec![what.to_owned(), account.to_owned()];
        let domain = (Level::Good, "People log on without a domain".to_owned(), vec![]);
        let none = "ann has no remote password, and can't connect".to_owned();
        let nobody = (Level::Bad, "Nobody can connect".to_owned(), vec![]);
        assert_eq!(with(&[]), [domain.clone(), (Level::Note, none.clone(), fix("password", "ann")), nobody.clone()]);
        let can = "ann can connect, but has to type the Mac's password as well each time".to_owned();
        assert_eq!(with(&["ann"])[..2], [domain.clone(), (Level::Note, can, fix("pair", "ann"))]);
        let may_not = (Level::Note, "guest may not log on remotely".to_owned(), fix("allow", "guest"));
        assert_eq!(with(&["guest"]), [domain, (Level::Note, none, fix("password", "ann")), may_not]);
    }

    #[test]
    fn the_certificate_is_checked() {
        let now = UNIX_EPOCH + Duration::from_secs(1_798_675_200);
        let days = |days: u64| 1_798_675_200 + days * 24 * 60 * 60;
        let good = Certificate {
            chosen: true,
            names: vec!["mac.example.com".into(), "*.example.org".into()],
            issuer: "CN=Example CA".into(),
            until: days(30),
            sha1: "ab".into(),
            sha256: "cd".into(),
            trouble: None,
        };
        let with = |shown: &Certificate, names: &[&str]| {
            let names = names.iter().map(|&name| name.to_owned()).collect::<Vec<_>>();
            certificate(shown, &names, now).into_iter().map(|found| (found.level, found.what.en)).collect::<Vec<_>>()
        };
        let issued = |until: &str| (Level::Good, format!("CN=Example CA issued the certificate, until {until}"));
        assert_eq!(with(&good, &["MAC.example.com", "mac", "rdp.example.org"]), [issued("2027-01-30")]);
        let missing = "The certificate isn't for these names: a.b.example.org, example.org".to_owned();
        assert_eq!(with(&good, &["a.b.example.org", "example.org"]), [issued("2027-01-30"), (Level::Note, missing)]);
        let soon = Certificate { until: days(29), ..good.clone() };
        assert_eq!(with(&soon, &[]), [issued("2027-01-29"), (Level::Note, "The certificate ends in 29 days".into())]);
        let own = Certificate { chosen: false, trouble: Some("gone".into()), ..good };
        assert_eq!(with(&own, &["other.example.com"]).iter().map(|found| found.0).collect::<Vec<_>>(), [Level::Good, Level::Note]);
    }

    #[test]
    fn a_fix_is_offered_only_for_names_that_are_safe_in_a_shell() {
        assert_eq!(fix("allow", "bob.b-1"), ["allow", "bob.b-1"]);
        assert!(fix("allow", "bob;x").is_empty());
        let mut known = good();
        known.accounts = Ok(vec![account("bob", &["bob@EXAMPLE.COM"], true, false)]);
        assert!(print(&findings(&known), false).contains("service.sh\" pair bob\n"));
    }

    #[test]
    fn a_service_that_can_t_start_says_why() {
        let known = Known { service: None, cant_start: Some("the port is taken".into()), ..good() };
        let found = &findings(&known)[0];
        assert_eq!((found.level, &found.more), (Level::Bad, &Some(l("the port is taken", "the port is taken"))));
    }

    #[test]
    fn what_macos_prints_is_understood() {
        let printed = "Battery Power:\n sleep                1\nAC Power:\n Sleep On Power Button 1\n sleep                0 (sleep prevented by a)\n";
        assert_eq!(sleeps_after(printed), Some(0));
        assert_eq!(sleeps_after(""), None);
        let printed = "*\t*\tTEAM\tid.camera (1/1)\tCamera\t[activated enabled]\n\t\tTEAM\tid.microphone (1/1)\tid.microphone\t[terminated waiting to uninstall on reboot]";
        assert!(is_active(printed, "id.camera") && !is_active(printed, "id.microphone"));
    }
}
