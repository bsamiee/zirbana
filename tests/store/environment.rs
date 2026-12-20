use core::assert_matches;
use core::future::pending;
use core::time::Duration;
use std::env;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use oci_spec::image::Digest;
use rustix::process::Signal;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;
use zirbana_document::wire::read;
use zirbana_state::bucket::{Holder, Revision};
use zirbana_state::environment::{DeploymentIdentity, EnvironmentStore};
use zirbana_state::error::{JournalConflict, StateError};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};

// --- [RECOVERY] -------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("controller never reported a recorded provider request")]
    Deadline(#[from] tokio::time::error::Elapsed),
}

#[tokio::test]
async fn reopening_after_controller_death_recovers_the_request_and_keeps_both_releases() -> Result<(), Failure> {
    const CONTROLLER: &str = "ZIRBANA_TEST_INTERRUPTED_ENVIRONMENT_STORE";
    const CASE: &str = concat!(module_path!(), "::reopening_after_controller_death_recovers_the_request_and_keeps_both_releases");
    let holder: Holder = read(include_bytes!("../fixtures/store/lock.json"))?;
    let backend = Name::try_new("tools")?;
    let production = Name::try_new("production")?;
    let machine = "machine:web-1".parse::<Id<{ Kind::Machine }>>()?;
    let when = holder.started;
    let first = DeploymentIdentity { revision: Revision { at: when, id: Uuid::from_u128(0x7945_5973_6BD7_4A2A_B91A_D197_587C_FF22) }, fingerprint: "checkout-a".into() };
    let allocation = OperationId { revision: first.revision, target: OperationTarget::Machine(machine.clone()), action: OperationAction::Create };
    let receipt = NativeReceipt::ProviderAllocation { identity: "droplet:1793".into(), receipt: json!({"id": 1793, "action": 20748}) };

    if let Some(directory) = env::var_os(CONTROLLER) {
        let store = EnvironmentStore::File { store: Path::new(&directory), backend: &backend };
        let (mut state, mut claim) = store.open(&production, &holder).await?;
        claim.begin_release(&mut state, first, OperationAction::Apply, None, when).await?;
        let request = claim.intend(&mut state, &allocation, when, Some(machine)).await?;
        claim.receive(&mut state, &allocation, receipt).await?;
        writeln!(io::stderr(), "{request}")?;
        pending::<()>().await;
        return claim.release().await.map_err(Failure::from);
    }

    let directory = tempfile::tempdir()?;
    let store = EnvironmentStore::File { store: directory.path(), backend: &backend };
    let planned = store.read(&production).await?.basis()?;
    let selector = CASE.split_once("::").map_or(CASE, |(_, test)| test);
    let mut child =
        Command::new(env::current_exe()?).args(["--exact", selector, "--nocapture"]).env(CONTROLLER, directory.path()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    let stderr = child.stderr.take().ok_or_else(|| io::Error::other("controller stderr is absent"))?;
    let mut reported = String::new();
    timeout(Duration::from_secs(15), BufReader::new(stderr).read_line(&mut reported)).await??;
    let request: Uuid = reported.trim().parse().map_err(|error| io::Error::other(format!("invalid controller request {reported:?}: {error}")))?;
    child.kill().await?;
    assert_eq!(child.wait().await?.signal(), Some(Signal::KILL.as_raw()), "the allocating controller was killed while holding its claim");

    let recovery = Holder { user: "bob".into(), ..holder };
    let (mut state, mut claim) = store.open(&production, &recovery).await?;
    let reopened = state.basis()?;
    assert_matches!(claim.require_basis(planned).await, Err(StateError::Stale { expected, actual }) if expected == planned && actual == reopened && expected != actual,
        "plan taken before the interrupted write must be refused with both bases");
    claim.require_basis(reopened).await?;
    assert_eq!((state.pending.as_ref(), state.applied.as_ref()), (Some(&first), None), "an interrupted release remains pending");
    let operation = state.journal().get(&allocation).ok_or_else(|| io::Error::other("provider intent disappeared after restart"))?;
    assert_eq!(
        (operation.request(), operation.machine(), operation.receipts(), operation.outcome()),
        (request, Some(&machine), core::slice::from_ref(&receipt), None),
        "recover the original request, machine and native receipt before settling the operation"
    );

    let second = DeploymentIdentity { revision: Revision { at: when, id: Uuid::from_u128(0xBC6F_5AAE_8A11_4758_AE07_15E9_E428_6792) }, fingerprint: "checkout-b".into() };
    let competing = OperationId { revision: second.revision, ..allocation.clone() };
    assert_matches!(claim.intend(&mut state, &competing, when, Some(machine.clone())).await,
        Err(StateError::Operation { id, issue: JournalConflict::Pending { request: held, prior } }) if *id == competing && held == request && *prior == allocation,
        "a new release cannot repeat an unresolved create for the same machine");
    assert_eq!(claim.intend(&mut state, &allocation, when, Some(machine)).await?, request, "re-entering the intent returns the original provider request");
    claim.finish(&mut state, &allocation, OperationOutcome::Applied, when).await?;

    let release = OperationId { revision: first.revision, target: OperationTarget::Release, action: OperationAction::Apply };
    let digest: Digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".parse().map_err(io::Error::other)?;
    claim.complete(&mut state, &release, NativeReceipt::ReleaseGuard { digest: digest.clone() }, when).await?;
    claim.applied(&mut state, first.clone()).await?;
    let release = claim.begin_release(&mut state, second.clone(), OperationAction::Apply, None, when).await?;
    claim.complete(&mut state, &release, NativeReceipt::ReleaseGuard { digest }, when).await?;
    claim.applied(&mut state, second.clone()).await?;
    claim.release().await?;

    let observed = store.inspect(&production).await?;
    let current = observed.state.ok_or_else(|| io::Error::other("published environment is absent"))?;
    assert_eq!(
        (current.applied.as_ref(), current.pending.as_ref(), observed.revisions),
        (Some(&second), None, vec![second.revision, first.revision]),
        "the latest state and the two committed revisions are visible after reopening"
    );
    let earlier = store.revision(&production, first.revision).await?.ok_or_else(|| io::Error::other("first release snapshot is absent"))?;
    let operation = earlier.journal().get(&allocation).ok_or_else(|| io::Error::other("archived provider intent disappeared"))?;
    assert_eq!(
        (earlier.applied.as_ref(), earlier.pending.as_ref(), operation.request(), operation.receipts(), operation.outcome()),
        (Some(&first), None, request, core::slice::from_ref(&receipt), Some(&OperationOutcome::Applied)),
        "the older snapshot still identifies the first release and its one completed allocation"
    );
    assert!(earlier.journal().get(&release).is_none(), "the first snapshot predates the second release intent");
    Ok(())
}
