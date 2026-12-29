use core::{assert_matches, error::Error, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use axum::http::Method;
use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{Index, select};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::project::{Document, Project, Rename, Version};
use zirbana::reference::{Address, Segment};
use zirbana::{app::App, app::source::Source, decoding::read, environment::Environment, literal, machine::upkeep::Maintenance};
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts_tests::{Shelf, connected};
use zirbana_deployment::definition::target::{Apps, Target};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::observation::import_releases;
use zirbana_deployment::plan::{Executable, inspect};
use zirbana_deployment::releases::{Outcome, apply, rollback};
use zirbana_deployment::requests::databases::Reindex;
use zirbana_deployment::requests::invoke;
use zirbana_deployment::requests::releases::{Destroy, Review};
use zirbana_deployment::requests::workloads::{Status, WorkloadRun};
use zirbana_deployment::retirement::{self, Difference, RemovalError, Selection, report};
use zirbana_deployment::state::record::{MountPoint, Replica, Retained};
use zirbana_deployment::state::{DeploymentIdentity, ReviewedRelease, Snapshot};
use zirbana_deployment::{DeploymentError, FailureClass};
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

use crate::Failure;
use crate::environments::{Checkout, Past, Recorded, Step, holder, pasts, running, runtime};

// --- [VALUES] --------------------------------------------------------------------------

const WHOLE: Step = Step::Apply { chosen: Vec::new(), changed: Vec::new(), unfinished: Vec::new() };

const EDITS: [Edit; 7] = [Edit::Added, Edit::Enrolled, Edit::Forgotten, Edit::Interrupted, Edit::Protected, Edit::Replaced, Edit::Stored];

const ADDITIONS: [Edit; 4] = [Edit::Added, Edit::Enrolled, Edit::Interrupted, Edit::Stored];

// --- [TYPES] ---------------------------------------------------------------------------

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
            Self::Enrolled => state.hosts.extend([(machine, "ssh-ed25519".to_owned())]),
            Self::Stored => {
                let replica = Replica { owner: address.clone(), machine: Some(machine), number: None };
                state.volumes.0.insert(MountPoint { replica, path: "/data".to_owned() }, Retained { volume: instance.to_string(), created: None, .. });
            }
            Self::Interrupted => {
                let record = state.records.entry(address.clone()).or_default();
                record.reject("superseded by the fixture".to_owned());
                record.intend(&address, Action::Update, json!({ "app": "wiki" }), running(), None)?;
            }
            Self::Forgotten => state.records.retain(|held, _| *held != address),
            Self::Protected => state.records.entry(address.clone()).or_default().protect(true),
        }
        Ok(address)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn replace(state: &mut Snapshot, address: &Address) -> Result<(), ChangeError<Address>> {
    let record = state.records.entry(address.clone()).or_default();
    record.reject("superseded by the fixture".to_owned());
    record.intend(address, Action::Update, Value::Null, Value::Null, None)?;
    record.complete(Outputs::default());
    Ok(())
}

fn guarded() -> Result<Document, Box<dyn Error>> {
    let source = json!({ "image": { "reference": format!("127.0.0.1:1/web@sha256:{}", "0".repeat(64)) } });
    let web = json!({ "id": "machine:web", "existing": "7", "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } }, "connection": { "identity": { "sshAgent": {} } } });
    let subnet = json!({ "cidr": "10.20.1.0/24", "machines": ["machine:web"] });
    let network = json!({ "id": "network:shop", "blocks": ["10.20.0.0/16"], "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "operators": ["198.51.100.0/24"], "subnets": [subnet] });
    let document = json!({
        "schema": Version::VERSION,
        "backend": "tools",
        "apps": [{ "id": "app:web", "source": source, "processes": { "serve": {} } }],
        "environments": [{ "id": "environment:production", "machines": [web], "networks": [network] }],
    });
    Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
}

fn contents(app: &App, identity: Fingerprint) -> Value { json!({ "app": app, "place": [], "overrides": [], "routes": [], "schemas": [], "identity": identity }) }

fn release(state: &mut Snapshot, app: &App, version: &str, holder: Address) -> Result<(), Box<dyn Error>> {
    let (fingerprint, covered, revision) = (Fingerprint::of(&version)?, BTreeSet::from([holder]), Revision::new(Timestamp::now()));
    let address = Address::from(&app.id).child(Segment::Release);
    let record = state.records.entry(address.clone()).or_default();
    record.reject("superseded by the fixture".to_owned());
    record.intend(&address, Action::Update, contents(app, fingerprint), Value::Null, Some(revision.id))?;
    record.complete(Outputs::default().with("release", &running())?);
    state.begin_release(&DeploymentIdentity { revision, fingerprint, source: None, restores: None, .. }, &covered)?;
    Ok(state.commit_release(&covered).map(drop)?)
}

async fn left(backend: &Backend, state: Snapshot) -> Result<Checkout, Failure> {
    let emptied = Environment { id: backend.environment.id.clone(), .. };
    let checkout = Checkout::of(Document { environments: vec![emptied], ..Document::new(backend.document.backend.clone()) })?;
    checkout.update(|held| *held = state).await?;
    Ok(checkout)
}

async fn planned(Checkout { document, environment, host, .. }: &Checkout) -> Result<(Box<Executable>, Graph<Address, Value>), Failure> {
    let mut plan = Box::pin(inspect(&Run::new("plan", host.started), document, &Target::Named(environment.clone()), &Apps::new(), host, true)).await?;
    let saved = plan.executable.take().ok_or(Failure::Missing("a complete plan"))?;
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
        let history = recorded.state.history().map(|committed| (committed.release, committed.apps)).collect::<Vec<_>>();
        let want = recorded.releases.iter().rev().cloned().collect::<Vec<_>>();
        prop_assert_eq!((history, recorded.state.applied()), (want, recorded.releases.last().map(|(identity, _)| identity)), "after {:?}", step);
    }
    for (identity, _) in &recorded.releases {
        let revision = Revision { at: identity.revision.at.checked_add(SignedDuration::from_nanos(1))?, ..identity.revision };
        for reused in [DeploymentIdentity { fingerprint: Fingerprint::of(&"another definition")?, ..identity.clone() }, DeploymentIdentity { revision, ..identity.clone() }] {
            let refused = recorded.state.begin_release(&reused, &BTreeSet::from([Segment::Release.into()]));
            assert_matches!(refused, Err(StateFailure::Conflict { .. }), "{} already names {identity:?}, cannot reuse it for {reused:?}", identity.revision.id);
        }
    }
}

#[property_test]
fn a_repair_of_one_app_takes_the_place_of_its_release(#[strategy = pasts()] past: Past, #[strategy = any::<Index>()] app: Index) {
    let mut state = past.recorded()?.after(&past.backend, &WHOLE)?.state;
    let released = |held: &Snapshot| held.history().map(|committed| committed.release).collect::<Vec<_>>();
    let (before, repaired) = (released(&state), Address::from(&app.get(&past.backend.document.apps).id));
    let covered = BTreeSet::from([repaired.clone()]);
    state.begin_release(before.first().ok_or(Failure::Missing("a committed release"))?, &covered)?;
    replace(&mut state, &repaired.child(Segment::Release))?;
    state.commit_release(&covered)?;
    prop_assert_eq!(released(&state), before, "after a repair of {}", repaired);
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_rename_moves_records_open_requests_and_history_once(#[strategy = pasts()] past: Past) {
    let mut state = Past { backend: past.backend.clone(), steps: iter::once(WHOLE).chain(past.steps.iter().cloned()).collect() }.recorded()?.state;
    let records = core::mem::take(&mut state.records);
    let [definition, recorded] = [serde_json::to_string(&past.backend.document)?, serde_json::to_string(&state)?].map(|text| text.replace("app:api", "app:store"));
    let mut renamed = Document::decode(definition.as_bytes())?;
    let (former, current) = ("app:api".parse::<Address>()?, "app:store".parse::<Address>()?);
    let mut moved = read::<Snapshot>(recorded.as_bytes())?;
    moved.records = records.iter().map(|(address, record)| (address.moved(&former, &current).unwrap_or_else(|| address.clone()), record.clone())).collect();
    state.records = records;
    let mut app = past.backend.document.apps.first().ok_or(Failure::Missing("api"))?.clone();
    let (name, process) = app.processes.iter_mut().next().ok_or(Failure::Missing("a process"))?;
    let dependency = Segment::Process(name.clone());
    process.entry = Some(nonempty_collections::nev![former.to_string()]);
    let identity = Fingerprint::of(&app)?;
    let address = former.child(Segment::Release);
    let pending = state.records.entry(address.clone()).or_default();
    pending.reject("superseded by the fixture".to_owned());
    pending.intend(&address, Action::Update, contents(&app, identity), running(), None)?;
    let request = pending.latest.as_mut().ok_or(Failure::Missing("open release"))?;
    request.dependencies = BTreeSet::from([former.child(dependency.clone())]);
    request.inputs = Outputs::default().with("data", &BTreeMap::from([(&former, &former), (&current, &current)]))?;
    let store = renamed.apps.first_mut().ok_or(Failure::Missing("store"))?;
    app.id = store.id.clone();
    store.options.aliases = vec![former];
    let expected = Request { work: contents(&app, identity), dependencies: BTreeSet::from([current.child(dependency)]), ..request.clone() };
    moved.records.entry(current.child(Segment::Release)).or_default().latest = Some(expected);
    runtime()?.block_on(async {
        let checkout = Checkout::of(past.backend.document.clone())?;
        checkout.update(|held| *held = state).await?;
        let (renaming, at) = (checkout.store.clone().renaming(&renamed), &checkout.environment);
        let planned = renaming.read(at).await?;
        prop_assert_eq!(&planned.records, &moved.records, "the pending release keeps its command and input data");
        prop_assert_eq!(planned.history().collect::<Vec<_>>(), moved.history().collect::<Vec<_>>(), "the same requests run under the new name");
        prop_assert_eq!((&planned.declared, planned.pending()), (&moved.declared, moved.pending()));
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
#[case::journal_only("app:web", "web", None)]
#[case::machine_only("app:shop", "web", None)]
#[case::before_journal_commit("app:web", "web", Some(true))]
#[case::after_journal_commit("app:shop", "edge", Some(false))]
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
    document.environments = document.environments.renamed(&plan);
    let folder = EngineHome::User(&checkout.host.home).path(Location::Store);
    let root = object_store::path::Path::from(document.backend.as_ref()).join(checkout.environment.as_ref());
    let deployment = zirbana_state::Environment { store: Arc::new(zirbana_state::Files::new(folder)), root, .. };
    let journal = deployment.partition(zirbana::daemon::WORKLOADS);
    let (run, process) = (Uuid::new_v4(), Segment::Process(literal!(Name, "serve")));
    let key = |owner: Address| Finished { workload: owner.child(process.clone()), run };
    let entry = |finished: &Finished, assigned| {
        json!({ "Completed": WorkloadRun {
        id: run, workload: finished.workload.clone(), requested: Timestamp::UNIX_EPOCH, machine: Some(assigned), due: None,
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
            let pending = json!({ "workload_renames": { "renames": plan, "created": created }, "stopped": !created });
            let held = deployment.claim::<Address, Value>(Scope::everything(), &holder()).await?;
            held.set(Segment::Release.into(), Some(pending)).await?;
            held.release().await?;
            checkout.store.clone()
        }
    };
    store.open(&checkout.environment, Scope::write(["app:blog"]), &holder()).await?.release().await?;
    let moved = key("app:shop".parse()?);
    let history = journal.read::<Finished, Value>(&Scope::everything()).await?;
    assert_eq!(history.iter().collect::<Vec<_>>(), [(&moved, &entry(&moved, literal!(Name, "edge")))]);
    let state = deployment.read::<Address, Value>(&Scope::everything()).await?;
    assert_eq!(state.get(&Segment::Release.into()), (created_root == Some(false)).then(|| json!({ "stopped": true })).as_ref());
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
        let (run, target) = (Run::new("apply", checkout.host.started), Target::Named(checkout.environment.clone()));
        let outcome = Box::pin(apply(&run, &checkout.document, (&target, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(outcome.failures.is_empty() && outcome.withheld.is_empty(), "{:?}", outcome);
        let after = checkout.state().await?;
        let [(left, returnable), (_, wanted)] = [after, before].map(|state| {
            let earlier = state.history().filter(|committed| Some(&committed.release) != outcome.release.as_ref()).map(|committed| (committed.release.revision, committed.apps));
            earlier.partition::<Vec<_>, _>(|(_, returned)| returned.values().any(|request| gone.contains(request)))
        });
        prop_assert_eq!(returnable, wanted, "a rollback finds each release that still has its images");
        prop_assert!(left.is_empty() || steps.iter().any(|(is_whole, ..)| !is_whole), "whole releases without their images stay: {:?}", left);
        Ok::<_, TestCaseError>(())
    })?;
}

// --- [REPETITION]

#[property_test]
fn an_operation_repeated_on_the_same_state_writes_no_record(#[strategy = pasts()] past: Past) {
    let recorded = past.recorded()?;
    let committed = recorded.committed();
    let mut state = recorded.state;
    let before = state.fingerprint()?;
    if let Some((identity, holders)) = committed {
        state.begin_release(&identity, &holders)?;
        prop_assert_eq!(state.commit_release(&holders)?, identity);
    }
    for (address, record) in &mut state.records {
        match record.open().cloned() {
            Some(open) => prop_assert_eq!(record.intend(address, open.action, open.work, open.receipt.unwrap_or_default(), open.release)?, open.id, "{} continues its request", address),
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
        let (run, target) = (Run::new("apply", checkout.host.started), Target::Named(checkout.environment.clone()));
        let first = Box::pin(apply(&run, &checkout.document, (&target, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(first.failures.is_empty() && first.withheld.is_empty(), "{:?}", first);
        let settled = checkout.state().await?.fingerprint()?;
        let second = Box::pin(apply(&run, &checkout.document, (&target, &Apps::new()), &checkout.host)).await?.outcome;
        prop_assert!(second.failures.is_empty() && second.withheld.is_empty(), "{:?}", second);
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
    let result = invoke(request, &Run::new("destroy", checkout.host.started), &checkout.host).await;
    assert_matches!(result, Err((error, None)) if matches!(error.as_ref(), DeploymentError::Destination { name, .. } if Path::new(name) == path));
    Ok(())
}

#[tokio::test]
async fn no_index_is_rebuilt_beside_an_unfinished_rotation() -> Result<(), Box<dyn Error>> {
    let production = Environment { id: "environment:production".parse()?, .. };
    let mut checkout = Checkout::of(Document { environments: vec![production], ..Document::new(literal!(Name, "shop")) })?;
    checkout.host.definition = zirbana_deployment::definition::Source::Document(serde_json::to_vec(&checkout.document)?.into());
    let rotation = json!({ "id": Uuid::from_u128(1), "phase": "issuing", "requested": [], "addresses": [], "apps": [], "services": [], "machines": {}, "unsupported": {} });
    let rotating = read::<Snapshot>(json!({ "rotation": rotation }).to_string().as_bytes())?;
    checkout.update(|state| *state = rotating).await?;
    let request = Reindex { environment: Target::Named(checkout.environment.clone()), database: None };
    let result = invoke(request, &Run::new("postgres reindex", checkout.host.started), &checkout.host).await;
    assert_matches!(result, Err((error, None)) if error.class() == FailureClass::Refused);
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
    assert_eq!(state.applied(), Some(&released));
    assert_eq!(state.declared.as_deref().and_then(|held| held.maintenance.as_ref()), Some(&window));

    let (unchanged, _) = planned(&checkout).await?;
    assert_eq!(applied(&unchanged, &checkout).await?.release.as_ref(), Some(&released));
    assert_eq!(checkout.state().await?.fingerprint()?, state.fingerprint()?);
    Ok(())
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
        let Outcome { failures, withheld, .. } = applied(&saved, &checkout).await?;
        prop_assert!(failures.is_empty(), "{:?}", failures);
        prop_assert_eq!(withheld, BTreeMap::new(), "the reviewed records accept the plan");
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
        let identity = DeploymentIdentity {
            revision: Revision::deserialize(serde_json::to_value(&saved)?.get("revision").ok_or(Failure::Missing("saved plan revision"))?)?,
            fingerprint: Fingerprint::of(&begun)?,
            source: None,
            restores: None,
            reviewed: Some(ReviewedRelease { fingerprint: Fingerprint::of(&saved)?, scope: Scope::everything() }),
            ..
        };
        checkout.update(|state| state.begin_release(&identity, &BTreeSet::from([Segment::Release.into()]))).await??;
        let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
        let partial = part
            .execute(&execution::Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), release: Some(identity.revision.id), .. }, async |_, _| {
                Ok::<_, DeploymentError>(Outputs::default())
            })
            .await;
        claim.release().await?;
        prop_assert!(partial.failed.is_empty() && partial.withheld.is_empty(), "failed: {:?}, withheld: {:?}", partial.failed, partial.withheld);

        let finished = applied(&saved, &checkout).await?;
        prop_assert!(finished.failures.is_empty() && finished.withheld.is_empty(), "after {:?}: {:?}", begun, finished);
        let settled = checkout.state().await?.fingerprint()?;
        let repeated = applied(&saved, &checkout).await?;
        prop_assert!(repeated.failures.is_empty() && repeated.withheld.is_empty(), "replayed: {:?}", repeated);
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
    let mut settled = past.recorded()?.after(&past.backend, &WHOLE)?;
    replace(&mut settled.state, &zone)?;
    let chosen = vec![app.get(&past.backend.document.apps).id.name().clone()];
    runtime()?.block_on(async {
        let checkout = left(&past.backend, settled.state.clone()).await?;
        let Checkout { document, environment, host, .. } = &checkout;
        let run = Run::new("destroy", host.started);
        let saved = Box::pin(retirement::plan(&run, document, environment, host, Selection::Obsolete { data: BTreeSet::new() })).await?;
        prop_assert_eq!(saved.actions.iter().map(|(target, _)| target).collect::<Vec<_>>(), [&report::Target::Resource(zone.clone())]);

        checkout.update(|state| replace(state, &zone)).await??;
        let refused = Box::pin(saved.apply(&run, document, host)).await;
        assert_matches!(refused, Err(DeploymentError::Retirement(failure)) if matches!(&*failure, RemovalError::Stale { difference: Difference::Recorded(address), .. } if **address == zone));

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
        let history = state.history().collect::<Vec<_>>();
        let [second, first] = history.as_array().ok_or("the state records two releases")?;
        let name = app.id.name();
        let restore = async |release: Revision| {
            let plan = rollback::Rollback::deserialize(json!({
                "backend": document.backend, "environment": environment, "basis": state.fingerprint()?, "moves": {},
                "release": release, "selected": [&app.id],
                "apps": { (name.as_ref()): { "from": second.apps.get(name), "to": first.apps.get(name) } }
            }))?;
            Box::pin(plan.restore(&Run::new("rollback", host.started), document, host)).await
        };
        let missing = Revision::new(first.release.revision.at);
        assert_matches!(restore(missing).await, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(rollback::RestoreError::Unknown(id)) if *id == missing.id));
        assert_matches!(restore(second.release.revision).await, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(rollback::RestoreError::Changed(named)) if named == environment));
        assert_eq!(checkout.state().await?.fingerprint()?, state.fingerprint()?);
        Ok(())
    })
}

#[rstest]
#[case::of_the_state_it_was_planned_on(false)]
#[case::of_a_state_with_another_release_since(true)]
fn a_rollback_opens_ssh_to_its_operators_while_the_state_it_was_planned_on_holds(#[case] is_changed: bool) -> Result<(), Box<dyn Error>> {
    let shelf = Shelf::digitalocean(|objects| objects.stock("droplets", "droplets/7", &json!({ "id": 7 })));
    let returning = async || {
        let (checkout, supplier) = (Checkout::of(guarded()?)?, Client::connect("token")?);
        let Checkout { document, environment, host, .. } = &checkout;
        let (run, target) = (Run::new("rollback", host.started), Target::Named(environment.clone()));
        let opened = async || {
            let firewalls = supplier.list::<Value>(["firewalls"], []).await?;
            Ok::<_, Box<dyn Error>>(firewalls.iter().filter_map(|firewall| firewall.get("inbound_rules")?.as_array()).flatten().count())
        };
        Box::pin(apply(&run, document, (&target, &Apps::new()), host)).await?;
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
        let is_attempted = matches!(restored, Err(DeploymentError::PartialPlan(_)));
        assert!(before > 0, "`apply` opens SSH to the operators");
        assert_eq!((opened().await?, is_attempted), (if is_changed { 0 } else { before }, !is_changed), "the server answers no login in either case: {restored:?}");
        Ok::<_, Box<dyn Error>>(())
    };
    connected(shelf, |_, runtime| temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(returning())))
}

#[test]
fn a_rollback_goes_on_with_the_one_of_an_app_after_a_later_apply_of_another_was_cut_off() -> Result<(), Box<dyn Error>> {
    let shelf = Shelf::digitalocean(|objects| objects.stock("droplets", "droplets/7", &json!({ "id": 7 })));
    let returning = async || {
        let checkout = Checkout::of(guarded()?)?;
        let Checkout { document, environment, host, .. } = &checkout;
        let app = document.apps.first().ok_or("the document declares no app")?;
        for contents in ["first", "second"] {
            checkout.update(|state| release(state, app, contents, Segment::Release.into())).await??;
        }
        let history = checkout.state().await?.history().collect::<Vec<_>>();
        let [second, first] = history.as_array().ok_or("the state records two releases")?;
        for (holder, restores) in [("app:web", Some(first.release.revision.id)), ("app:wiki", None)] {
            let identity = DeploymentIdentity { revision: Revision::new(Timestamp::now()), restores, ..second.release.clone() };
            let covered = BTreeSet::from([holder.parse::<Address>()?]);
            checkout.update(|state| state.begin_release(&identity, &covered)).await??;
        }
        let planned = Box::pin(rollback::plan(&Run::new("rollback", host.started), document, environment, host, None)).await?;
        let [from, to] = [second, first].map(|held| held.apps.get(app.id.name()).copied());
        assert_eq!(planned.apps(), &BTreeMap::from([(app.id.name().clone(), rollback::Restored { from, to })]));
        Ok::<_, Box<dyn Error>>(())
    };
    connected(shelf, |_, runtime| temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(returning())))
}
