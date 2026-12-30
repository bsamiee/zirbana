use core::{assert_matches, error::Error, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use axum::http::Method;
use futures::future::join;
use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{Index, select};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::hosting::Place;
use zirbana::names::Name;
use zirbana::overrides::Binding;
use zirbana::reference::{Address, ComputeTarget, Definition, Id, Rewrite, Segment};
use zirbana::{Document, Project, app::App, app::source::Source, decoding::read, environment::Environment, literal, machine::upkeep::Maintenance, project::Version};
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Shelf, connected};
use zirbana_compute::machines::Machine;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::observation::import_releases;
use zirbana_deployment::plan::report::PartialPlan;
use zirbana_deployment::plan::{Executable, inspect};
use zirbana_deployment::releases::{Outcome, apply, rollback};
use zirbana_deployment::requests::invoke;
use zirbana_deployment::requests::releases::{Destroy, Review};
use zirbana_deployment::requests::workloads::{Status, WorkloadRun};
use zirbana_deployment::retirement::{self, Difference, RemovalError, Selection, report};
use zirbana_deployment::state::release::{Contents, RefusedStart, Replica, Running, WaitingVersion};
use zirbana_deployment::state::retention::{Consumer, OpenJobs};
use zirbana_deployment::state::volumes::{AnonymousVolume, MountPoint};
use zirbana_deployment::state::work::{self, Infrastructure, Work};
use zirbana_deployment::state::{DeploymentIdentity, ReviewedRelease, Snapshot};
use zirbana_placement_tests::Backend;
use zirbana_provisioning::errors::ChangeError;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};
use zirbana_telemetry::storage::{BatchFilter, Query};
use zirbana_telemetry::{Batch, TelemetryStore, signals::text};
use zirbana_terminal::capture::Capture;

use crate::environments::{Checkout, Past, Recorded, Step, WithImage, contents, holder, pasts, runtime, served_image, stage};

// --- [VALUES] --------------------------------------------------------------------------

const WHOLE: Step = Step::Apply { chosen: Vec::new(), changed: Vec::new(), unfinished: Vec::new() };

const EDITS: [Edit; 7] = [Edit::Added, Edit::Enrolled, Edit::Forgotten, Edit::Interrupted, Edit::Protected, Edit::Replaced, Edit::Stored];

const ADDITIONS: [Edit; 4] = [Edit::Added, Edit::Enrolled, Edit::Interrupted, Edit::Stored];

const GRANTED: &str = "studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    State(#[from] StateFailure),
    #[error(transparent)]
    Deployment(Box<DeploymentError>),
    #[error("{0} is missing")]
    Missing(&'static str),
}

impl From<DeploymentError> for Failure {
    fn from(error: DeploymentError) -> Self { Self::Deployment(Box::new(error)) }
}

#[derive(Debug, Clone, Copy)]
enum Edit {
    Added,
    Enrolled,
    Forgotten,
    Interrupted,
    Protected,
    Replaced,
    Stored,
}

impl Edit {
    fn make(self, at: Index, state: &mut Snapshot) -> Result<Address, ChangeError<Address>> {
        let (instance, machine) = (literal!(Name, "primary"), literal!(Name, "box"));
        let address = match self {
            Self::Added | Self::Interrupted => Address::from(Segment::App(literal!(Name, "wiki"))).child(Segment::Release),
            Self::Enrolled => Segment::Machine(machine.clone()).into(),
            Self::Stored => Segment::Instance(instance.clone()).into(),
            Self::Forgotten | Self::Protected | Self::Replaced => at.get(&state.records.keys().cloned().collect::<Vec<_>>()).clone(),
        };
        match self {
            Self::Added | Self::Replaced => replace(state, &address)?,
            Self::Enrolled => state.hosts.extend(Id::try_from(machine).ok().map(|machine| (machine, "ssh-ed25519".to_owned()))),
            Self::Stored => {
                let replica = Replica { owner: address.clone(), target: Id::parse_name(machine.as_ref()).ok().map(ComputeTarget::Machine), number: None };
                state.volumes.anonymous.insert(MountPoint { replica, path: "/data".to_owned() }, AnonymousVolume { volume: instance.to_string(), created: None });
            }
            Self::Interrupted => {
                let record = state.records.entry(address.clone()).or_default();
                record.reject("superseded by the fixture".to_owned());
                record.intend(&address, Action::Update, Work::None, Some(stage().into()), None)?;
            }
            Self::Forgotten => state.records.retain(|held, _| *held != address),
            Self::Protected => state.records.entry(address.clone()).or_default().protect(true),
        }
        Ok(address)
    }
}

#[derive(Debug, PartialEq, Deserialize)]
struct Announced {
    on: BTreeSet<Address>,
    holding: Value,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Published {
    uses: Vec<((Address, Value), Announced)>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn replace(state: &mut Snapshot, address: &Address) -> Result<(), ChangeError<Address>> { replace_with(state, address, Work::None) }

fn replace_with(state: &mut Snapshot, address: &Address, work: Work) -> Result<(), ChangeError<Address>> {
    let record = state.records.entry(address.clone()).or_default();
    record.reject("superseded by the fixture".to_owned());
    record.intend(address, Action::Update, work, None, None)?;
    record.complete(Outputs::default());
    Ok(())
}

fn supplied(work: impl AsyncFnOnce() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let shelf = Shelf::digitalocean(|objects| {
        let size = json!({ "slug": "s-4vcpu-8gb", "available": true, "regions": ["nyc3"], "vcpus": 4, "memory": 8192, "disk": 160, "price_hourly": 0.071_43, "price_monthly": 48.0 });
        objects.stock("droplets", "droplets/7", &json!({ "id": 7 }));
        objects.stock("sizes", "sizes/s-4vcpu-8gb", &size);
    });
    let login = [("DIGITALOCEAN_TOKEN", Some("token")), ("SSH_AUTH_SOCK", None)];
    connected(WithImage(shelf), |_, runtime| temp_env::with_vars(login, || runtime.block_on(work())))
}

fn silent_server() -> Value {
    json!({ "id": "machine:web", "existing": "7", "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } }, "connection": { "identity": { "sshAgent": {} } } })
}

fn guarded() -> Result<Document, Box<dyn Error>> {
    let source = json!({ "image": { "reference": format!("127.0.0.1:1/web@sha256:{}", "0".repeat(64)) } });
    let subnet = json!({ "cidr": "10.20.1.0/24", "machines": ["machine:web"] });
    let network = json!({ "id": "network:shop", "blocks": ["10.20.0.0/16"], "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "operators": ["198.51.100.0/24"], "subnets": [subnet] });
    let document = json!({
        "schema": Version::VERSION,
        "backend": "tools",
        "apps": [{ "id": "app:web", "source": source, "processes": { "serve": {} } }],
        "environments": [{ "id": "environment:production", "machines": [silent_server()], "networks": [network] }],
    });
    Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
}

fn importing() -> Result<Document, Box<dyn Error>> { importing_from(&served_image("web")) }

fn importing_from(image: &str) -> Result<Document, Box<dyn Error>> {
    let source = json!({ "image": { "reference": image } });
    let app = |id: &str, resources: Value| json!({ "id": id, "source": source, "resources": resources, "processes": { "serve": {} } });
    let overrides = json!([{ "app": "app:shop", "resources": { "orders": { "granted": GRANTED } } }]);
    let document = json!({
        "schema": Version::VERSION,
        "backend": "tools",
        "apps": [app("app:web", json!({})), app("app:shop", json!({ "orders": { "postgres": {} } }))],
        "environments": [{ "id": "environment:production", "machines": [silent_server()], "overrides": overrides }],
    });
    Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
}

fn importing_release(document: &Document) -> Result<(Address, WaitingVersion), Box<dyn Error>> {
    let [_, shop] = document.apps.as_array().ok_or("the document declares two apps")?;
    let named = document.environments.first().ok_or("the document declares no environment")?;
    let machine = named.machines.first().ok_or("the environment declares no machine")?.id.clone();
    let (owner, mut record) = (Address::from(&shop.id), Record::<Infrastructure>::default());
    let images = BTreeMap::from([(ComputeTarget::from(machine.clone()), format!("sha256:{}", "1".repeat(64)).parse()?)]);
    let importing = Contents { overrides: named.overrides.clone(), ..contents(shop, Fingerprint::of(&"waiting")?) };
    record.intend(&owner.child(Segment::Release), Action::Update, importing.into(), None, None)?;
    record.complete(Outputs::new(work::Outputs::Release(Running { images, ..Running::default() })));
    let placed = BTreeMap::from([(owner.child(Segment::Process(literal!(Name, "serve"))), BTreeMap::from([(machine.into(), 1)]))]);
    let imports = BTreeMap::from([(GRANTED.parse()?, BTreeSet::new())]);
    Ok((owner, WaitingVersion { request: record.current.ok_or("the release has no request")?, placed, imports, refused: None }))
}

async fn waiting(document: Document, runs: bool, change: impl FnOnce(WaitingVersion) -> WaitingVersion) -> Result<Checkout, Box<dyn Error>> {
    let checkout = Checkout::of(document)?;
    let [web, shop] = checkout.document.apps.as_array().ok_or("the document declares two apps")?;
    let former = App { resources: BTreeMap::new(), ..shop.clone() };
    let (owner, next) = importing_release(&checkout.document)?;
    let recording = checkout.update(|state| {
        release(state, web, "first", Segment::Release.into())?;
        runs.then(|| release(state, &former, "first", Segment::Release.into())).transpose()?;
        state.waiting.insert(owner, change(next));
        Ok::<_, Box<dyn Error>>(())
    });
    recording.await??;
    Ok(checkout)
}

async fn repaired(checkout @ Checkout { document, environment, host, .. }: &Checkout) -> Result<(Option<Published>, Result<(), DeploymentError>), Box<dyn Error>> {
    let release = checkout.state().await?.releases.applied().ok_or("the state holds no release")?.revision.id;
    let repaired = Box::pin(rollback::reconcile(&Run::new("repair", host.started), document, environment, host, release)).await;
    Ok((checkout.published().await?.map(Published::deserialize).transpose()?, repaired))
}

fn published(document: &Document, on: &str) -> Result<Published, Box<dyn Error>> {
    let app = document.apps.last().ok_or("the document declares no app")?;
    let contract = json!({ "producer": "studio/production", "revision": "0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b" });
    Ok(Published { uses: vec![((Address::from(&app.id), contract), Announced { on: BTreeSet::from([on.parse()?]), holding: json!("awaited") })] })
}

fn release(state: &mut Snapshot, app: &App, version: &str, holder: Address) -> Result<(), Box<dyn Error>> {
    let (fingerprint, covered, revision) = (Fingerprint::of(&version)?, BTreeSet::from([holder]), Revision::new(Timestamp::now()));
    let address = Address::from(&app.id).child(Segment::Release);
    let record = state.records.entry(address.clone()).or_default();
    record.reject("superseded by the fixture".to_owned());
    record.intend(&address, Action::Update, contents(app, fingerprint).into(), None, Some(revision.id))?;
    record.complete(Outputs::new(work::Outputs::Release(Running::default())));
    state.releases.begin(&DeploymentIdentity { revision, fingerprint, source: None, restores: None, .. }, &covered)?;
    Ok(state.commit_release(&covered).map(drop)?)
}

async fn left(backend: &Backend, state: Snapshot) -> Result<Checkout, Failure> {
    let emptied = Environment { id: backend.environment.id.clone(), .. };
    let checkout = Checkout::of(Document { environments: vec![emptied], ..Document::new(backend.document.backend.clone()) })?;
    checkout.update(|held| *held = state).await?;
    Ok(checkout)
}

async fn planned(Checkout { document, environment, host, .. }: &Checkout) -> Result<(Box<Executable>, Graph<Infrastructure>), Failure> {
    let mut plan = Box::pin(inspect(&Run::new("plan", host.started), document, environment, &Apps::new(), host, true)).await?;
    let Some(saved) = plan.executable.take() else { return Err(DeploymentError::from(PartialPlan(Box::new(plan))).into()) };
    Ok((saved.0, plan.graph.take().ok_or(Failure::Missing("its changes"))?.0))
}

async fn applied(saved: &Executable, Checkout { document, host, .. }: &Checkout) -> Result<Outcome, DeploymentError> {
    Ok(Box::pin(saved.apply(&Run::new("apply", host.started), document, host)).await?.outcome)
}

fn is_refused_at(applied: &Result<Outcome, DeploymentError>, changed: &Address) -> bool {
    matches!(applied, Err(DeploymentError::Stale { reason, .. }) if reason.split_whitespace().any(|word| word == changed.to_string()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORY]

#[property_test]
fn a_committed_release_names_the_request_each_app_runs(#[strategy = pasts()] past: Past) {
    let mut recorded = Recorded::default();
    for step in &past.steps {
        recorded = recorded.after(&past.backend, step)?;
        let history = recorded
            .state
            .releases
            .history()
            .map(|committed| (committed.release, committed.apps.into_iter().map(|(app, request)| (app.into(), request)).collect::<BTreeMap<Name, _>>()))
            .collect::<Vec<_>>();
        let want = recorded.releases.iter().rev().cloned().collect::<Vec<_>>();
        prop_assert_eq!((history, recorded.state.releases.applied()), (want, recorded.releases.last().map(|(identity, _)| identity)), "after {:?}", step);
    }
    for (identity, _) in &recorded.releases {
        let revision = Revision { at: identity.revision.at.checked_add(SignedDuration::from_nanos(1))?, ..identity.revision };
        for reused in [DeploymentIdentity { fingerprint: Fingerprint::of(&"another definition")?, ..identity.clone() }, DeploymentIdentity { revision, ..identity.clone() }] {
            let refused = recorded.state.releases.begin(&reused, &BTreeSet::from([Segment::Release.into()]));
            assert_matches!(refused, Err(StateFailure::Conflict { .. }), "{} already names {identity:?}, cannot reuse it for {reused:?}", identity.revision.id);
        }
    }
}

#[property_test]
fn a_repair_of_one_app_takes_the_place_of_its_release(#[strategy = pasts()] past: Past, #[strategy = any::<Index>()] app: Index) {
    let mut state = past.recorded()?.after(&past.backend, &WHOLE)?.state;
    let released = |held: &Snapshot| held.releases.history().map(|committed| committed.release).collect::<Vec<_>>();
    let (before, repaired) = (released(&state), Address::from(&app.get(&past.backend.document.apps).id));
    let covered = BTreeSet::from([repaired.clone()]);
    state.releases.begin(before.first().ok_or(Failure::Missing("a committed release"))?, &covered)?;
    replace(&mut state, &repaired.child(Segment::Release))?;
    state.commit_release(&covered)?;
    prop_assert_eq!(released(&state), before, "after a repair of {}", repaired);
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_rename_moves_records_open_requests_and_history_once(#[strategy = pasts()] past: Past) {
    let mut state = Past { backend: past.backend.clone(), steps: iter::once(WHOLE).chain(past.steps.iter().cloned()).collect() }.recorded()?.state;
    let [definition, recorded] = [serde_json::to_string(&past.backend.document)?, serde_json::to_string(&state)?].map(|text| text.replace("app:api", "app:store"));
    let mut renamed = Document::decode(definition.as_bytes())?;
    let (former, current) = ("app:api".parse::<Address>()?, "app:store".parse::<Address>()?);
    let mut moved = read::<Snapshot>(recorded.as_bytes())?;
    let mut app = past.backend.document.apps.first().ok_or(Failure::Missing("api"))?.clone();
    let (name, process) = app.processes.iter_mut().next().ok_or(Failure::Missing("a process"))?;
    let dependency = Segment::Process(name.clone());
    process.entry = Some(nonempty_collections::nev![former.to_string()]);
    let object = ObjectReference::new::<Machine>(Identity { id: former.to_string(), immutable: former.to_string() }, None);
    let inputs = |owner: &Address| BTreeMap::from([(owner.child(dependency.clone()), object.clone())]);
    let identity = Fingerprint::of(&app)?;
    let address = former.child(Segment::Release);
    let pending = state.records.entry(address.clone()).or_default();
    pending.reject("superseded by the fixture".to_owned());
    pending.intend(&address, Action::Update, contents(&app, identity).into(), Some(stage().into()), None)?;
    let request = pending.latest.as_mut().ok_or(Failure::Missing("open release"))?;
    request.dependencies = BTreeSet::from([former.child(dependency.clone())]);
    request.inputs = inputs(&former);
    let store = renamed.apps.first_mut().ok_or(Failure::Missing("store"))?;
    app.id = store.id.clone();
    store.options.aliases = vec![former.into()];
    let expected = Request { work: contents(&app, identity).into(), inputs: inputs(&current), dependencies: BTreeSet::from([current.child(dependency.clone())]), ..request.clone() };
    moved.records.entry(current.child(Segment::Release)).or_default().latest = Some(expected);
    runtime()?.block_on(async {
        let checkout = Checkout::of(past.backend.document.clone())?;
        checkout.update(|held| *held = state).await?;
        let (renaming, at) = (checkout.store.clone().renaming(&renamed), &checkout.environment);
        let planned = renaming.read(at).await?;
        prop_assert_eq!(&planned.records, &moved.records, "the pending release keeps its command and input data");
        prop_assert_eq!(planned.releases.history().collect::<Vec<_>>(), moved.releases.history().collect::<Vec<_>>(), "the same requests run under the new name");
        prop_assert_eq!((&planned.declared, planned.releases.pending()), (&moved.declared, moved.releases.pending()));
        let renamed_basis = planned.fingerprint()?;
        let blog = renaming.open(at, Scope::write(["app:blog"]), &holder()).await?;
        prop_assert_eq!(checkout.state().await?.fingerprint()?, renamed_basis, "as the first run wrote it");
        let beside = renaming.open(at, Scope::write(["app:store"]), &holder()).await?;
        beside.release().await.and(blog.release().await)?;
        prop_assert_eq!(checkout.state().await?.fingerprint()?, renamed_basis, "after two more runs");
        Ok::<_, TestCaseError>(())
    })?;
}

#[rstest]
#[case::occupied(false)]
#[case::cycle(true)]
#[tokio::test]
async fn renames_refuse_to_merge_or_swap_owners(#[case] cycle: bool) -> Result<(), Box<dyn Error>> {
    let mut document = guarded()?;
    let checkout = Checkout::of(document.clone())?;
    let web = document.apps.pop().ok_or("web")?;
    let mut shop = App { id: "app:shop".parse()?, ..web.clone() };
    shop.options.aliases = vec![(&web.id).into()];
    document.apps.push(shop);
    document.apps.extend(cycle.then(|| {
        let mut web = web;
        web.options.aliases = vec![Segment::App(literal!(Name, "shop")).into()];
        web
    }));
    if !cycle {
        let owners = ["app:web/process:serve".parse()?, "app:shop/database:db".parse()?];
        checkout.update(|state| owners.iter().try_for_each(|address| replace(state, address))).await??;
    }
    let before = checkout.state().await?.records;
    let store = checkout.store.clone().renaming(&document);
    assert_matches!(store.read(&checkout.environment).await, Err(StateFailure::Conflict { .. }));
    assert_matches!(store.open(&checkout.environment, Scope::everything(), &holder()).await, Err(StateFailure::Conflict { .. }));
    assert_eq!(checkout.state().await?.records, before);
    Ok(())
}

#[rstest]
#[case::journal_only("app:web", "machine:web", None)]
#[case::machine_only("app:shop", "machine:web", None)]
#[case::before_journal_commit("app:web", "machine:web", Some(true))]
#[case::after_journal_commit("app:shop", "machine:edge", Some(false))]
#[tokio::test]
async fn a_workload_rename_survives_either_commit(#[case] recorded: &str, #[case] on: &str, #[case] created_root: Option<bool>) -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
    #[display("history/{workload}/{run}")]
    struct Finished {
        workload: Address,
        run: Uuid,
    }

    let mut document = guarded()?;
    let checkout = Checkout::of(document.clone())?;
    let app = document.apps.first_mut().ok_or("web")?;
    app.options.aliases = vec![(&app.id).into()];
    app.id = "app:shop".parse()?;
    let machine = document.environments.first_mut().and_then(|named| named.machines.first_mut()).ok_or("web")?;
    machine.options.aliases = vec![(&machine.id).into()];
    machine.id = "machine:edge".parse()?;
    let plan = document.renames(document.environments.first());
    document.environments = plan.apply(|renaming| Rewrite::<Definition>::rewritten(document.environments, renaming))?.0;
    let folder = EngineHome::User(&checkout.host.home).path(Location::Store);
    let root = object_store::path::Path::from(document.backend.as_ref()).join(checkout.environment.as_ref());
    let deployment = zirbana_state::Partition { store: Arc::new(zirbana_state::Files::new(folder)), root, .. };
    let journal = deployment.child(zirbana::daemon::HostDuty::Workloads.into_str());
    let (run, process) = (Uuid::new_v4(), Segment::Process(literal!(Name, "serve")));
    let key = |owner: Address| Finished { workload: owner.child(process.clone()), run };
    let entry = |finished: &Finished, assigned| {
        json!({ "Completed": WorkloadRun {
        id: run, workload: finished.workload.clone(), requested: Timestamp::UNIX_EPOCH, target: Some(assigned), due: None,
        status: Status::Unknown { reason: "app:web".to_owned(), output: Some("app:shop".to_owned()) },
    } })
    };
    let earlier = key(recorded.parse()?);
    let saved = journal.claim::<Finished, Value>(Scope::everything(), &holder()).await?;
    saved.set(earlier.clone(), Some(entry(&earlier, on.parse()?))).await?;
    saved.release().await?;
    let store = match created_root {
        None => checkout.store.clone().renaming(&document),
        Some(created) => {
            let pending = json!({ "workload_renames": { "renames": plan, "created": created }, "stopped": (!created).then_some(Timestamp::UNIX_EPOCH) });
            let held = deployment.claim::<Address, Value>(Scope::everything(), &holder()).await?;
            held.set(Segment::Release.into(), Some(pending)).await?;
            held.release().await?;
            checkout.store.clone()
        }
    };
    store.open(&checkout.environment, Scope::write(["app:blog"]), &holder()).await?.release().await?;
    let moved = key("app:shop".parse()?);
    let history = journal.read::<Finished, Value>(&Scope::everything()).await?;
    assert_eq!(history.iter().collect::<Vec<_>>(), [(&moved, &entry(&moved, "machine:edge".parse()?))]);
    let state = deployment.read::<Address, Value>(&Scope::everything()).await?;
    assert_eq!(state.get(&Segment::Release.into()), (created_root == Some(false)).then(|| json!({ "stopped": Timestamp::UNIX_EPOCH })).as_ref());
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_import_adds_to_what_earlier_ones_recorded_and_repeats_without_a_write(#[strategy = pasts()] past: Past) {
    runtime()?.block_on(async {
        let checkout = left(&past.backend, Snapshot::default()).await?;
        let (run, history) = (Run::new("telemetry", checkout.host.started), TelemetryStore::new(&checkout.host.home.join("history.sqlite")));
        let (mut recorded, mut known) = (Recorded::default(), BTreeSet::new());
        for step in &past.steps {
            recorded = recorded.after(&past.backend, step)?;
            checkout.update(|state| *state = recorded.state.clone()).await?;
            let import = async || import_releases(&run, &history, false, &checkout.document, &checkout.environment, &checkout.host).await;
            let (first, second) = (import().await?, import().await?);
            let written = second.releases.iter().flat_map(|release| &release.signals).filter(|signal| signal.sequence.is_some()).count();
            prop_assert_eq!((first.releases.len(), written), (second.releases.len(), 0), "a second import after {:?}", step);

            let query = Query::<BatchFilter> { since: Some(Timestamp::UNIX_EPOCH), limit: NonZero::new(10_000), ..Query::default() };
            let batches = history.read(&query, Timestamp::now()).await?.records.into_iter().map(|stored| stored.batch).collect::<Vec<_>>();
            let logs = batches.iter().flat_map(Batch::log_records).map(|(_, log)| (text(&log.attributes, "deployment.action.id").map(str::to_owned), log.event_name.clone(), log.time_unix_nano));
            let spans = batches.iter().flat_map(Batch::spans).map(|(_, span)| (text(&span.attributes, "deployment.action.id").map(str::to_owned), span.name.clone(), span.end_time_unix_nano));
            let held = iter::chain(logs, spans).collect::<Vec<_>>();
            let distinct = held.iter().cloned().collect::<BTreeSet<_>>();
            prop_assert_eq!(held.len(), distinct.len(), "each event once after {:?}", step);
            prop_assert!(distinct.is_superset(&known), "{:?} took away {:?}", step, &known - &distinct);
            let released = recorded.releases.iter().flat_map(|(_, apps)| apps.values()).map(|request| Some(request.to_string()));
            prop_assert!(released.collect::<BTreeSet<_>>().is_subset(&distinct.iter().map(|(request, ..)| request.clone()).collect()), "every app that was released after {:?}", step);
            known = distinct;
        }
        Ok::<_, TestCaseError>(())
    })?;
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_apply_forgets_the_releases_whose_images_are_gone_and_leaves_the_others_as_they_were(#[strategy = vec(any::<(bool, bool, bool)>(), 1..8)] steps: Vec<(bool, bool, bool)>) {
    runtime()?.block_on(async {
        let Document { apps, backend, environments, .. } = guarded().map_err(|error| TestCaseError::fail(error.to_string()))?;
        let emptied = environments.into_iter().map(|Environment { id, .. }| Environment { id, .. }).collect();
        let checkout = Checkout::of(Document { environments: emptied, ..Document::new(backend) })?;
        let unanswering = apps.into_iter().next().ok_or(Failure::Missing("a declared app"))?;
        let unheld = read::<Source>(br#"{ "files": { "folder": "public" } }"#)?;
        let mut gone = BTreeSet::new();
        for &(is_whole, is_first, is_gone) in &steps {
            let id = if is_first { unanswering.id.clone() } else { literal!(Name, "wiki").try_into()? };
            let app = App { id, source: if is_gone { unheld.clone() } else { unanswering.source.clone() }, ..unanswering.clone() };
            let holder = if is_whole { Segment::Release.into() } else { Address::from(&app.id) };
            checkout.update(|state| release(state, &app, "", holder)).await?.map_err(|error| TestCaseError::fail(error.to_string()))?;
            gone.extend(checkout.state().await?.record(&Address::from(&app.id).child(Segment::Release)).and_then(Record::basis).filter(|_| is_gone));
        }
        let before = checkout.state().await?;
        let run = Run::new("apply", checkout.host.started);
        let outcome = Box::pin(apply(&run, &checkout.document, (&checkout.environment, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(outcome.is_complete(), "{:?}", outcome);
        let after = checkout.state().await?;
        let [(left, returnable), (_, wanted)] = [after, before].map(|state| {
            let earlier = state.releases.history().filter(|committed| Some(&committed.release) != outcome.release.as_ref()).map(|committed| (committed.release.revision, committed.apps));
            earlier.partition::<Vec<_>, _>(|(_, returned)| returned.values().any(|request| gone.contains(request)))
        });
        prop_assert_eq!(returnable, wanted, "a rollback finds each release that still has its images");
        prop_assert!(left.is_empty() || steps.iter().any(|(is_whole, ..)| !is_whole), "whole releases without their images stay: {:?}", left);
        Ok::<_, TestCaseError>(())
    })?;
}

// --- [RETENTION]

#[test]
fn a_superseded_release_stays_while_a_copy_of_it_serves_and_retires_with_that_copy() -> Result<(), Box<dyn Error>> {
    runtime()?.block_on(async {
        let checkout = Checkout::of(guarded()?)?;
        let app = checkout.document.apps.first().ok_or("the document declares no app")?;
        let (address, superseded, identity) = (Address::from(&app.id).child(Segment::Release), Uuid::new_v4(), Fingerprint::of(&"second")?);
        let member = json!({
            "release": superseded, "settings": superseded, "fits": [superseded], "on": "machine:web", "since": Timestamp::UNIX_EPOCH, "copies": { "numbered": 1 },
            "drain": "30s", "id": "copy", "ports": {}, "service": { "state": "serving" },
        });
        let replicas = json!({ "desired": { "copies": 1, "since": Timestamp::UNIX_EPOCH, "cause": "declared" }, "places": { "machine:web": 1 }, "members": { "web": member } });
        checkout.update(|state| release(state, app, "first", Segment::Release.into())).await??;
        let interrupting = checkout.update(|state| {
            state.records.entry(address.clone()).or_default().intend(&address, Action::Update, contents(app, identity).into(), Some(stage().into()), Some(superseded))?;
            state.replicas.insert(Address::from(&app.id).child(Segment::Process(literal!(Name, "serve"))), serde_path_to_error::deserialize(replicas)?);
            Ok::<_, Box<dyn Error>>(())
        });
        interrupting.await??;
        checkout.update(|state| release(state, app, "third", Segment::Release.into())).await??;
        let state = checkout.state().await?;
        let retained = state.retained(&OpenJobs::Read(Vec::new()));
        let serving = retained.iter().filter(|release| release.consumers.contains(&Consumer::Serving));
        assert_eq!(serving.map(|release| Some((release.request.release?, release.contents()?.identity))).collect::<Vec<_>>(), [Some((superseded, identity))]);
        checkout.update(|state| state.replicas.clear()).await?;
        let state = checkout.state().await?;
        let retired = state.retired(&OpenJobs::Read(Vec::new())).into_iter().map(|(_, request)| request.release).collect::<Vec<_>>();
        assert_eq!(retired, [Some(superseded)], "the first release is what a rollback returns to, and the third runs");
        Ok(())
    })
}

#[test]
fn a_former_release_counts_for_jobs_until_its_copies_are_gone_and_none_is_left_or_one_is_replayed() -> Result<(), Box<dyn Error>> {
    runtime()?.block_on(async {
        let checkout = Checkout::of(guarded()?)?;
        let declared = checkout.document.apps.first().ok_or("the document declares no app")?;
        let app = App { resources: read(br#"{ "mail": { "queue": {} } }"#)?, ..declared.clone() };
        let serve = Address::from(&app.id).child(Segment::Process(literal!(Name, "serve")));
        for version in ["first", "second", "third"] {
            checkout.update(|state| release(state, &app, version, Segment::Release.into())).await??;
        }
        let state = checkout.state().await?;
        let [(_, former)] = *state.retired(&OpenJobs::Read(Vec::new())) else { return Err("the first release alone is what nobody returns to".into()) };
        let first = former.release.ok_or("the first release has no deployment")?;
        let member = json!({
            "release": first, "settings": first, "fits": [first], "on": "machine:web", "since": Timestamp::UNIX_EPOCH, "copies": { "numbered": 1 },
            "drain": "30s", "id": "copy", "ports": {}, "service": { "state": "stopped" },
        });
        let replicas = json!({ "desired": { "copies": 1, "since": Timestamp::UNIX_EPOCH, "cause": "declared" }, "places": { "machine:web": 1 }, "members": { "web": member } });
        let replicas = serde_path_to_error::deserialize(replicas)?;
        let replayed = json!({
            "queue": "mail", "group": null, "version": "1", "leased": 0, "suspended": 0, "waiting": 1, "next_visible": null,
            "origins": [{ "process": serve, "release": first }],
        });
        let replayed = OpenJobs::Read(vec![serde_path_to_error::deserialize(replayed)?]);
        let counted = async |jobs: &OpenJobs| {
            let settling = checkout.update(|state| {
                let without = state.without_jobs(jobs);
                state.settle_jobs(&without, |_| true);
            });
            settling.await?;
            let state = checkout.state().await?;
            let counted = state.retained(&OpenJobs::Unread).into_iter().filter(|release| release.consumers.contains(&Consumer::UnreadJobs)).filter_map(|release| release.request.release);
            Ok::<_, Box<dyn Error>>(counted.collect::<Vec<_>>())
        };
        checkout.update(|state| state.replicas.insert(serve.clone(), replicas)).await?;
        let copied = counted(&OpenJobs::Read(Vec::new())).await?;
        checkout.update(|state| state.replicas.clear()).await?;
        let unread = counted(&OpenJobs::Unread).await?;
        let settled = counted(&OpenJobs::Read(Vec::new())).await?;
        let kept = counted(&OpenJobs::Unread).await?;
        let returned = counted(&replayed).await?;
        assert_eq!([copied, unread, settled, kept, returned], [vec![first], vec![first], Vec::new(), Vec::new(), vec![first]], "the second release has no copy and no job from the start");
        Ok(())
    })
}

// --- [IMPORTS]

#[rstest]
#[case::that_never_ran(&served_image("web"), false, "machine:web")]
#[case::whose_former_version_runs(&served_image("web"), true, "machine:web")]
#[case::whose_next_version_goes_into_a_cluster(&served_image("web"), true, "cluster:edge")]
#[case::while_no_registry_answers(&format!("127.0.0.1:1/web@sha256:{}", "0".repeat(64)), true, "machine:web")]
fn a_repair_beside_an_app_that_waits_leaves_its_announcement_as_it_was(#[case] image: &str, #[case] runs: bool, #[case] on: &str) -> Result<(), Box<dyn Error>> {
    let target = on.parse::<ComputeTarget>()?;
    supplied(async || {
        let placed = |next: WaitingVersion| WaitingVersion { placed: next.placed.into_keys().map(|process| (process, BTreeMap::from([(target.clone(), 1)]))).collect(), ..next };
        let checkout = waiting(importing_from(image)?, runs, placed).await?;
        let before = checkout.state().await?.waiting;
        let announced = Some(published(&checkout.document, on)?);
        let (first, ended) = repaired(&checkout).await?;
        assert_eq!(first, announced, "{ended:?}");
        let (second, ended) = repaired(&checkout).await?;
        assert_eq!(second, announced, "after the next one: {ended:?}");
        assert_eq!(checkout.state().await?.waiting, before, "the release that waits");
        Ok(())
    })
}

#[rstest]
#[case::whose_start_was_not_tried(None, true)]
#[case::whose_start_was_refused(Some("it exited with 1"), false)]
fn a_repair_replaces_the_running_version_by_one_that_waits_for_nothing(#[case] reason: Option<&str>, #[case] replaces: bool) -> Result<(), Box<dyn Error>> {
    let refused = reason.map(|reason| Ok::<_, Box<dyn Error>>(RefusedStart { at: Timestamp::UNIX_EPOCH, reasons: BTreeMap::from([("app:shop/process:serve".parse()?, reason.to_owned())]) }));
    let refused = refused.transpose()?;
    supplied(async || {
        let checkout = waiting(importing()?, true, |next| WaitingVersion { imports: BTreeMap::new(), refused: refused.clone(), ..next }).await?;
        let (announced, ended) = repaired(&checkout).await?;
        assert_eq!(announced, replaces.then(|| published(&checkout.document, "machine:web")).transpose()?, "only the version that waits has an import to announce: {ended:?}");
        let kept = checkout.state().await?.waiting.into_values().map(|release| release.refused).collect::<Vec<_>>();
        assert_eq!(kept, [refused], "the release that waits");
        Ok(())
    })
}

#[rstest]
#[case::that_a_partial_apply_added(false, &[GRANTED])]
#[case::whose_former_version_runs(true, &[])]
fn what_stands_has_an_app_that_waits_in_its_running_version_or_the_one_that_waits(#[case] runs: bool, #[case] imports: &[&str]) -> Result<(), Box<dyn Error>> {
    runtime()?.block_on(async {
        let checkout = waiting(importing()?, runs, |next| next).await?;
        let Checkout { document, environment, .. } = &checkout;
        let environments = document.environments.iter().map(|named| Environment { overrides: Vec::new(), ..named.clone() }).collect();
        let whole = Document { apps: document.apps.iter().take(1).cloned().collect(), environments, ..document.clone() };
        let standing = rollback::standing(whole, environment, &checkout.state().await?)?;
        let named = standing.environment(environment).ok_or("the environment is gone")?;
        let granted =
            named.overrides.iter().flat_map(|stated| stated.resources.values()).filter_map(|binding| if let Binding::Granted(contract) = binding { Some(contract.to_string()) } else { None });
        let apps = named.apps.iter().flatten().map(ToString::to_string).collect::<BTreeSet<_>>();
        assert_eq!((apps, granted.collect::<Vec<_>>()), (["app:shop", "app:web"].map(str::to_owned).into(), imports.iter().map(ToString::to_string).collect()));
        Ok(())
    })
}

#[test]
fn what_runs_keeps_its_size_and_its_count_and_a_new_rule_only_says_where() -> Result<(), Box<dyn Error>> {
    let document = guarded()?;
    let app = document.apps.first().ok_or("the document declares no app")?;
    let serve = Address::from(&app.id).child(Segment::Process(literal!(Name, "serve")));
    let rule = |rest: Value| {
        let stated = json!({ "workload": serve }).as_object().cloned().into_iter().flatten().chain(rest.as_object().cloned().into_iter().flatten());
        serde_path_to_error::deserialize::<_, Place>(Value::Object(stated.collect()))
    };
    let declared = rule(json!({ "on": "machine:web", "replicas": 5, "memory": "1GiB" }))?;
    let mut state = Snapshot::default();
    release(&mut state, app, "first", Segment::Release.into())?;
    let released = state.records.values_mut().filter_map(|record| record.current.as_mut()).filter_map(|request| if let Work::Release(contents) = &mut request.work { Some(contents) } else { None });
    for contents in released {
        contents.place = vec![rule(json!({ "memory": "512MiB" }))?];
    }
    let replicas = json!({ "desired": { "copies": 2, "since": Timestamp::UNIX_EPOCH, "cause": "declared" }, "places": { "machine:web": 2 }, "members": {} });
    state.replicas.insert(serve.clone(), serde_path_to_error::deserialize(replicas)?);
    let [production] = document.environments.as_slice() else { return Err("the document declares other environments".into()) };
    let edited = Document { environments: vec![Environment { place: vec![declared], ..production.clone() }], ..document.clone() };
    let standing = rollback::standing(edited, production.id.name(), &state)?;
    let placed = standing.environment(production.id.name()).ok_or("the environment is gone")?.place.clone();
    assert_eq!(placed, [rule(json!({ "on": "machine:web", "replicas": 2, "memory": "512MiB" }))?], "the edited count and size wait for an apply");
    Ok(())
}

#[test]
fn a_release_that_waits_for_an_import_keeps_its_image() -> Result<(), Box<dyn Error>> {
    let (mut state, (owner, waiting)) = (Snapshot::default(), importing_release(&importing()?)?);
    state.waiting.insert(owner, waiting);
    let retained = state.retained(&OpenJobs::Unread);
    let images = retained.iter().filter(|release| release.consumers.contains(&Consumer::Import)).flat_map(|release| release.images().collect::<Vec<_>>());
    let images = images.map(|(on, digest)| (on.to_string(), digest.to_string())).collect::<Vec<_>>();
    assert_eq!(images, [("machine:web".to_owned(), format!("sha256:{}", "1".repeat(64)))]);
    Ok(())
}

// --- [REPETITION]

#[property_test]
fn an_operation_repeated_on_the_same_state_writes_no_record(#[strategy = pasts()] past: Past) {
    let recorded = past.recorded()?;
    let committed = recorded.committed();
    let mut state = recorded.state;
    let before = state.fingerprint()?;
    if let Some((identity, holders)) = committed {
        state.releases.begin(&identity, &holders)?;
        prop_assert_eq!(state.commit_release(&holders)?, identity);
    }
    for (address, record) in &mut state.records {
        match record.open().cloned() {
            Some(open) => prop_assert_eq!(record.intend(address, open.action, open.work, open.receipt, open.release)?, open.id, "{} continues its request", address),
            None => {
                record.complete(Outputs::default());
                record.reject("it was settled before".to_owned());
            }
        }
    }
    prop_assert_eq!(state.fingerprint()?, before);
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_apply_of_the_same_definition_writes_no_record(#[strategy = pasts()] past: Past, #[strategy = select(&EDITS[..])] edit: Edit, #[strategy = any::<Index>()] at: Index) {
    runtime()?.block_on(async {
        let mut state = past.recorded()?.state;
        edit.make(at, &mut state)?;
        let checkout = left(&past.backend, state).await?;
        let run = Run::new("apply", checkout.host.started);
        let first = Box::pin(apply(&run, &checkout.document, (&checkout.environment, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(first.is_complete(), "{:?}", first);
        let settled = checkout.state().await?.fingerprint()?;
        let second = Box::pin(apply(&run, &checkout.document, (&checkout.environment, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(second.is_complete(), "{:?}", second);
        prop_assert_eq!((checkout.state().await?.fingerprint()?, second.release), (settled, first.release), "a second apply after {:?}", edit);
        Ok::<_, TestCaseError>(())
    })?;
}

// --- [SAVED_PLANS]

#[tokio::test]
async fn a_removal_cannot_apply_and_save_the_same_review() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::of(Document::new(literal!(Name, "shop")))?;
    let path = checkout.host.root.join("removal.json");
    let review = Review { apply: true, out: Some(path.clone()) };
    let request = Destroy { environment: checkout.environment, workloads: true, delete: Vec::new(), review };
    let result = invoke(request, &Run::new("destroy", checkout.host.started), &checkout.host, Capture::default).await;
    assert_matches!(result, Err((error, None)) if matches!(error.as_ref(), DeploymentError::Destination { name, .. } if Path::new(name) == path));
    Ok(())
}

#[tokio::test]
async fn a_saved_plan_releases_a_new_maintenance_window_without_machine_changes() -> Result<(), Box<dyn Error>> {
    let production = Environment { id: "environment:production".parse()?, .. };
    let mut checkout = Checkout::of(Document { environments: vec![production], ..Document::new(literal!(Name, "shop")) })?;
    let (first, _) = planned(&checkout).await?;
    let previous = applied(&first, &checkout).await?.release.ok_or("missing first release")?;
    let window = Maintenance { opens: "0 2 * * SUN".parse()?, within: "1h".parse()? };
    checkout.document.environments.first_mut().ok_or("missing environment")?.maintenance = Some(window.clone());

    let (saved, _) = planned(&checkout).await?;
    let released = applied(&saved, &checkout).await?.release.ok_or("missing maintenance release")?;
    let state = checkout.state().await?;
    assert_ne!(released.revision, previous.revision);
    assert_eq!(state.releases.applied(), Some(&released));
    assert_eq!(state.declared.as_deref().and_then(|held| held.maintenance.as_ref()), Some(&window));

    let (unchanged, _) = planned(&checkout).await?;
    assert_eq!(applied(&unchanged, &checkout).await?.release.as_ref(), Some(&released));
    assert_eq!(checkout.state().await?.fingerprint()?, state.fingerprint()?);
    Ok(())
}

#[test]
fn a_saved_plan_orders_no_build_server_that_would_join_a_mesh_nobody_reviewed() -> Result<(), Box<dyn Error>> {
    const POOL: &str = "machine-pool:builder";
    let ordered = |fields: Value| {
        let droplet = json!({ "digitalocean.droplet": { "region": "nyc3", "size": "s-4vcpu-8gb", "launch": { "image": "debian-13-x64" } } });
        let server = json!({ "capacity": droplet, "connection": { "user": "deploy", "identity": { "sshAgent": {} } } });
        [server, fields].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<serde_json::Map<_, _>>()
    };
    let document = json!({
        "schema": Version::VERSION,
        "backend": "tools",
        "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } },
        "apps": [{ "id": "app:web", "source": { "files": { "folder": "public" } }, "processes": { "serve": {} } }],
        "environments": [{
            "id": "environment:production",
            "machines": [ordered(json!({ "id": "machine:web" }))],
            "machinePools": [ordered(json!({ "id": POOL, "max": 1 }))],
            "builds": { "builders": [{ "machine": POOL }] },
            "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }]
        }]
    });
    let checkout = Checkout::of(Project::from_json(document.to_string().as_bytes())?.into_document())?;
    let root = &checkout.host.root;
    fs_err::create_dir(root.join("public"))?;
    fs_err::write(root.join("public/index.html"), "page")?;
    assert!(Command::new("git").args(["init", "--quiet"]).arg(root).status()?.success(), "the checkout is a repository");
    supplied(async || {
        let (supplier, (saved, _)) = (Client::connect("token")?, planned(&checkout).await?);
        let servers = async || supplier.list::<Value>(["droplets"], []).await.map(|droplets| droplets.len());
        let before = servers().await?;
        let refused = applied(&saved, &checkout).await;
        let pool = POOL.parse::<Address>()?;
        assert_matches!(&refused, Err(DeploymentError::Resource { address, .. }) if **address == pool, "the plan names the server and not that it joins the mesh");
        assert_eq!(servers().await?, before, "nothing is ordered for a plan that is refused");
        Ok(())
    })
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_saved_plan_holds_until_a_record_changes_and_then_names_it(#[strategy = pasts()] past: Past, #[strategy = select(&EDITS[..])] edit: Edit, #[strategy = any::<Index>()] at: Index) {
    runtime()?.block_on(async {
        let checkout = left(&past.backend, past.recorded()?.state).await?;
        let (saved, _) = planned(&checkout).await?;
        let elsewhere = Host { engine: Engine::read(checkout.host.engine.path.with_file_name("lib.rs"))?, ..checkout.host.clone() };
        for (document, host) in [(&past.backend.document, &checkout.host), (&checkout.document, &elsewhere)] {
            let refused = Box::pin(saved.apply(&Run::new("apply", host.started), document, host)).await;
            assert_matches!(refused, Err(DeploymentError::Stale { .. }), "another definition or engine");
        }

        let before = checkout.state().await?;
        let changed = checkout.update(|state| edit.make(at, state)).await??;
        let edited = checkout.state().await?.fingerprint()?;
        let refused = applied(&saved, &checkout).await;
        prop_assert!(is_refused_at(&refused, &changed), "{:?} of {}: {:?}", edit, changed, refused);
        prop_assert_eq!(checkout.state().await?.fingerprint()?, edited, "a refusal after {:?} of {} writes nothing", edit, changed);

        checkout.update(|state| *state = before).await?;
        let accepted = applied(&saved, &checkout).await?;
        prop_assert!(accepted.failures.is_empty() && accepted.withheld().next().is_none(), "the reviewed records accept the plan: {:?}", accepted);
        Ok::<_, TestCaseError>(())
    })?;
}

#[property_test(config = ProptestConfig::with_cases(4))]
fn an_apply_waits_for_the_command_that_holds_its_environment(#[strategy = pasts()] past: Past) {
    runtime()?.block_on(async {
        let checkout = left(&past.backend, past.recorded()?.state).await?;
        let (saved, _) = planned(&checkout).await?;
        let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
        let leaving = async {
            sleep(Duration::from_millis(50)).await;
            claim.release().await
        };
        let (applying, left) = join(Box::pin(applied(&saved, &checkout)), leaving).await;
        left?;
        let Outcome { failures, .. } = applying?;
        prop_assert!(failures.is_empty(), "{:?}", failures);
        Ok::<_, TestCaseError>(())
    })?;
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_saved_plan_finishes_its_own_run_repeats_without_a_write_and_names_a_later_change(
    #[strategy = pasts()] past: Past,
    #[strategy = any::<Index>()] stop: Index,
    #[strategy = select(&ADDITIONS[..])] edit: Edit,
) {
    runtime()?.block_on(async {
        let checkout = left(&past.backend, past.recorded()?.state).await?;
        let (saved, changes) = planned(&checkout).await?;
        let begun = changes.iter().take(stop.index(changes.len() + 1)).map(|change| change.address.clone()).collect::<BTreeSet<_>>();
        let (part, _) = changes.select(|change| begun.contains(&change.address));
        let written = serde_json::to_value(&saved)?;
        let identity = DeploymentIdentity {
            revision: Revision::deserialize(written.get("revision").ok_or(Failure::Missing("saved plan revision"))?)?,
            fingerprint: Fingerprint::of(&begun)?,
            source: None,
            restores: None,
            reviewed: Some(ReviewedRelease { fingerprint: Fingerprint::of(&saved)?, scope: Scope::deserialize(written.pointer("/basis/scope").ok_or(Failure::Missing("scope of the saved plan"))?)? }),
            ..
        };
        checkout.update(|state| state.releases.begin(&identity, &BTreeSet::from([Segment::Release.into()]))).await??;
        let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
        claim.begin(identity.revision.id, identity.reviewed.as_ref().map(|review| review.fingerprint));
        let partial = part
            .execute(&execution::Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), release: Some(identity.revision.id), .. }, async |_| {
                Ok::<_, DeploymentError>(Outputs::default())
            })
            .await;
        claim.release().await?;
        prop_assert!(partial.unfinished.is_empty(), "unfinished: {:?}", partial.unfinished);

        let finished = applied(&saved, &checkout).await?;
        prop_assert!(finished.failures.is_empty() && finished.withheld().next().is_none(), "after {:?}: {:?}", begun, finished);
        let settled = checkout.state().await?.fingerprint()?;
        let repeated = applied(&saved, &checkout).await?;
        prop_assert!(repeated.failures.is_empty() && repeated.withheld().next().is_none(), "replayed: {:?}", repeated);
        prop_assert_eq!((checkout.state().await?.fingerprint()?, finished.release, repeated.release), (settled, Some(identity.clone()), Some(identity)), "a completed plan repeats");

        let changed = checkout.update(|state| edit.make(stop, state)).await??;
        let refused = applied(&saved, &checkout).await;
        prop_assert!(is_refused_at(&refused, &changed), "{:?} of {} after the release: {:?}", edit, changed, refused);
        Ok::<_, TestCaseError>(())
    })?;
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_saved_removal_holds_through_the_release_of_an_app_beside_it(#[strategy = pasts()] past: Past, #[strategy = any::<Index>()] app: Index) {
    let zone = "zone:example.com".parse::<Address>()?;
    let external = Work::Zone(Deserialize::deserialize(json!({ "externalZone": { "id": zone } }))?);
    let mut settled = past.recorded()?.after(&past.backend, &WHOLE)?;
    replace_with(&mut settled.state, &zone, external.clone())?;
    let chosen = vec![app.get(&past.backend.document.apps).id.name().clone()];
    runtime()?.block_on(async {
        let checkout = left(&past.backend, settled.state.clone()).await?;
        let Checkout { document, environment, host, .. } = &checkout;
        let run = Run::new("destroy", host.started);
        let saved = Box::pin(retirement::plan(&run, document, environment, host, Selection::Obsolete { data: BTreeSet::new() })).await?;
        prop_assert_eq!(saved.actions.iter().map(|(target, _)| target).collect::<Vec<_>>(), [&report::Target::Resource(zone.clone())]);

        checkout.update(|state| replace_with(state, &zone, external.clone())).await??;
        let refused = Box::pin(saved.apply(&run, document, host)).await;
        assert_matches!(refused, Err(failure) if matches!(failure.find(), Some(RemovalError::Stale { difference: Difference::Recorded(address), .. }) if **address == zone));

        let beside = settled.after(&past.backend, &Step::Apply { chosen: chosen.clone(), changed: chosen.clone(), unfinished: Vec::new() })?;
        checkout.update(|state| *state = beside.state).await?;
        let removed = Box::pin(saved.apply(&run, document, host)).await?;
        prop_assert!(!removed.is_partial(), "beside a release of {:?}: {}", chosen, removed);
        let left = checkout.state().await?.fingerprint()?;
        let repeated = Box::pin(saved.apply(&run, document, host)).await?;
        prop_assert!(!repeated.is_partial(), "a finished removal repeats: {}", repeated);
        prop_assert_eq!(checkout.state().await?.fingerprint()?, left, "a finished removal repeats without a write");
        Ok::<_, TestCaseError>(())
    })?;
}

// --- [ROLLBACKS]

#[test]
fn a_rollback_cannot_attribute_an_app_to_a_different_release() -> Result<(), Box<dyn Error>> {
    runtime()?.block_on(async {
        let checkout = Checkout::of(guarded()?)?;
        let Checkout { document, environment, host, .. } = &checkout;
        let app = document.apps.first().ok_or("the document declares no app")?;
        for version in ["first", "second"] {
            checkout.update(|state| release(state, app, version, Segment::Release.into())).await??;
        }
        let state = checkout.state().await?;
        let history = state.releases.history().collect::<Vec<_>>();
        let [second, first] = history.as_array().ok_or("the state records two releases")?;
        let restore = async |release: Revision| {
            let plan = rollback::Rollback::deserialize(json!({
                "backend": document.backend, "environment": environment, "basis": state.fingerprint()?, "moves": {},
                "release": release, "selected": [&app.id],
                "apps": { (app.id.to_string()): { "from": second.apps.get(&app.id), "to": first.apps.get(&app.id) } }
            }))?;
            Box::pin(plan.restore(&Run::new("rollback", host.started), document, host)).await
        };
        let missing = Revision::new(first.release.revision.at);
        let planned = Box::pin(rollback::plan(&Run::new("rollback", host.started), document, environment, host, Some(missing.id))).await.map(drop);
        for refused in [planned, restore(missing).await.map(drop)] {
            assert_matches!(refused, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(rollback::RestoreError::Unknown(id)) if *id == missing.id));
        }
        let changed = restore(second.release.revision).await;
        assert_matches!(changed, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(rollback::RestoreError::Changed(named)) if named == environment));
        assert_eq!(checkout.state().await?.fingerprint()?, state.fingerprint()?);
        Ok(())
    })
}

#[rstest]
#[case::of_the_state_it_was_planned_on(false)]
#[case::of_a_state_with_another_release_since(true)]
fn a_rollback_opens_ssh_to_its_operators_while_the_state_it_was_planned_on_holds(#[case] is_changed: bool) -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let (checkout, supplier) = (Checkout::of(guarded()?)?, Client::connect("token")?);
        let Checkout { document, environment, host, .. } = &checkout;
        let run = Run::new("rollback", host.started);
        let opened = async || {
            let firewalls = supplier.list::<Value>(["firewalls"], []).await?;
            Ok::<_, Box<dyn Error>>(firewalls.iter().filter_map(|firewall| firewall.get("inbound_rules")?.as_array()).flatten().count())
        };
        Box::pin(apply(&run, document, (environment, &Apps::new()), host)).await?;
        let before = opened().await?;
        let app = document.apps.first().ok_or("the document declares no app")?;
        for contents in ["first", "second"] {
            checkout.update(|state| release(state, app, contents, Segment::Release.into())).await??;
        }
        let firewall = supplier.list::<Value>(["firewalls"], []).await?.pop().ok_or("the network has no firewall")?;
        let id = firewall.get("id").and_then(Value::as_str).ok_or("the firewall has no ID")?;
        supplier.submit(Method::PUT, ["firewalls", id], Some(&json!({ "inbound_rules": [] }))).await?;

        let planned = Box::pin(rollback::plan(&run, document, environment, host, None)).await?;
        let beside = Address::from(Segment::App(literal!(Name, "wiki"))).child(Segment::Release);
        checkout.update(|state| is_changed.then(|| replace(state, &beside)).transpose()).await??;
        let restored = Box::pin(planned.restore(&run, document, host)).await;
        let is_attempted = restored.as_ref().is_err_and(|failure| failure.find::<PartialPlan>().is_some());
        assert!(before > 0, "`apply` opens SSH to the operators");
        assert_eq!((opened().await?, is_attempted), (if is_changed { 0 } else { before }, !is_changed), "the server answers no login in either case: {restored:?}");
        Ok(())
    })
}

#[test]
fn a_rollback_goes_on_with_the_one_of_an_app_after_a_later_apply_of_another_was_cut_off() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let checkout = Checkout::of(guarded()?)?;
        let Checkout { document, environment, host, .. } = &checkout;
        let app = document.apps.first().ok_or("the document declares no app")?;
        for contents in ["first", "second"] {
            checkout.update(|state| release(state, app, contents, Segment::Release.into())).await??;
        }
        let history = checkout.state().await?.releases.history().collect::<Vec<_>>();
        let [second, first] = history.as_array().ok_or("the state records two releases")?;
        for (holder, restores) in [("app:web", Some(first.release.revision.id)), ("app:wiki", None)] {
            let identity = DeploymentIdentity { revision: Revision::new(Timestamp::now()), restores, ..second.release.clone() };
            let covered = BTreeSet::from([holder.parse::<Address>()?]);
            checkout.update(|state| state.releases.begin(&identity, &covered)).await??;
        }
        let planned = Box::pin(rollback::plan(&Run::new("rollback", host.started), document, environment, host, None)).await?;
        let [from, to] = [second, first].map(|held| held.apps.get(&app.id).copied());
        assert_eq!(planned.apps(), &BTreeMap::from([(app.id.clone(), rollback::Restored { from, to })]));
        Ok(())
    })
}
