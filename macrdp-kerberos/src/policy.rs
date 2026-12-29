//! Settings that a company fixes for its Macs, from a configuration profile
//! whose payload type is the app's bundle ID. Only values that MDM forces
//! count, not ones that the Mac's user wrote with `defaults`.
//!
//! They take the place of the arguments they cover. `start.sh` asks for the
//! result ([`ARGUMENTS_ARG`]), the settings app also for what it can't change
//! ([`KEYS_ARG`]), and the server checks its own arguments again, so another
//! arguments file doesn't get around them. A value that isn't understood stops
//! the server: ignoring it could allow what the company meant to forbid.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Context as _, Result};

/// `macrdp --managed-arguments <file>` prints the file's arguments as they are with the policy.
pub const ARGUMENTS_ARG: &str = "--managed-arguments";
/// `macrdp --managed-keys` prints the names of the keys that are set.
pub const KEYS_ARG: &str = "--managed-keys";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Bool(bool),
    Text(String),
    /// Of a type that no key has.
    Other,
}

pub type Policy = BTreeMap<&'static str, Value>;

/// Text keys, and the argument that each sets. Empty text takes it out.
const TEXTS: [(&str, &str); 6] = [
    ("AllowedUser", "--kerberos-user"),
    ("OtherNames", "--kerberos-names"),
    ("DomainController", "--kerberos-kdc"),
    ("UserName", "--username"),
    ("IdleLimit", "--idle-limit"),
    ("SessionLimit", "--session-limit"),
];

/// On/off keys, and the argument that is there when the key is `.1`.
const SWITCHES: [(&str, bool, &str); 10] = [
    ("LockOnDisconnect", true, "--lock-on-disconnect"),
    ("MultipleMonitors", true, "--multi-monitor"),
    ("Clipboard", false, "--no-clipboard"),
    ("Drives", true, "--enable-drive-redirection"),
    ("Printers", true, "--enable-printer-redirection"),
    ("Camera", true, "--enable-camera-redirection"),
    ("Microphone", true, "--enable-microphone-redirection"),
    ("SecurityKeys", true, "--webauthn"),
    ("SecurityKeys", true, "--security-key"),
    ("Touch", true, "--touch"),
];

const MODE: &str = "Mode";
const SIGN_IN: &str = "SignIn";

fn keys() -> impl Iterator<Item = &'static str> {
    [MODE, SIGN_IN]
        .into_iter()
        .chain(TEXTS.iter().map(|t| t.0))
        .chain(SWITCHES.iter().map(|s| s.0))
}

/// The arguments, one per element and with values as `--name=value`.
struct Lines(Vec<String>);

impl Lines {
    /// Whether the argument is there or not, with any value.
    fn remove(&mut self, name: &str) {
        self.0
            .retain(|l| l != name && !l.strip_prefix(name).is_some_and(|r| r.starts_with('=')));
    }

    /// Left where it is if it is there already.
    fn set(&mut self, flag: &str, on: bool) {
        if !on {
            self.remove(flag);
        } else if !self.0.iter().any(|l| l == flag) {
            self.0.push(flag.to_owned());
        }
    }

    fn value(&mut self, name: &str, value: &str) {
        self.remove(name);
        if !value.is_empty() {
            self.0.push(format!("{name}={value}"));
        }
    }

    fn has_value(&self, name: &str) -> bool {
        self.0
            .iter()
            .any(|l| l.strip_prefix(name).is_some_and(|r| r.starts_with('=')))
    }
}

fn text<'a>(policy: &'a Policy, key: &str) -> Result<Option<&'a str>> {
    match policy.get(key) {
        None => Ok(None),
        // A line break would make another argument of the rest.
        Some(Value::Text(text)) if !text.contains(char::is_control) => Ok(Some(text)),
        Some(_) => bail!("the managed setting {key} must be text on one line"),
    }
}

/// `lines` as they are with the policy.
pub fn apply(policy: &Policy, lines: Vec<String>) -> Result<Vec<String>> {
    let mut lines = Lines(lines);
    match text(policy, MODE)? {
        None => {}
        Some(mode @ ("control" | "extend")) => {
            lines.set("--virtual-display", true);
            lines.set("--main-display-while-connected", true);
            lines.set("--blank-mac-while-connected", mode == "control");
            for (name, value) in [
                ("--width", "2880"),
                ("--height", "1920"),
                ("--virtual-display-hidpi", "fit"),
            ] {
                if !lines.has_value(name) {
                    lines.value(name, value);
                }
            }
        }
        Some("mirror") => {
            for name in [
                "--virtual-display",
                "--main-display-while-connected",
                "--blank-mac-while-connected",
                "--lock-on-disconnect",
                "--multi-monitor",
                "--restore-windows-on-disconnect",
                "--width",
                "--height",
                "--virtual-display-hidpi",
            ] {
                lines.remove(name);
            }
        }
        Some(other) => {
            bail!("the managed setting Mode is {other:?}, not control, extend or mirror")
        }
    }
    match text(policy, SIGN_IN)? {
        None => {}
        Some("kerberos") => lines.set("--separate-password", false),
        Some("password") => lines.set("--separate-password", true),
        Some(other) => bail!("the managed setting SignIn is {other:?}, not kerberos or password"),
    }
    for (key, argument) in TEXTS {
        if let Some(value) = text(policy, key)? {
            lines.value(argument, value);
        }
    }
    for (key, present_when, argument) in SWITCHES {
        match policy.get(key) {
            None => {}
            Some(&Value::Bool(value)) => lines.set(argument, value == present_when),
            Some(_) => bail!("the managed setting {key} must be true or false"),
        }
    }
    if text(policy, MODE)? == Some("mirror") {
        lines.remove("--multi-monitor");
        lines.remove("--lock-on-disconnect");
    }
    Ok(lines.0)
}

/// What the server was started with, checked against the policy.
pub struct Started<'a> {
    pub arguments: &'a [String],
    pub kerberos: bool,
    /// The front door logs people on, with the Kerberos settings of its own.
    pub behind_front_door: bool,
    pub separate_password: bool,
    pub config_file: bool,
}

/// Refuse arguments that the policy would change.
pub fn check(policy: &Policy, started: &Started<'_>) -> Result<()> {
    if policy.is_empty() {
        return Ok(());
    }
    let refuse = |what: &str| {
        Err(anyhow!(
            "{what}, which this Mac's configuration profile doesn't allow; start the server with start.sh or its settings app"
        ))
    };
    if started.config_file {
        return refuse("the settings come from --config");
    }
    // `--name value` is two arguments, which `apply` doesn't look for.
    let names = TEXTS.iter().map(|t| t.1);
    if let Some(name) = names
        .clone()
        .find(|n| started.arguments.iter().any(|a| a == n))
    {
        return refuse(&format!("{name} needs its value after \"=\""));
    }
    match text(policy, SIGN_IN)? {
        Some("kerberos") if !started.kerberos => return refuse("the sign-in isn't Kerberos"),
        Some("password") if !started.separate_password => {
            return refuse("the sign-in isn't a separate password")
        }
        _ => {}
    }
    // The Kerberos settings aren't passed with a password, or behind the front door (start.sh).
    let mut policy = policy.clone();
    if !started.kerberos || started.behind_front_door {
        policy.retain(|key, _| !matches!(*key, "AllowedUser" | "OtherNames" | "DomainController"));
    }
    let sorted = |mut lines: Vec<String>| {
        lines.sort();
        lines
    };
    if sorted(apply(&policy, started.arguments.to_vec())?) != sorted(started.arguments.to_vec()) {
        return refuse("the arguments differ from the managed settings");
    }
    Ok(())
}

/// The exit code: 0, or 1 with the reason on standard error.
pub fn run_arguments(file: Option<String>) -> i32 {
    let result = || -> Result<()> {
        let file = file.context("which file?")?;
        let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
        let lines = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        for line in apply(&managed(), lines)? {
            println!("{line}");
        }
        Ok(())
    };
    match result() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

pub fn run_keys() -> i32 {
    for key in managed().keys() {
        println!("{key}");
    }
    0
}

#[cfg(not(target_os = "macos"))]
pub fn managed() -> Policy {
    let _ = (keys, Value::Other);
    Policy::new()
}

/// The keys that a configuration profile sets.
#[cfg(target_os = "macos")]
pub fn managed() -> Policy {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::bundle::CFBundle;
    use core_foundation::string::{CFString, CFStringRef};

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
        fn CFPreferencesAppValueIsForced(key: CFStringRef, application_id: CFStringRef) -> u8;
        fn CFBundleGetIdentifier(bundle: core_foundation::bundle::CFBundleRef) -> CFStringRef;
    }

    let bundle = CFBundle::main_bundle();
    // SAFETY: a bundle that lives through this call; the string belongs to it.
    let id = unsafe { CFBundleGetIdentifier(bundle.as_concrete_TypeRef()) };
    let app = if id.is_null() {
        // Started outside the app.
        CFString::from_static_string("io.github.misaka-20002.macos-rdp-server")
    } else {
        // SAFETY: not null, and retained here.
        unsafe { CFString::wrap_under_get_rule(id) }
    };
    let mut policy = Policy::new();
    for key in keys() {
        let name = CFString::from_static_string(key);
        let (name, app) = (name.as_concrete_TypeRef(), app.as_concrete_TypeRef());
        // SAFETY: two strings that live through the calls. The copy is owned, or null.
        let value = unsafe {
            if CFPreferencesAppValueIsForced(name, app) == 0 {
                continue;
            }
            CFPreferencesCopyAppValue(name, app)
        };
        if value.is_null() {
            continue;
        }
        // SAFETY: owned, and not null.
        let value = unsafe { CFType::wrap_under_create_rule(value) };
        let value = if let Some(value) = value.downcast::<CFBoolean>() {
            Value::Bool(value.into())
        } else if let Some(value) = value.downcast::<CFString>() {
            Value::Text(value.to_string())
        } else {
            Value::Other
        };
        policy.insert(key, value);
    }
    policy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    fn lines(all: &str) -> Vec<String> {
        all.split(' ')
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn applied(policy: &[(&'static str, Value)], all: &str) -> String {
        apply(&policy.iter().cloned().collect(), lines(all))
            .unwrap()
            .join(" ")
    }

    #[test]
    fn nothing_changes_without_a_policy() {
        assert_eq!(
            applied(&[], "--fps=60 --multi-monitor"),
            "--fps=60 --multi-monitor"
        );
    }

    #[test]
    fn switches_are_fixed_on_or_off() {
        let off = Value::Bool(false);
        assert_eq!(
            applied(
                &[
                    ("Drives", off.clone()),
                    ("Clipboard", off.clone()),
                    ("SecurityKeys", off)
                ],
                "--enable-drive-redirection --webauthn --security-key --fps=60"
            ),
            "--fps=60 --no-clipboard"
        );
        assert_eq!(
            applied(&[("Clipboard", Value::Bool(true))], "--no-clipboard"),
            ""
        );
        assert_eq!(
            applied(&[("Drives", Value::Bool(true))], ""),
            "--enable-drive-redirection"
        );
    }

    #[test]
    fn modes_bring_what_they_need() {
        let control = applied(&[("Mode", text("control"))], "--width=1000");
        assert_eq!(
            control,
            "--width=1000 --virtual-display --main-display-while-connected \
             --blank-mac-while-connected --height=1920 --virtual-display-hidpi=fit"
        );
        assert_eq!(applied(&[("Mode", text("control"))], &control), control);
        // Even when another key asks for several monitors.
        let mirror = [
            ("Mode", text("mirror")),
            ("MultipleMonitors", Value::Bool(true)),
        ];
        assert_eq!(
            applied(&mirror, &format!("{control} --multi-monitor --fps=60")),
            "--fps=60"
        );
    }

    #[test]
    fn text_replaces_or_removes() {
        let user = [("AllowedUser", text("a@B"))];
        assert_eq!(
            applied(&user, "--kerberos-user=x@Y --fps=60"),
            "--fps=60 --kerberos-user=a@B"
        );
        assert_eq!(
            applied(&[("AllowedUser", text(""))], "--kerberos-user=x@Y"),
            ""
        );
    }

    #[test]
    fn what_is_not_understood_is_refused() {
        for (key, value) in [
            ("Mode", text("Control")),
            ("SignIn", text("none")),
            ("Drives", text("false")),
            ("Clipboard", Value::Other),
            ("AllowedUser", Value::Bool(true)),
            ("AllowedUser", text("a@B\n--skip-auth")),
        ] {
            let policy = Policy::from([(key, value.clone())]);
            assert!(apply(&policy, Vec::new()).is_err(), "{key} {value:?}");
        }
    }

    #[test]
    fn a_server_started_another_way_is_refused() {
        let started = |policy: &[(&'static str, Value)], all: &str| {
            let arguments = lines(all);
            check(
                &policy.iter().cloned().collect(),
                &Started {
                    arguments: &arguments,
                    kerberos: all.contains("--kerberos-keytab") || all.contains("--session-socket"),
                    behind_front_door: all.contains("--session-socket"),
                    separate_password: all.contains("--separate-password"),
                    config_file: all.contains("--config"),
                },
            )
            .is_ok()
        };
        let off = [("Drives", Value::Bool(false))];
        assert!(started(&off, "--fps=60"));
        assert!(!started(&off, "--enable-drive-redirection"));
        assert!(!started(&off, "--config=/x"));
        assert!(started(&[], "--config=/x --enable-drive-redirection"));

        let kerberos = [("SignIn", text("kerberos"))];
        assert!(started(&kerberos, "--kerberos-keytab /k"));
        assert!(!started(&kerberos, "--password-file /p"));
        assert!(!started(
            &kerberos,
            "--password-file /p --separate-password"
        ));
        let password = [("SignIn", text("password")), ("AllowedUser", text("a@B"))];
        assert!(started(&password, "--password-file /p --separate-password"));
        assert!(!started(&password, "--password-file /p"));

        let limit = [("IdleLimit", text("30"))];
        assert!(started(&limit, "--idle-limit=30"));
        assert!(!started(&limit, "--idle-limit=60"));
        assert!(!started(&limit, "--fps=60"));

        // Behind the front door, which has the Kerberos settings.
        let company = [("SignIn", text("kerberos")), ("DomainController", text("dc.b")), ("OtherNames", text("mac"))];
        assert!(started(&company, "--session-socket"));
        assert!(!started(&company, "--kerberos-keytab /k"));

        let user = [("AllowedUser", text("a@B"))];
        assert!(started(&user, "--kerberos-keytab /k --kerberos-user=a@B"));
        assert!(!started(&user, "--kerberos-keytab /k --kerberos-user=c@B"));
        assert!(!started(
            &user,
            "--kerberos-keytab /k --kerberos-user=a@B --kerberos-user c@B"
        ));
    }
}
