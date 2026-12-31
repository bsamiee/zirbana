use core::{assert_matches, net::Ipv4Addr, time::Duration};
use std::sync::Arc;

use rstest::rstest;
use russh::keys::PrivateKey;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use russh::server::{Config, Handler, start_stream};
use tokio::net::TcpListener;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Environment, HostIdentity, Machine, MachineConnection};
use zirbana_declarations::{backend, environment, machine, ssh};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_ssh::SshError;

use crate::environments::{Checkout, lost, runtime};

// --- [VALUES] --------------------------------------------------------------------------

const LOGIN: u8 = 1;

const SERVED: u8 = 2;

const OTHER: u8 = 3;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Refusing;

impl Handler for Refusing {
    type Error = russh::Error;
}

async fn refuse_logins(listener: TcpListener) -> Outcome<!> {
    let mut config = Config::default();
    (config.keys, config.auth_rejection_time) = (vec![key(SERVED)], Duration::ZERO);
    let config = Arc::new(config);
    loop {
        let (socket, _) = listener.accept().await?;
        let answering = start_stream(Arc::clone(&config), socket, Refusing);
        tokio::spawn(async move { answering.await?.1.await });
    }
}

pub(crate) fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]).into() }

fn public(seed: u8) -> String { key(seed).public_key().to_string() }

fn served(port: u16) -> Machine { machine("web", ssh("127.0.0.1").port(port)) }

fn dialing(declared: impl FnOnce(u16) -> Environment, run: impl AsyncFnOnce(&Checkout, TcpListener) -> Outcome) -> Outcome {
    let login = key(LOGIN).to_openssh(LineEnding::LF)?;
    let running = async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let declared = declared(listener.local_addr()?.port());
        run(&Checkout::declaring(&backend("tools").environments(declared))?, listener).await
    };
    temp_env::with_vars(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_API_KEY"].map(|name| (name, Some(login.as_str()))), || runtime()?.block_on(running))
}

async fn failures(checkout: &Checkout, serving: impl Future<Output = Outcome<!>>) -> Outcome<Vec<DeploymentError>> {
    let plan = tokio::select! {
        planned = checkout.inspect() => planned?,
        served = serving => match served? {},
    };
    Ok(plan.inventory.failures)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_login_that_a_jump_host_refuses_is_reported_at_the_jump_host() -> Outcome {
    let behind = |port| {
        let web = served(port);
        let api = machine("api", ssh("10.0.0.2")).connection(MachineConnection::new().jump(&web));
        environment("production").machines((web, api))
    };
    dialing(behind, async |checkout, listener| {
        let failures = failures(checkout, refuse_logins(listener)).await?;
        let [web, api] = ["machine:web", "machine:api"].try_map(str::parse)?.map(Subject::Declared);
        let blamed = failures.iter().filter(|failure| matches!(failure, DeploymentError::At { subject, .. } if *subject == api)).collect::<Vec<_>>();
        assert_matches!(blamed.as_slice(), [DeploymentError::At { source: deref!(DeploymentError::At { subject, source }), .. }]
            if *subject == web && matches!(source.find(), Some(SshError::Login { partial: false, .. })), "{failures:?}");
        Ok(())
    })
}

#[rstest]
#[case::that_known_hosts_states("* <served>", None, None, true)]
#[case::another_than_known_hosts_states("* <other>", None, None, false)]
#[case::that_an_earlier_run_recorded_although_known_hosts_states_another("* <other>", Some(SERVED), None, true)]
#[case::another_than_an_earlier_run_recorded_although_known_hosts_states_it("* <served>", Some(OTHER), None, false)]
#[case::that_known_hosts_states_and_the_recorded_one_is_revoked("@revoked * <other>\n* <served>", Some(OTHER), None, true)]
#[case::that_nobody_states_and_the_recorded_one_is_revoked("@revoked * <other>", Some(OTHER), None, false)]
#[case::that_its_declaration_states("* <other>", None, Some(SERVED), true)]
#[case::that_its_declaration_states_and_known_hosts_revokes("@revoked * <served>\n* <served>", None, Some(SERVED), false)]
fn a_server_may_present_a_host_key(#[case] known_hosts: &str, #[case] recorded: Option<u8>, #[case] declared: Option<u8>, #[case] is_trusted: bool) -> Outcome {
    let stated = declared.map(|seed| MachineConnection::new().host(HostIdentity::host_key(public(seed))));
    let production = |port| environment("production").machines(stated.into_iter().fold(served(port), Machine::connection));
    dialing(production, async |checkout, listener| {
        let folder = checkout.host.home.join(".ssh");
        fs_err::create_dir_all(&folder)?;
        fs_err::write(folder.join("known_hosts"), known_hosts.replace("<served>", &public(SERVED)).replace("<other>", &public(OTHER)))?;
        checkout.update(|state| state.hosts.extend(recorded.map(|seed| (literal!(Id<Machine>, "web"), public(seed))))).await?;
        let failures = failures(checkout, refuse_logins(listener)).await?;
        let reached = failures.iter().find_map(|failure| match failure.find()? {
            SshError::Login { .. } => Some(true),
            SshError::HostKey { .. } => Some(false),
            _ => None,
        });
        assert_eq!(reached, Some(is_trusted), "a login that fails comes after the key: {failures:?}");
        Ok(())
    })
}

#[test]
fn a_lost_machine_is_not_dialed() -> Outcome {
    dialing(
        |port| environment("production").machines(served(port)),
        async |checkout, listener| {
            checkout.place("operation/machine:web", lost(MachineStage::Fencing)).await?;
            let dialed = async { listener.accept().await.map_err(Into::into).and_then(|(_, peer)| Err(format!("{peer} dialed the lost machine").into())) };
            failures(checkout, dialed).await.map(drop)
        },
    )
}
