use core::assert_matches;
use core::future::pending;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;

use jiff::Timestamp;
use oci_spec::image::Digest;
use rstest::rstest;
use rustix::process::Signal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{Map, serde_as};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_state::environment::{Claim, ClaimStore, DeploymentIdentity, Holder, Snapshot};
use zirbana_state::errors::{StateFailure, StateLocation};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use super::bucket::ann;

// --- [VALUES] --------------------------------------------------------------------------

const EMPTY_DIGEST: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Digest(#[from] oci_spec::OciSpecError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("controller never reported a recorded provider request")]
    Deadline(#[from] tokio::time::error::Elapsed),
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stage {
    replicas: u32,
    #[serde_as(as = "Map<_, _>")]
    limits: Vec<(String, u32)>,
}

struct Review {
    directory: TempDir,
    store: ClaimStore,
    environment: Name,
    holder: Holder,
    original: Snapshot<[Stage; 2]>,
    operation: OperationId,
    request: Uuid,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn polled(status: &str) -> NativeReceipt { NativeReceipt::ProviderOperation { locator: "droplet-actions/20748".into(), operation: json!({"id": 20748, "status": status}) } }

fn reorder([first, ..]: &mut [Stage; 2]) { first.limits.reverse(); }

const fn scale([_, last]: &mut [Stage; 2]) { last.replicas = 7; }

impl Review {
    async fn new() -> Result<Self, Failure> {
        let (holder, directory, environment) = (ann()?, tempfile::tempdir()?, Name::try_new("production")?);
        let store = ClaimStore::File { store: directory.path().to_owned(), backend: Name::try_new("tools")? };
        let operation = OperationId { revision: Revision::new(holder.started), target: OperationTarget::Machine("machine:web-1".parse()?), action: OperationAction::Create };
        let mut claim = store.open::<[Stage; 2]>(&environment, &holder).await?;
        claim.execute(EMPTY_DIGEST.parse()?);
        let request = claim
            .update(|draft| {
                draft.contents = [Stage { replicas: 1, limits: vec![("memory".into(), 512), ("cpu".into(), 2)] }, Stage { replicas: 3, limits: vec![("cpu".into(), 4), ("memory".into(), 1024)] }];
                let request = draft.journal_mut().intend(&operation, holder.started, None)?;
                draft.journal_mut().receive(&operation, polled("in-progress"))?;
                Ok::<_, StateFailure>(request)
            })
            .await?;
        claim.release().await?;
        let original = store.read(&environment).await?;
        Ok(Self { directory, store, environment, holder, original, operation, request })
    }

    fn file(&self) -> PathBuf { self.directory.path().join("tools/environment/production.json") }

    async fn open(&self) -> Result<Claim<'_, [Stage; 2]>, StateFailure> { self.store.open(&self.environment, &self.holder).await }

    async fn update(&self, executing: Option<Digest>, change: fn(&mut [Stage; 2])) -> Result<Snapshot<Value>, StateFailure> {
        let mut claim = self.open().await?;
        executing.into_iter().for_each(|plan| claim.execute(plan));
        claim
            .update(|draft| {
                change(&mut draft.contents);
                Ok::<_, StateFailure>(())
            })
            .await?;
        claim.release().await?;
        self.store.read(&self.environment).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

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
    let accepted = polled("in-progress");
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
    let mut child = Command::new(env::current_exe()?)
        .args(["--exact", selector, "--nocapture"])
        .env_clear()
        .env(CONTROLLER, directory.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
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
    let digest = EMPTY_DIGEST.parse::<Digest>()?;
    assert_eq!(claim.update(|draft| draft.commit_release(&first_commit, digest.clone(), when)).await?, first);
    let release = claim.begin_release(second.clone(), OperationAction::Apply, None, when).await?;
    assert_eq!(claim.update(|draft| draft.commit_release(&release, digest, when)).await?, second);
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
    assert_eq!(earlier.journal().get(&release), None, "the first snapshot predates the second release intent");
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
    let obstruction = b"a regular file prevents creation of the history directory";
    fs_err::write(&history, obstruction)?;
    let pending = store.read::<()>(&production).await?.basis()?;
    let guard = EMPTY_DIGEST.parse::<Digest>()?;

    let refused = claim.update(|draft| draft.commit_release(&release, guard.clone(), when)).await;
    assert_matches!(refused, Err(StateFailure::Io(source)) if source.kind() == io::ErrorKind::AlreadyExists);
    assert_eq!(fs_err::read(&history)?, obstruction);
    assert_eq!((claim.state().pending(), claim.state().applied(), claim.state().basis()?), (Some(&identity), None, pending), "failed archive cannot commit the draft in memory");
    assert_eq!((claim.reconcile().await?, store.read::<()>(&production).await?.basis()?), (pending, pending));
    let observed = store.inspect::<()>(&production).await?;
    let state = observed.state.ok_or_else(|| io::Error::other("pending release disappeared"))?;
    let open = state.journal().require(&release)?;
    assert_eq!((state.pending(), state.applied(), open.receipts(), open.outcome()), (Some(&identity), None, [].as_slice(), None));
    assert_eq!(observed.revisions, Vec::<Revision>::new());

    fs_err::remove_file(&history)?;
    claim.require_basis(pending).await?;
    assert_eq!(claim.update(|draft| draft.commit_release(&release, guard.clone(), when)).await?, identity);
    claim.release().await?;
    let published = store.inspect::<()>(&production).await?;
    assert_eq!((published.state.as_ref().and_then(Snapshot::applied), published.revisions), (Some(&identity), vec![identity.revision]));
    let snapshot = store.revision::<()>(&production, identity.revision).await?.ok_or_else(|| io::Error::other("retried release did not publish a snapshot"))?;
    let settled = snapshot.journal().require(&release)?;
    assert_eq!(
        (snapshot.applied(), snapshot.pending(), settled.request(), settled.outcome(), settled.receipts(), settled.completed_at()),
        (Some(&identity), None, open.request(), Some(&OperationOutcome::Applied), [NativeReceipt::ReleaseGuard { digest: guard }].as_slice(), Some(when))
    );

    let archived = history.join(format!("{}.json", identity.revision.id));
    fs_err::remove_file(&archived)?;
    assert_matches!(store.revision::<()>(&production, identity.revision).await,
        Err(StateFailure::Unread { at: StateLocation::File(path), .. }) if path == archived);
    assert_eq!(store.read::<()>(&production).await?.applied(), Some(&identity));
    Ok(())
}

#[test]
fn replacing_a_release_rejects_its_work_and_keeps_provider_requests_open() -> Result<(), Failure> {
    let (first, second) = (Timestamp::constant(1_795_592_607, 0), Timestamp::constant(1_795_592_707, 0));
    let mut state = Snapshot::<()>::default();
    let [prior, current] = [(1, first), (2, second)].map(|(id, at)| DeploymentIdentity { revision: Revision { at, id: Uuid::from_u128(id) }, fingerprint: at.to_string() });
    let release = state.begin_release(prior.clone(), OperationAction::Apply, None, first)?;
    let of = |target, action| OperationId { revision: prior.revision, target, action };
    let machine = "machine:box".parse::<Id<{ Kind::Machine }>>()?;
    let host = of(OperationTarget::Machine(machine.clone()), OperationAction::Apply);
    let process = of(OperationTarget::Process { machine: machine.clone(), app: "app:web".parse()?, process: Name::try_new("web")?, replica: None }, OperationAction::Apply);
    let network = of(OperationTarget::VirtualNetwork(Name::try_new("main")?), OperationAction::Create);
    let created = of(OperationTarget::Machine(machine), OperationAction::Create);
    let release_request = state.journal().require(&release)?.request();
    let mut intend = |id: &OperationId| state.journal_mut().intend(id, first, None);
    let host_request = intend(&host)?;
    let process_request = intend(&process)?;
    let network_request = intend(&network)?;
    let create_request = intend(&created)?;
    state.journal_mut().receive(&created, polled("in-progress"))?;

    let begun = state.begin_release(current.clone(), OperationAction::Apply, None, second)?;
    assert_eq!((state.pending(), state.applied(), &begun), (Some(&current), None, &OperationId { revision: current.revision, target: OperationTarget::Release, action: OperationAction::Apply }));
    let rejected = state
        .journal()
        .iter()
        .filter(|(_, operation)| matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
        .map(|(id, operation)| (operation.request(), (id, operation.completed_at())))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(rejected, [(release_request, (&release, Some(second))), (host_request, (&host, Some(second))), (process_request, (&process, Some(second)))].into());
    let open = state.journal().unsettled().map(|(id, operation)| (operation.request(), (id, operation.receipts()))).collect::<BTreeMap<_, _>>();
    let next_request = state.journal().require(&begun)?.request();
    assert_eq!(open, [(network_request, (&network, [].as_slice())), (create_request, (&created, [polled("in-progress")].as_slice())), (next_request, (&begun, [].as_slice()))].into());
    Ok(())
}

// --- [REVIEW]

#[rstest]
#[case::stage_order(|draft: &mut Snapshot<[Stage; 2]>, _: &OperationId| {
    draft.contents.reverse();
    Ok(())
})]
#[case::replica_count(|draft: &mut Snapshot<[Stage; 2]>, _: &OperationId| {
    scale(&mut draft.contents);
    Ok(())
})]
#[case::provider_receipt(|draft: &mut Snapshot<[Stage; 2]>, operation: &OperationId| draft.journal_mut().receive(operation, polled("completed")))]
#[tokio::test]
async fn an_external_change_invalidates_both_the_writer_and_a_saved_review(#[case] edit: fn(&mut Snapshot<[Stage; 2]>, &OperationId) -> Result<(), StateFailure>) -> Result<(), Failure> {
    let review = Review::new().await?;
    let basis = review.original.basis()?;
    let file = review.file();
    let mut writer = review.open().await?;
    let mut external = review.original.clone();
    edit(&mut external, &review.operation)?;
    let edited = serde_json::to_string(&external)?;
    fs_err::write(&file, &edited)?;

    let publication = writer
        .update(|draft| {
            let [first, ..] = &mut draft.contents;
            first.replicas = 5;
            Ok(())
        })
        .await;
    let retained = writer.state().basis()?;
    writer.release().await?;
    assert_matches!(publication, Err(StateFailure::Changed { at: StateLocation::File(path) }) if path == file, "stale writer");
    assert_eq!(retained, basis, "a refused writer keeps the snapshot it opened");
    assert_eq!(fs_err::read_to_string(&file)?, edited, "the writer must preserve the external change");

    let mut reviewer = review.open().await?;
    let authorization = reviewer.require_basis(basis).await;
    reviewer.release().await?;
    assert_matches!(authorization, Err(StateFailure::Changed { at: StateLocation::File(path) }) if path == file, "stale review");
    assert_eq!(fs_err::read_to_string(&file)?, edited, "review must preserve the external change");
    Ok(())
}

#[tokio::test]
async fn a_review_and_a_writer_accept_reordered_keys_inside_a_stage() -> Result<(), Failure> {
    let review = Review::new().await?;
    let file = review.file();
    let original = fs_err::read_to_string(&file)?;
    let mut reordered = review.original.clone();
    reorder(&mut reordered.contents);
    let edited = serde_json::to_string(&reordered)?;
    fs_err::write(&file, &edited)?;

    let mut claim = review.open().await?;
    let [before, ..] = &review.original.contents;
    let [after, ..] = &claim.state().contents;
    assert_ne!(before.limits, after.limits, "the reopened snapshot must expose the changed insertion order");
    assert_matches!(claim.require_basis(review.original.basis()?).await, Ok(()), "review accepts the reordered limits");
    assert_eq!(fs_err::read_to_string(&file)?, edited, "reviewing equivalent input leaves it untouched");
    fs_err::write(&file, original)?;
    let publication = claim
        .update(|draft| {
            scale(&mut draft.contents);
            draft.journal_mut().receive(&review.operation, polled("completed"))
        })
        .await;
    claim.release().await?;
    assert_matches!(publication, Ok(()), "writer accepts the original key order restored under its claim");
    let written = review.store.read::<Value>(&review.environment).await?;
    assert_eq!(
        written.contents,
        json!([
            {"replicas": 1, "limits": {"cpu": 2, "memory": 512}},
            {"replicas": 7, "limits": {"cpu": 4, "memory": 1024}},
        ])
    );
    let recorded = written.journal().require(&review.operation)?;
    assert_eq!((recorded.request(), recorded.receipts(), recorded.outcome()), (review.request, [polled("in-progress"), polled("completed")].as_slice(), None), "both polls of the pending request");
    Ok(())
}

#[tokio::test]
async fn only_a_meaningful_write_transfers_or_clears_execution_ownership() -> Result<(), Failure> {
    let review = Review::new().await?;
    let first = EMPTY_DIGEST.parse::<Digest>()?;
    let second = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".parse::<Digest>()?;
    let small = json!({"replicas": 1, "limits": {"cpu": 2, "memory": 512}});
    let large = json!({"replicas": 3, "limits": {"cpu": 4, "memory": 1024}});
    let scaled = json!({"replicas": 7, "limits": {"cpu": 2, "memory": 512}});

    let unchanged = review.update(Some(second.clone()), reorder).await?;
    assert_eq!((unchanged.execution(), unchanged.basis()?, &unchanged.contents), (Some(&first), review.original.basis()?, &json!([small, large])), "a key reorder leaves the original plan in control");

    let reversed = review.update(Some(second.clone()), |stages| stages.reverse()).await?;
    assert_eq!((reversed.execution(), &reversed.contents), (Some(&second), &json!([large, small])), "reversing stage order belongs to the next plan");

    let unrelated = review.update(None, scale).await?;
    assert_eq!((unrelated.execution(), &unrelated.contents), (None, &json!([large, scaled])), "scaling outside a plan clears execution ownership");
    Ok(())
}
