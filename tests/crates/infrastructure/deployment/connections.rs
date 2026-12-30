use core::{assert_matches, iter, net::Ipv4Addr, time::Duration};
use std::sync::Arc;

use rstest::rstest;
use russh::keys::PrivateKey;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use russh::server::{Config, Handler, start_stream};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use zirbana::errors::Subject;
use zirbana::reference::Address;
use zirbana::{Project, project::Version};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{Intended, Proposal};
use zirbana_deployment::state::availability::Confirmation;
use zirbana_deployment::state::work::Infrastructure;
use zirbana_deployment::state::work::lifecycle::{LossStage, MachineLoss};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_ssh::SshError;

use crate::environments::{Checkout, runtime};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOGIN: u8 = 1;
const SERVED: u8 = 2;
const OTHER: u8 = 3;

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

pub(crate) fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]).into() }

fn observe(machines: impl FnOnce(u16) -> Vec<Value>, check: impl AsyncFnOnce(&Checkout, TcpListener) -> Outcome) -> Outcome {
    let login = key(LOGIN).to_openssh(LineEnding::LF)?;
    let checking = async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let machines = machines(listener.local_addr()?.port());
        let declared = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [{ "id": "environment:production", "machines": machines }] });
        check(&Checkout::of(Project::from_json(&serde_json::to_vec(&declared)?)?.into_document())?, listener).await
    };
    temp_env::with_vars(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_API_KEY"].map(|name| (name, Some(login.as_str()))), || runtime()?.block_on(checking))
}

async fn plan(trial: &Checkout, serving: impl Future<Output = Outcome<!>>, check: impl FnOnce(&[DeploymentError]) -> Outcome) -> Outcome {
    let (run, apps) = (Run::new("plan", trial.host.started), Apps::new());
    let intended = Intended::read(&run, &trial.document, &trial.environment, &trial.host).await?;
    let proposal = tokio::select! {
        planned = Box::pin(Proposal::prepare(&run, &intended, &apps, &trial.host)) => planned?,
        served = serving => match served? {},
    };
    check(&proposal.report().inventory().ok_or("the plan observed no machine")?.failures)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_login_that_a_jump_host_refuses_is_reported_at_the_jump_host() -> Outcome {
    let (web, api) = ("machine:web".parse::<Address>()?, "machine:api".parse::<Address>()?);
    let machines = |port: u16| {
        let jump = json!({ "id": web, "capacity": { "ssh": { "host": "127.0.0.1", "port": port } } });
        vec![jump, json!({ "id": api, "capacity": { "ssh": { "host": "10.0.0.2" } }, "connection": { "jump": web } })]
    };
    observe(machines, async |trial, listener| {
        plan(trial, refuse_logins(listener, key(SERVED)), |failures| {
            let blamed = failures.iter().filter_map(|failure| match failure {
                DeploymentError::At { subject: Subject::Declared(target), source } if *target == api => Some(source.as_ref()),
                _ => None,
            });
            assert_matches!(
                blamed.collect::<Vec<_>>().as_slice(),
                [DeploymentError::At { subject: Subject::Declared(jump), source }]
                    if *jump == web && matches!(source.as_ref(), DeploymentError::Ssh(failure) if matches!(**failure, SshError::Login { partial: false, .. })),
                "{failures:?}"
            );
            Ok(())
        })
        .await
    })
}

#[rstest]
#[case::nothing_known("", None, None, true)]
#[case::known_key("* <served>", None, None, true)]
#[case::other_key_than_known("* <other>", None, None, false)]
#[case::recorded_key("* <other>", Some(SERVED), None, true)]
#[case::other_key_than_recorded("* <served>", Some(OTHER), None, false)]
#[case::successor_of_a_revoked_record("@revoked * <other>\n* <served>", Some(OTHER), None, true)]
#[case::no_successor_of_a_revoked_record("@revoked * <other>", Some(OTHER), None, false)]
#[case::declared_key("* <other>", Some(OTHER), Some(SERVED), true)]
#[case::revoked_declaration("@revoked * <served>\n* <served>", None, Some(SERVED), false)]
fn a_host_key_is_decided_by_the_declaration_then_the_record_then_known_hosts(
    #[case] known_hosts: &str,
    #[case] recorded: Option<u8>,
    #[case] declared: Option<u8>,
    #[case] is_trusted: bool,
) -> Outcome {
    let public = |seed| key(seed).public_key().to_string();
    let connection = declared.map_or_else(|| json!({}), |seed| json!({ "host": { "hostKey": public(seed) } }));
    let machines = |port: u16| vec![json!({ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": port } }, "connection": connection })];
    observe(machines, async |trial, listener| {
        let folder = trial.host.home.join(".ssh");
        fs_err::create_dir_all(&folder)?;
        fs_err::write(folder.join("known_hosts"), known_hosts.replace("<served>", &public(SERVED)).replace("<other>", &public(OTHER)))?;
        if let Some(seed) = recorded {
            let web = "machine:web".parse()?;
            trial.update(|state| state.hosts.insert(web, public(seed))).await?;
        }
        plan(trial, refuse_logins(listener, key(SERVED)), |failures| {
            let refusals = failures.iter().filter_map(|failure| {
                let source = iter::successors(Some(failure), |failure| match failure {
                    DeploymentError::At { source, .. } | DeploymentError::During { source, .. } => Some(source.as_ref()),
                    _ => None,
                });
                match source.last()? {
                    DeploymentError::Ssh(refusal) => Some(refusal.as_ref()),
                    _ => None,
                }
            });
            match refusals.collect::<Vec<_>>().as_slice() {
                [SshError::Login { .. }] => assert!(is_trusted, "the host key was accepted"),
                [SshError::HostKey { .. }] => assert!(!is_trusted, "{failures:?}"),
                _ => return Err(format!("expected one refusal: {failures:?}").into()),
            }
            Ok(())
        })
        .await
    })
}

#[test]
fn a_lost_machine_is_not_dialed() -> Outcome {
    let machines = |port: u16| vec![json!({ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": port } } })];
    observe(machines, async |trial, listener| {
        let web = "machine:web".parse::<Address>()?;
        let loss = MachineLoss { since: trial.host.started, confirmation: Confirmation::Supplier { reason: "terminated".to_owned() }, abandons: None, resumes: None };
        let mut record = Record::<Infrastructure>::default();
        record.intend(&web.operation(), Action::Run, loss.into(), Some(LossStage::Fencing.into()), None)?;
        trial.update(|state| state.operations.insert(web, record)).await?;
        let dialed = async { listener.accept().await.map_err(Into::into).and_then(|(_, peer)| Err(format!("{peer} dialed the lost machine").into())) };
        plan(trial, dialed, |_| Ok(())).await
    })
}
