use core::assert_matches;
use core::future::pending;
use core::time::Duration;
use std::env;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use jiff::Timestamp;
use oci_spec::image::Digest;
use rustix::process::Signal;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
<<<<<<< /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/tree/tests/crates/infrastructure/state/environment.rs
use zirbana_state::environment::{ClaimStore, DeploymentIdentity, Holder};
use zirbana_state::errors::{StateFailure, StateLocation};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
||||||| /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/base/tests/crates/infrastructure/state/environment.rs
use zirbana_state::environment::{ClaimStore, DeploymentIdentity};
use zirbana_state::errors::{JournalConflict, StateFailure, StateLocation};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::{Holder, Revision};
=======
use zirbana_state::environment::{ClaimStore, DeploymentIdentity, Snapshot};
use zirbana_state::errors::{JournalConflict, StateFailure, StateLocation};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::{Holder, Revision};
>>>>>>> /tmp/tmp.xoG8dqdw2s

use super::bucket::ann;

// --- [RECOVERY] -------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error(transparent)]
    Store(#[from] StateFailure),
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
    let holder = ann()?;
    let backend = Name::try_new("tools")?;
    let production = Name::try_new("production")?;
    let machine = "machine:web-1".parse::<Id<{ Kind::Machine }>>()?;
    let when = holder.started;
    let first = DeploymentIdentity { revision: Revision { at: when, id: Uuid::from_u128(0x7945_5973_6BD7_4A2A_B91A_D197_587C_FF22) }, fingerprint: "checkout-a".into() };
    let allocation = OperationId { revision: first.revision, target: OperationTarget::Machine(machine.clone()), action: OperationAction::Create };
    let accepted = NativeReceipt::ProviderOperation { locator: "droplet-actions/20748".into(), operation: json!({"id": 20748, "status": "in-progress"}) };
    let receipt = NativeReceipt::ProviderAllocation { identity: "droplet:1793".into(), receipt: json!({"id": 1793, "action": 20748}) };

    if let Some(directory) = env::var_os(CONTROLLER) {
        let store = ClaimStore::File { store: directory.into(), backend };
        let mut claim = store.open::<()>(&production, &holder).await?;
        claim.begin_release(first, OperationAction::Apply, None, when).await?;
        let request = claim.intend(&allocation, when, Some(machine)).await?;
        claim.receive(&allocation, accepted).await?;
        writeln!(io::stderr(), "{request}")?;
        pending::<()>().await;
        return claim.release().await.map_err(Failure::from);
    }

    let directory = tempfile::tempdir()?;
    let store = ClaimStore::File { store: directory.path().to_owned(), backend };
    let planned = store.read::<()>(&production).await?.basis()?;
    let selector = CASE.split_once("::").map_or(CASE, |(_, test)| test);
    let mut child =
        Command::new(env::current_exe()?).args(["--exact", selector, "--nocapture"]).env(CONTROLLER, directory.path()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    let stderr = child.stderr.take().ok_or_else(|| io::Error::other("controller stderr is absent"))?;
    let mut reported = String::new();
    timeout(Duration::from_secs(15), BufReader::new(stderr).read_line(&mut reported)).await??;
    let request: Uuid = reported.trim().parse().map_err(|error| io::Error::other(format!("invalid controller request {reported:?}: {error}")))?;
    let recovery = Holder { user: "bob".into(), ..holder.clone() };
    let lock = directory.path().join("tools/environment/production.lock");
    assert_eq!(store.inspect::<()>(&production).await?.holder, Some(holder.clone()));
    assert_matches!(store.open::<()>(&production, &recovery).await,
        Err(StateFailure::FileHeld { at, holder: Some(held) }) if at == lock && *held == holder);
    child.kill().await?;
    assert_eq!(child.wait().await?.signal(), Some(Signal::KILL.as_raw()), "the allocating controller was killed while holding its claim");
    assert_eq!(store.inspect::<()>(&production).await?.holder, None);

    let mut claim = store.open::<()>(&production, &recovery).await?;
    let reopened = claim.state().basis()?;
    assert_matches!(claim.require_basis(planned).await, Err(StateFailure::Changed { at: StateLocation::File(file) }) if file == lock.with_extension("json"),
        "a plan taken before the interrupted write must be refused");
    claim.require_basis(reopened).await?;
    assert_eq!((claim.state().pending(), claim.state().applied()), (Some(&first), None), "an interrupted release remains pending");
    let operation = claim.state().journal().require(&allocation)?;
    assert_eq!(
        (operation.request(), operation.machine(), operation.receipts(), operation.outcome()),
        (request, Some(&machine), core::slice::from_ref(&accepted), None),
        "recover the original request, machine and native receipt before settling the operation"
    );
    assert_matches!(claim.finish(&allocation, OperationOutcome::Applied, when).await,
        Err(StateFailure::Operation { id, .. }) if *id == allocation,
        "the provider acknowledged the request and still owes an allocation");

    let forged = DeploymentIdentity { fingerprint: "unrelated-build".into(), ..first.clone() };
    assert_matches!(claim.begin_release(forged, OperationAction::Apply, None, when).await,
        Err(StateFailure::Release { revision, .. }) if revision == first.revision,
        "another build must not inherit the interrupted release's operation and its provider request");
    assert_eq!(store.read::<()>(&production).await?.basis()?, reopened);
    assert_eq!(claim.state().basis()?, reopened);

    let second = DeploymentIdentity { revision: Revision { at: when, id: Uuid::from_u128(0xBC6F_5AAE_8A11_4758_AE07_15E9_E428_6792) }, fingerprint: "checkout-b".into() };
    let competing = OperationId { revision: second.revision, action: OperationAction::Adopt, ..allocation.clone() };
    assert_matches!(claim.intend(&competing, when, Some(machine.clone())).await,
        Err(StateFailure::Operation { id, reason }) if *id == competing && reason.contains(&request.to_string()),
        "a new release cannot repeat an unresolved create for the same machine");
    assert_matches!(claim.intend(&allocation, when, Some("machine:web-2".parse()?)).await,
        Err(StateFailure::Operation { id, .. }) if *id == allocation);
    assert_eq!(claim.intend(&allocation, when, Some(machine)).await?, request, "re-entering the intent returns the original provider request");
    let completed = when.checked_add(jiff::SignedDuration::from_secs(1)).map_err(io::Error::other)?;
    claim.complete(&allocation, receipt.clone(), completed).await?;
    let committed = claim.state().basis()?;
    claim.complete(&allocation, receipt.clone(), when).await?;
    assert_eq!(claim.state().basis()?, committed, "a duplicate receipt leaves the confirmed basis intact");

    let first_commit = OperationId { revision: first.revision, target: OperationTarget::Release, action: OperationAction::Apply };
    let digest: Digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".parse().map_err(io::Error::other)?;
    claim.update(|draft| draft.commit_release(&first_commit, digest.clone(), when)).await?;
    let release = claim.begin_release(second.clone(), OperationAction::Apply, None, when).await?;
    claim.update(|draft| draft.commit_release(&release, digest, when)).await?;
    claim.release().await?;

    let observed = store.inspect::<()>(&production).await?;
    let current = observed.state.ok_or_else(|| io::Error::other("published environment is absent"))?;
    assert_eq!(
        (current.applied(), current.pending(), observed.revisions),
        (Some(&second), None, vec![second.revision, first.revision]),
        "the latest state and the two committed revisions are visible after reopening"
    );
    let earlier = store.revision::<()>(&production, first.revision).await?.ok_or_else(|| io::Error::other("first release snapshot is absent"))?;
    let recorded = earlier.journal().require(&allocation)?;
    assert_eq!(
        (earlier.applied(), earlier.pending(), recorded.request(), recorded.receipts(), recorded.outcome(), recorded.completed_at()),
        (Some(&first), None, request, [accepted, receipt].as_slice(), Some(&OperationOutcome::Applied), Some(completed)),
        "the older snapshot still identifies the first release and its one completed allocation"
    );
    assert!(earlier.journal().get(&release).is_none(), "the first snapshot predates the second release intent");
    Ok(())
}

#[tokio::test]
async fn a_failed_archive_write_leaves_the_pending_release_available_for_retry() -> Result<(), Failure> {
    let holder = ann()?;
    let directory = tempfile::tempdir()?;
    let production = Name::try_new("production")?;
    let store = ClaimStore::File { store: directory.path().to_owned(), backend: Name::try_new("tools")? };
    let mut claim = store.open::<()>(&production, &holder).await?;
    let when = holder.started;
    let identity = DeploymentIdentity { revision: Revision::new(when), fingerprint: "checkout-c".into() };
    let release = claim.begin_release(identity.clone(), OperationAction::Apply, None, when).await?;
    let history = directory.path().join("tools/environment/production.history");
    fs_err::write(&history, b"a regular file prevents creation of the history directory")?;
    let pending = store.read::<()>(&production).await?.basis()?;
    let guard: Digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".parse().map_err(io::Error::other)?;

    let refused = claim.update(|draft| draft.commit_release(&release, guard.clone(), when)).await;
    assert_matches!(refused, Err(StateFailure::Io(source)) if source.kind() == io::ErrorKind::AlreadyExists && source.to_string().contains(&history.display().to_string()));
    assert_eq!((claim.reconcile().await?, store.read::<()>(&production).await?.basis()?), (pending, pending));
    let observed = store.inspect::<()>(&production).await?;
    let state = observed.state.ok_or_else(|| io::Error::other("pending release disappeared"))?;
    assert_eq!((state.pending(), state.applied(), state.journal().require(&release)?.outcome()), (Some(&identity), None, None));
    assert_eq!(observed.revisions, Vec::<Revision>::new());

    fs_err::remove_file(&history)?;
    claim.require_basis(pending).await?;
    claim.update(|draft| draft.commit_release(&release, guard.clone(), when)).await?;
    claim.release().await?;
    let snapshot = store.revision::<()>(&production, identity.revision).await?.ok_or_else(|| io::Error::other("retried release did not publish a snapshot"))?;
    let settled = snapshot.journal().require(&release)?;
    assert_eq!((snapshot.applied(), settled.outcome(), settled.receipts()), (Some(&identity), Some(&OperationOutcome::Applied), [NativeReceipt::ReleaseGuard { digest: guard }].as_slice()));

    let archived = history.join(format!("{}.json", identity.revision.id));
    fs_err::remove_file(&archived)?;
    assert_matches!(store.revision::<()>(&production, identity.revision).await,
        Err(StateFailure::Unread { at: StateLocation::File(path), .. }) if path == archived);
    assert_eq!(store.read::<()>(&production).await?.applied(), Some(&identity));
    Ok(())
}

#[test]
fn a_new_release_settles_the_work_of_the_one_it_replaces_and_keeps_provider_requests_open() -> Result<(), Box<dyn core::error::Error>> {
    let (first, second) = (Timestamp::constant(1_795_592_607, 0), Timestamp::constant(1_795_592_707, 0));
    let mut state = Snapshot::default();
    let [replaced, current] = [first, second].map(|at| DeploymentIdentity { revision: Revision::new(at), fingerprint: at.to_string() });
    let release = state.begin_release(replaced.clone(), OperationAction::Apply, None, first)?;
    let of = |target, action| OperationId { revision: replaced.revision, target, action };
    let machine = OperationTarget::Machine("machine:box".parse()?);
    let process = OperationTarget::Process { machine: "machine:box".parse()?, app: "app:web".parse()?, process: Name::try_new("web")?, replica: None };
    let network = of(OperationTarget::VirtualNetwork(Name::try_new("main")?), OperationAction::Create);
    let created = of(machine.clone(), OperationAction::Create);
    for id in [&of(machine, OperationAction::Apply), &of(process, OperationAction::Apply), &network, &created] {
        state.journal_mut().intend(id, first, None)?;
    }
    let begun = state.begin_release(current.clone(), OperationAction::Apply, None, second)?;
    assert_eq!(state.journal().unsettled().map(|(id, _)| id).collect::<Vec<_>>(), [&network, &created, &begun]);
    assert_eq!((state.pending(), state.journal().require(&release)?.completed_at()), (Some(&current), Some(second)));
    Ok(())
}
