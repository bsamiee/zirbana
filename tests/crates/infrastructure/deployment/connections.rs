use core::{assert_matches, net::Ipv4Addr, time::Duration};
use std::sync::Arc;

use russh::keys::PrivateKey;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use russh::server::{Config, Handler, start_stream};
use serde_json::json;
use tokio::net::TcpListener;
use zirbana::errors::Subject;
use zirbana::project::{Project, Version};
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Proposal;
use zirbana_ssh::SshError;

use crate::environments::{Checkout, runtime};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Refusing;

impl Handler for Refusing {
    type Error = russh::Error;
}

async fn refuse_logins(listener: TcpListener, host_key: PrivateKey) -> Outcome<!> {
    let mut config = Config::default();
    (config.keys, config.auth_rejection_time) = (vec![host_key], Duration::ZERO);
    let config = Arc::new(config);
    loop {
        let (socket, _) = listener.accept().await?;
        let answering = start_stream(Arc::clone(&config), socket, Refusing);
        tokio::spawn(async move { answering.await?.1.await });
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_login_that_a_jump_host_refuses_is_reported_at_the_jump_host() -> Outcome {
    let key = |seed| PrivateKey::from(Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]));
    let login = key(1).to_openssh(LineEnding::LF)?;
    let (web, api) = ("machine:web".parse::<Address>()?, "machine:api".parse::<Address>()?);
    let planning = async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let jump = json!({ "id": web, "capacity": { "ssh": { "host": "127.0.0.1", "port": listener.local_addr()?.port() } } });
        let behind = json!({ "id": api, "capacity": { "ssh": { "host": "10.0.0.2" } }, "connection": { "jump": web } });
        let declared = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [{ "id": "environment:production", "machines": [jump, behind] }] });
        let trial = Checkout::of(Project::from_json(&serde_json::to_vec(&declared)?)?.into_document())?;
        let run = Run::new("plan", trial.host.started);
        let apps = Apps::new();
        let proposal = tokio::select! {
            planned = Box::pin(Proposal::prepare(&run, &trial.document, &trial.environment, &apps, &trial.host)) => planned?,
            served = refuse_logins(listener, key(2)) => match served? {},
        };
        let failures = &proposal.report().inventory().ok_or("the plan observed no machine")?.failures;
        let blamed = failures.iter().filter_map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(target), source } if *target == api => Some(source.as_ref()),
            _ => None,
        });
        assert_matches!(
            blamed.collect::<Vec<_>>().as_slice(),
            [DeploymentError::At { subject: Subject::Declared(jump), source }]
                if *jump == web && matches!(source.as_ref(), DeploymentError::Shared(cause) if matches!(**cause, DeploymentError::Ssh(SshError::Login { partial: false, .. }))),
            "{failures:?}"
        );
        Ok(())
    };
    temp_env::with_vars(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_API_KEY"].map(|name| (name, Some(login.as_str()))), || runtime()?.block_on(planning))
}
