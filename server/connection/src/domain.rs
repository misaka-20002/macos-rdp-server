//! Tries what each logon needs of the domain: a ticket for the Mac itself, with the Mac's key.

use std::sync::Arc;
use std::time::Duration;

use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use link::check::{Answer, Certificate, Domain};
use sspi::generator::GeneratorState;
use sspi::{ErrorKind, Kerberos};

use crate::local::Local;

/// Several domain controllers may have to be tried.
const TIME: Duration = Duration::from_secs(15);

/// What it takes to answer the manager.
#[derive(Clone)]
pub struct Checker {
    pub port: u16,
    pub names: Vec<String>,
    /// None without a domain.
    pub domain: Option<crate::Domain>,
    pub local: Option<Arc<Local>>,
    pub certificate: Option<Certificate>,
}

impl Checker {
    pub async fn check(self) -> Domain {
        let Self { port, names, domain, local, certificate } = self;
        let Some(domain) = domain else {
            let local = local.map(|local| local.accounts());
            return Domain { port, names, realm: None, answer: Answer::Works { ahead: 0 }, computer: None, local, certificate };
        };
        let (config, computer) = (domain.config.borrow().clone(), domain.computer.borrow().clone());
        let (realm, answer) = match Kerberos::new_server_from_config(config.kerberos_config, config.server_properties) {
            Ok(mut kerberos) => {
                let answer = tokio::time::timeout(TIME, ask(&mut kerberos)).await.unwrap_or(Answer::Silent);
                (kerberos.realm().map(str::to_owned), answer)
            }
            Err(error) => (None, Answer::Refused(error.to_string())),
        };
        Domain { port, names, realm, answer, computer: Some(computer), local: None, certificate }
    }
}

async fn ask(kerberos: &mut Kerberos) -> Answer {
    let mut network = ReqwestNetworkClient::new();
    let mut asks = kerberos.request_own_ticket();
    let mut state = asks.start();
    loop {
        match state {
            GeneratorState::Suspended(request) => {
                let answer = network.send_request(&request).await;
                state = asks.resume(answer.map_err(|error| {
                    sspi::Error::new(ErrorKind::NoAuthenticatingAuthority, error.report().to_string())
                }));
            }
            GeneratorState::Completed(Ok(own)) => return Answer::Works { ahead: own.clock_offset.whole_seconds() },
            GeneratorState::Completed(Err(error)) if error.error_type == ErrorKind::NoAuthenticatingAuthority => {
                return Answer::Silent;
            }
            GeneratorState::Completed(Err(error)) => {
                // What follows is for programs.
                let text = error.description.split(". Additional error").next().unwrap_or_default();
                return Answer::Refused(text.to_owned());
            }
        }
    }
}
