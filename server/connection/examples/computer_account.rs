//! Tries a computer account in Active Directory in place of a service account and its keytab, as
//! docs/computer-account-design.zh.md describes. It touches neither the installed service nor macOS's own settings.
//!
//!   computer_account prepare --name mac-trial.example.com --realm EXAMPLE.COM --account MAC-TRIAL --state trial.json
//!   computer_account try --state trial.json

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, ensure, Context as _, Result};
use clap::Parser;
use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use serde::{Deserialize, Serialize};
use sspi::builders::ChangePasswordBuilder;
use sspi::kerberos::ServerProperties;
use sspi::generator::{Generator, GeneratorState, NetworkRequest};
use sspi::{
    AuthIdentity, BufferType, ClientRequestFlags, CredentialUse, CredentialsBuffers, DataRepresentation, ErrorKind,
    KdcResolution, Kerberos, KerberosConfig, SecurityBuffer, SecurityStatus, 
    ServerRequestFlags, Sspi, SspiImpl, Username,
};

const SERVICE: &str = "TERMSRV";
/// Several domain controllers may have to be tried.
const TIME: Duration = Duration::from_secs(30);
/// Tokens a logon takes at most. It ends sooner unless something is wrong.
const ROUNDS: usize = 6;

#[derive(Parser)]
enum Args {
    /// Writes a new one-time password to the state file and prints the command that creates the account.
    Prepare {
        /// A name that no computer has yet.
        #[arg(long)]
        name: String,
        #[arg(long)]
        realm: String,
        /// The account's short name, without the $.
        #[arg(long)]
        account: String,
        #[arg(long)]
        state: PathBuf,
    },
    /// Changes the account's password twice and logs on with it.
    Try {
        #[arg(long)]
        state: PathBuf,
        /// The domain controller, if DNS doesn't tell.
        #[arg(long)]
        kdc: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct State {
    name: String,
    realm: String,
    account: String,
    password: String,
    /// Sent to the domain, but not yet known to work.
    next: Option<String>,
}

impl State {
    fn save(&self, path: &Path) -> Result<()> {
        let new = path.with_extension("new");
        // One that an interrupted run left may be readable by others.
        let _ = fs::remove_file(&new);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(&new, path)?;
        Ok(())
    }

    fn user(&self) -> String {
        format!("{}$", self.account)
    }

    fn identity(&self, password: &str) -> Result<AuthIdentity> {
        Ok(AuthIdentity {
            username: Username::new_down_level_logon_name(&self.user(), &self.realm)?,
            password: password.to_owned().into(),
        })
    }

    fn config(&self, kdc: Option<&str>) -> Result<KerberosConfig> {
        let kdc = kdc.map(|kdc| kdc.parse().with_context(|| kdc.to_owned())).transpose()?;
        Ok(KerberosConfig::new(KdcResolution::KdcUrl(kdc), self.name.clone()))
    }

    /// Of the service that has this account.
    fn properties(&self, password: &str) -> Result<ServerProperties> {
        Ok(ServerProperties::new(
            &[SERVICE, &self.name],
            Some(CredentialsBuffers::AuthIdentity(self.identity(password)?.into())),
            Duration::from_secs(5 * 60),
            None,
            Arc::new(Mutex::new(Default::default())),
        )?)
    }
}

/// 64 characters that need no quoting and no special salt.
fn random_password() -> Result<String> {
    const CHARACTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0; 64];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| char::from(CHARACTERS[usize::from(byte % 64)])).collect())
}

async fn answer<T: Send>(mut asks: Generator<'_, NetworkRequest, sspi::Result<Vec<u8>>, sspi::Result<T>>) -> sspi::Result<T> {
    let mut network = ReqwestNetworkClient::new();
    let mut state = asks.start();
    loop {
        match state {
            GeneratorState::Suspended(request) => {
                let answer = match tokio::time::timeout(TIME, network.send_request(&request)).await {
                    Ok(answer) => answer.map_err(|error| error.report().to_string()),
                    Err(_) => Err("no answer in time".to_owned()),
                };
                state = asks.resume(answer.map_err(|error| {
                    sspi::Error::new(ErrorKind::NoAuthenticatingAuthority, format!("{}: {error}", request.url))
                }));
            }
            GeneratorState::Completed(end) => return end,
        }
    }
}

/// Gets a ticket for the account itself, as the service does when mstsc connects.
async fn own_ticket(state: &State, password: &str, kdc: Option<&str>) -> Result<Kerberos> {
    let mut service = Kerberos::new_server_from_config(state.config(kdc)?, state.properties(password)?)?;
    answer(service.request_own_ticket()).await?;
    Ok(service)
}

async fn change(state: &State, new: &str, kdc: Option<&str>) -> Result<()> {
    let mut client = Kerberos::new_client_from_config(state.config(kdc)?)?;
    let change = ChangePasswordBuilder::new()
        .with_domain_name(&state.realm)
        .with_account_name(state.user())
        .with_old_password(&state.password)
        .with_new_password(new)
        .with_output(&mut [])
        .build()?;
    answer(Sspi::change_password(&mut client, change)?).await?;
    Ok(())
}

/// The account logs on to its own service, user to user, as mstsc does with the user's account.
async fn log_on(state: &State, kdc: Option<&str>) -> Result<String> {
    let mut client = Kerberos::new_client_from_config(state.config(kdc)?)?;
    let mut service = Kerberos::new_server_from_config(state.config(kdc)?, state.properties(&state.password)?)?;
    let identity = state.identity(&state.password)?.into();
    let mut credentials = client
        .acquire_credentials_handle()
        .with_credential_use(CredentialUse::Outbound)
        .with_auth_data(&identity)
        .execute(&mut client)?
        .credentials_handle;
    let mut own = Some(CredentialsBuffers::AuthIdentity(state.identity(&state.password)?.into()));
    let target = format!("{SERVICE}/{}", state.name);
    let mut to_client = Vec::new();
    for _ in 0..ROUNDS {
        let mut input = [SecurityBuffer::new(to_client, BufferType::Token)];
        let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let mut step = client
            .initialize_security_context()
            .with_credentials_handle(&mut credentials)
            .with_context_requirements(ClientRequestFlags::MUTUAL_AUTH | ClientRequestFlags::USE_SESSION_KEY)
            .with_target_data_representation(DataRepresentation::Native)
            .with_target_name(&target)
            .with_input(&mut input)
            .with_output(&mut output);
        let client_done = answer(client.initialize_security_context_impl(&mut step)?).await.context("client")?.status;
        let [token] = output;
        let mut service_done = SecurityStatus::Ok;
        to_client = Vec::new();
        if !token.buffer.is_empty() {
            let mut input = [token];
            let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
            let step = service
                .accept_security_context()
                .with_credentials_handle(&mut own)
                .with_context_requirements(ServerRequestFlags::MUTUAL_AUTH | ServerRequestFlags::USE_SESSION_KEY)
                .with_target_data_representation(DataRepresentation::Native)
                .with_input(&mut input)
                .with_output(&mut output);
            service_done = answer(service.accept_security_context_impl(step)?).await.context("service")?.status;
            let [token] = output;
            to_client = token.buffer;
        }
        if client_done == SecurityStatus::Ok && service_done == SecurityStatus::Ok && to_client.is_empty() {
            let who = service.client_principal().context("the service doesn't know who logged on")?;
            return Ok(format!("{}@{}", who.components().join("/"), who.realm()));
        }
    }
    bail!("the logon doesn't end")
}

/// Changes the password so that one that works is on disk at any moment.
async fn rotate(state: &mut State, path: &Path, kdc: Option<&str>) -> Result<()> {
    let new = random_password()?;
    state.next = Some(new.clone());
    state.save(path)?;
    let changed = change(state, &new, kdc).await;
    // The answer may have been lost after the change.
    if let Err(error) = own_ticket(state, &new, kdc).await {
        changed?;
        return Err(error.context("the domain said yes, but doesn't take the new password"));
    }
    let old = std::mem::replace(&mut state.password, new);
    state.next = None;
    state.save(path)?;
    println!("  ok    the new password works");
    match own_ticket(state, &old, kdc).await {
        Ok(_) => println!("  note  the old password still works too"),
        Err(error) => println!("  ok    the old one doesn't: {}", brief(&error)),
    }
    Ok(())
}

fn brief(error: &anyhow::Error) -> String {
    // What follows is for programs.
    format!("{error:#}").split(". Additional error").next().unwrap_or_default().to_owned()
}

async fn try_all(path: &Path, kdc: Option<String>) -> Result<()> {
    let mut state: State = serde_json::from_slice(&fs::read(path).with_context(|| path.display().to_string())?)?;
    let given = kdc.map(|kdc| if kdc.contains("://") { kdc } else { format!("tcp://{kdc}:88") });

    println!("1. Log on to {} as {}", state.realm, state.user());
    let mut service = own_ticket(&state, &state.password, given.as_deref()).await;
    if let (Err(_), Some(next)) = (&service, state.next.clone()) {
        if let Ok(works) = own_ticket(&state, &next, given.as_deref()).await {
            println!("  note  the last run was interrupted after the change; its password works");
            state.password = next;
            service = Ok(works);
        }
    }
    let service = service?;
    // One of the two works, so the other isn't needed any more.
    state.next = None;
    state.save(path)?;
    // The others learn of a change later.
    let kdc = service.get_kdc().map(|(_, url)| url.to_string());
    println!("  ok    answered by {}", kdc.as_deref().unwrap_or("?"));
    let kdc = kdc.as_deref();

    println!("2. Change the password");
    rotate(&mut state, path, kdc).await?;
    println!("3. Log on to {SERVICE}/{}, as mstsc does", state.name);
    println!("  ok    as {}", log_on(&state, kdc).await?);
    println!("4. Change the password again, right after");
    rotate(&mut state, path, kdc).await?;
    println!("  ok    logged on as {}", log_on(&state, kdc).await?);
    println!("\nEverything works. To clean up, on the domain controller:\n");
    println!("  Remove-ADComputer -Identity '{}' -Confirm:$false\n", state.account);
    println!("and delete {}", path.display());
    Ok(())
}

fn prepare(state: &State, path: &Path) -> Result<()> {
    let State { name, account, password, .. } = state;
    let host = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    ensure!(host(name) && name.contains('.'), "--name: a full name such as mac-trial.example.com");
    ensure!(host(&state.realm), "--realm: a domain such as EXAMPLE.COM");
    ensure!(host(account) && !account.contains('.') && account.len() <= 15, "--account: up to 15 letters, digits and -");
    ensure!(!path.exists(), "{} exists; delete it to start again", path.display());
    state.save(path)?;
    println!("Run this on the domain controller, in PowerShell as an administrator. The password in it works until");
    println!("\"computer_account try\" has replaced it.\n");
    println!(
        "New-ADComputer -Name '{account}' -SAMAccountName '{account}$' -DNSHostName '{name}' \
         -ServicePrincipalNames '{SERVICE}/{name}' -KerberosEncryptionType AES256 -Enabled $true \
         -AccountPassword (ConvertTo-SecureString '{password}' -AsPlainText -Force)"
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "off".into()))
        .with_writer(std::io::stderr)
        .init();
    match Args::parse() {
        Args::Prepare { name, realm, account, state } => {
            let realm = realm.to_uppercase();
            prepare(&State { name, realm, account, password: random_password()?, next: None }, &state)
        }
        Args::Try { state, kdc } => match try_all(&state, kdc).await {
            Ok(()) => Ok(()),
            Err(error) => {
                println!("  FAILED {}", brief(&error));
                std::process::exit(1)
            }
        },
    }
}
