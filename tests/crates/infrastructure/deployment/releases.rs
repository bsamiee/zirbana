use core::{assert_matches, error::Error, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::Arc;

use futures::future::join;
use jiff::{SignedDuration, Timestamp};
use proptest::array::uniform2;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{Index, select, subsequence};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::daemon::HostDuty;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::overrides;
use zirbana::project::Document;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ComputeTarget, RecordedAddress, Segment};
use zirbana::{decoding::read, literal, resource};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_compute::machines::Machine;
use zirbana_declarations::digitalocean::{self, Launch};
use zirbana_declarations::{Binding, Builder, Builds, Maintenance, Process, wireguard};
use zirbana_declarations::{app, backend, environment, files, image, machine, machine_pool, override_, place, postgres, subnet, vpc};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::plan::report::PartialPlan;
use zirbana_deployment::plan::{Executable, Proposal, Review};
use zirbana_deployment::releases::redeployment::{Redeployment, RedeploymentError, VersionChange};
use zirbana_deployment::requests::workloads::{Status, WorkloadRun};
use zirbana_deployment::retirement::{Difference, RemovalError, Selection};
use zirbana_deployment::state::release::{Contents, RefusedStart, Replica, Running, WaitingVersion};
use zirbana_deployment::state::replicas::Service;
use zirbana_deployment::state::retention::{Consumer, OpenJobs, Retained};
use zirbana_deployment::state::volumes::{AnonymousVolume, MountPoint};
use zirbana_deployment::state::work::Infrastructure;
use zirbana_deployment::state::work::workloads::{Artifacts, Attempt};
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity, ReviewedRelease, Snapshot};
use zirbana_deployment::{DeploymentError, Operator, releases};
use zirbana_faults::{Fault, SweepError, sweep};
use zirbana_jobs::WorkerOrigin;
use zirbana_jobs::postgres::OpenWork;
use zirbana_placement_tests::{Backend, backends};
use zirbana_project_tests::document;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Partition, Scope, StateFailure};
use zirbana_state_tests::Memory;
use zirbana_telemetry::storage::{BatchFilter, Query};
use zirbana_telemetry::{Batch, TelemetryStore, signals::text};

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, contents, holder, member, placed, runtime, served_image, settled, stage, unserved};
use crate::{closed, server, supplied, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

const GRANTED: &str = "studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[derive(Debug, Clone)]
enum Step {
    Apply { chosen: Vec<Name> = Vec::new(), changed: Vec<Name> = Vec::new(), unfinished: Vec<Name> = Vec::new() },
    Repair(Option<Name>),
    Return(Index),
}

#[derive(Debug, Clone)]
struct Past {
    backend: Backend,
    steps: Vec<Step>,
}

#[derive(Debug, Clone)]
struct Release {
    identity: DeploymentIdentity,
    covered: Vec<Name>,
    moved: Vec<Name>,
}

#[derive(Debug, Clone, Default)]
struct Recorded {
    state: Snapshot,
    releases: Vec<(DeploymentIdentity, BTreeMap<Name, Uuid>)>,
    running: BTreeMap<Name, Uuid>,
    last: Option<Release>,
}

fn pasts() -> impl Strategy<Value = Past> {
    backends().prop_flat_map(|backend| {
        let apps = backend.document.apps.iter().map(|app| app.id.name().clone()).collect::<Vec<_>>();
        let some = subsequence(apps.clone(), 0..=apps.len());
        let apply = (uniform2(some.clone()), prop_oneof![Just(Vec::new()), some]).prop_map(|([chosen, changed], unfinished)| Step::Apply { chosen, changed, unfinished }).boxed();
        let step = prop_oneof![3 => apply.clone(), 1 => Just(Step::Repair(None)), 1 => any::<Index>().prop_map(Step::Return)];
        let [interrupted, replaced] = [apps.first(), apps.last()].map(|app| app.cloned().into_iter().collect::<Vec<_>>());
        let replacement =
            vec![Step::Apply { unfinished: interrupted, .. }, Step::Apply { chosen: replaced.clone(), changed: replaced.clone(), unfinished: replaced.clone() }, Step::Apply { chosen: replaced, .. }];
        let steps = prop_oneof![7 => (apply, vec(step, 0..5)).prop_map(|(first, later)| iter::once(first).chain(later).collect()), 1 => Just(replacement)];
        (Just(backend), steps).prop_map(|(backend, steps)| Past { backend, steps })
    })
}

impl Past {
    fn recorded(&self) -> Result<Recorded, StateFailure> { self.steps.iter().try_fold(Recorded::default(), |held, step| held.after(&self.backend, step)) }
}

impl Recorded {
    fn after(self, backend: &Backend, step: &Step) -> Result<Self, StateFailure> {
        let identity = || {
            let number = self.last.as_ref().map_or(0, |last| last.identity.revision.id.as_u128());
            let revision = Revision { at: Timestamp::now(), id: Uuid::from_u128(number + 1) };
            Ok::<_, StateFailure>(DeploymentIdentity { revision, fingerprint: Fingerprint::of(&revision)?, source: None, restores: None, .. })
        };
        match step {
            Step::Apply { chosen, changed, unfinished } => {
                let covered = backend.document.apps.iter().map(|app| app.id.name()).filter(|app| chosen.is_empty() || chosen.contains(app));
                let moved = covered.filter(|app| changed.contains(app) || !self.running.contains_key(*app)).cloned().collect();
                let release = Release { identity: identity()?, covered: chosen.clone(), moved };
                self.released(backend, release, unfinished)
            }
            Step::Repair(app) => match self.last.clone() {
                Some(last) => {
                    let repaired = app.as_ref().map(|app| Release { covered: vec![app.clone()], moved: vec![app.clone()], ..last.clone() });
                    self.released(backend, repaired.unwrap_or(last), &[])
                }
                None => Ok(self),
            },
            Step::Return(_) if self.releases.is_empty() => Ok(self),
            Step::Return(index) => {
                let (_, target) = index.get(&self.releases);
                let removed = self.running.keys().filter(|app| !target.contains_key(*app)).cloned().collect::<Vec<_>>();
                let moved = target.iter().filter(|(app, request)| self.running.get(*app) != Some(*request)).map(|(app, _)| app.clone()).collect::<Vec<_>>();
                let release = Release { identity: identity()?, covered: if removed.is_empty() { moved.clone() } else { Vec::new() }, moved };
                let Self { mut state, releases, mut running, last } = self;
                state.records.retain(|address, _| !matches!(address.segments(), [Segment::App(app), ..] if removed.contains(app)));
                running.retain(|app, _| !removed.contains(app));
                Self { state, releases, running, last }.released(backend, release, &[])
            }
        }
    }

    fn released(mut self, backend: &Backend, release: Release, unfinished: &[Name]) -> Result<Self, StateFailure> {
        let Release { identity, covered, moved } = &release;
        let holders = match covered.as_slice() {
            [] => whole(),
            chosen => chosen.iter().map(|app| Segment::App(app.clone()).into()).collect(),
        };
        self.state.declared = covered.is_empty().then(|| Box::new(backend.environment.clone())).or_else(|| self.state.declared.take());
        self.state.releases.begin(identity, &holders)?;
        for app in backend.document.apps.iter().filter(|app| moved.contains(app.id.name())) {
            let (name, owner, is_finished) = (app.id.name(), Address::from(&app.id), !unfinished.contains(app.id.name()));
            let within =
                |request: Request<Infrastructure>, receipt| Request { release: Some(identity.revision.id), receipt: Some(receipt), outcome: request.outcome.filter(|_| is_finished), ..request };
            let stored = app.resources.iter().filter(|(_, held)| !matches!(held, resource::Request::Process(_))).map(|(key, held)| held.address(&app.id, key));
            for address in stored.chain([owner.child(Segment::Process(literal!(Name, "web")))]) {
                self.state.place(&address, within(settled(Artifacts::Checkout(Some(identity.revision.id.to_string()))), Attempt::Due(owner.clone()).into()));
            }
            if is_finished {
                let request = within(settled(contents(app, identity.fingerprint)), stage().into());
                self.running.insert(name.clone(), request.id);
                self.state.place(&owner.child(Segment::Release), request);
            }
        }
        if moved.iter().all(|app| !unfinished.contains(app)) {
            self.state.commit_release(&holders)?;
            let earlier = self.releases.last().filter(|_| !covered.is_empty()).map_or_default(|(_, apps)| apps.clone());
            let running = self.running.iter().filter(|(app, _)| covered.is_empty() || covered.contains(app));
            let named = earlier.into_iter().chain(running.map(|(app, request)| (app.clone(), *request))).collect::<BTreeMap<_, _>>();
            self.releases.retain(|(held, _)| held != identity);
            self.releases.push((identity.clone(), named));
        }
        Ok(Self { last: Some(release), ..self })
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy)]
struct Edit {
    what: &'static str,
    new: Option<&'static str>,
    change: fn(&Address, &mut Snapshot),
}

const EDITS: [Edit; 7] = [
    Edit { what: "a record was forgotten", new: None, change: |address, state| drop(state.records.remove(address)) },
    Edit { what: "a record was protected", new: None, change: |address, state| state.records.entry(address.clone()).or_default().protect(true) },
    Edit { what: "a record was replaced", new: None, change: |address, state| state.place(address, Request::completed((), ())) },
    Edit { what: "an app was released", new: Some("app:wiki/release"), change: |address, state| state.place(address, Request::completed((), ())) },
    Edit { what: "a release was cut off", new: Some("app:wiki/release"), change: |address, state| state.place(address, Request { receipt: Some(stage().into()), ..Request::new(Action::Update, ()) }) },
    Edit { what: "a machine was enrolled", new: Some("machine:box"), change: |_, state| drop(state.hosts.insert(literal!(Id<Machine>, "box"), HOST_KEY.to_owned())) },
    Edit {
        what: "a server stored data",
        new: Some("instance:primary"),
        change: |owner, state| {
            let replica = Replica { owner: owner.clone(), target: Some(literal!(Id<Machine>, "box").into()), number: None };
            state.volumes.anonymous.insert(MountPoint { replica, path: "/data".to_owned() }, AnonymousVolume { volume: "primary".to_owned(), created: None });
        },
    },
];

fn additions() -> impl Strategy<Value = Edit> { select(EDITS.into_iter().filter(|edit| edit.new.is_some()).collect::<Vec<_>>()) }

impl Edit {
    fn make(self, at: Index, state: &mut Snapshot) -> Outcome<Address> {
        let address = self.new.map_or_else(|| Ok(at.get(&state.records.keys().cloned().collect::<Vec<_>>()).clone()), str::parse)?;
        (self.change)(&address, state);
        Ok(address)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn checked(law: impl Future<Output = Outcome>) -> Result<(), TestCaseError> { runtime()?.block_on(law).map_err(|error| TestCaseError::fail(error.to_string())) }

// --- [DEFINITIONS]

fn served(work: impl AsyncFnOnce(&Shelf) -> Outcome) -> Outcome {
    let shelf = Arc::new(Shelf::digitalocean(|objects| {
        let size = json!({ "slug": "s-4vcpu-8gb", "available": true, "regions": ["nyc3"], "vcpus": 4, "memory": 8192, "disk": 160, "price_hourly": 0.071_43, "price_monthly": 48.0 });
        objects.stock("droplets", "droplets/7", &json!({ "id": 7 }));
        objects.stock("sizes", "sizes/s-4vcpu-8gb", &size);
    }));
    supplied(Arc::clone(&shelf), async || work(&shelf).await)
}

fn serve() -> Segment { Segment::Process(literal!(Name, "serve")) }

fn whole() -> BTreeSet<Address> { BTreeSet::from([Segment::Release.into()]) }

fn site(name: &str, reference: String) -> zirbana_declarations::App { app(name, image(reference)).processes("serve", Process::new()) }

fn silent_server() -> zirbana_declarations::Machine { server("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3")).existing("7") }

fn guarded() -> Outcome<(Document, App)> {
    let web = silent_server();
    let shop = vpc("shop", "10.20.0.0/16").provider(digitalocean::vpc("nyc3")).operators("198.51.100.0/24").subnets(subnet("10.20.1.0/24").machines(&web));
    let document = document(&backend("tools").apps(site("web", unserved("web"))).environments(environment("production").machines(web).networks(shop)))?;
    let app = document.apps.first().cloned().ok_or("the document declares no app")?;
    Ok((document, app))
}

fn importing(reference: String) -> Outcome<Document> {
    let shop = site("shop", reference.clone()).resources("orders", postgres());
    let production = environment("production").machines(silent_server()).overrides(override_(&shop).resources("orders", Binding::granted(GRANTED)));
    Ok(document(&backend("tools").apps([site("web", reference), shop]).environments(production))?)
}

// --- [RELEASES]

fn version(app: &App, name: &str) -> Outcome<Contents> { Ok(contents(app, Fingerprint::of(&name)?)) }

fn release(state: &mut Snapshot, version: Contents, covered: &BTreeSet<Address>) -> Outcome {
    let (address, identity) =
        (Address::from(&version.app.id).child(Segment::Release), DeploymentIdentity { revision: Revision::new(Timestamp::now()), fingerprint: version.identity, source: None, restores: None, .. });
    state.place(&address, Request { release: Some(identity.revision.id), ..Request::completed(version, Running::default()) });
    state.releases.begin(&identity, covered)?;
    Ok(state.commit_release(covered).map(drop)?)
}

async fn waiting(document: Document, runs: bool, change: fn(WaitingVersion) -> Outcome<WaitingVersion>) -> Outcome<Checkout> {
    let [web, shop] = document.apps.as_array().cloned().ok_or("the document declares two apps")?;
    let overrides = document.environments.first().map_or_default(|named| named.overrides.clone());
    let (owner, on) = (Address::from(&shop.id), "machine:web".parse::<ComputeTarget>()?);
    let running = Running { images: BTreeMap::from([(on.clone(), format!("sha256:{}", "1".repeat(64)).parse()?)]), .. };
    let next = WaitingVersion {
        request: Request::completed(Contents { overrides, ..version(&shop, "waiting")? }, running),
        placed: BTreeMap::from([(owner.child(serve()), BTreeMap::from([(on, 1)]))]),
        imports: BTreeMap::from([(GRANTED.parse()?, BTreeSet::new())]),
        refused: None,
    };
    let former = App { resources: BTreeMap::new(), ..shop };
    Checkout::holding(document, |state| {
        release(state, version(&web, "first")?, &whole())?;
        runs.then(|| release(state, version(&former, "first")?, &whole())).transpose()?;
        state.waiting.insert(owner, change(next)?);
        Ok(())
    })
    .await
}

fn announced(on: &str) -> Outcome<Value> {
    let RecordedAddress { producer, revision, .. } = GRANTED.parse()?;
    Ok(json!([[["app:shop", { "producer": producer, "revision": revision }], [on], "awaited"]]))
}

fn is_refused_at(applied: &Result<releases::Outcome, DeploymentError>, changed: &Address) -> bool {
    matches!(applied, Err(DeploymentError::Stale { reason, .. }) if reason.split_whitespace().any(|word| word == changed.to_string()))
}

impl Checkout {
    async fn left(backend: &Backend, state: Snapshot) -> Outcome<Self> {
        let emptied = Environment { id: backend.environment.id.clone(), .. };
        let checkout = Self::of(Document { environments: vec![emptied], ..Document::new(backend.document.backend.clone()) })?;
        checkout.update(|held| *held = state).await?;
        Ok(checkout)
    }

    async fn repair(&self) -> Outcome<(Value, Result<(), DeploymentError>)> {
        let release = self.state().await?.releases.applied().ok_or("the state holds no release")?.revision.id;
        let repaired = self.operate("repair", async |operator| operator.repair(release).await).await;
        let published = self.published().await?;
        let uses = published.iter().filter_map(|published| published.pointer("/uses")?.as_array()).flatten();
        Ok((uses.map(|used| json!([used.pointer("/0"), used.pointer("/1/on"), used.pointer("/1/holding")])).collect(), repaired))
    }

    async fn saved(&self) -> Result<(Box<Executable>, Graph<Infrastructure>), DeploymentError> {
        let planning = async |operator: &Operator<'_>| {
            let Proposal { plan, executable, .. } = operator.plan(&operator.intended().await?, Review::default().saving()).await?;
            Ok((plan, executable))
        };
        let (mut plan, executable) = self.operate("plan", planning).await?;
        match (executable, plan.graph.take()) {
            (Some(saved), Some(changes)) => Ok((saved, changes.0)),
            _ => Err(PartialPlan(Box::new(plan)).into()),
        }
    }

    async fn execute(&self, saved: &Executable) -> Result<releases::Outcome, DeploymentError> { Ok(self.operate("apply", async |operator| saved.apply(operator).await).await?.outcome) }

    async fn rollback(&self, to: Option<Uuid>) -> Result<Redeployment, DeploymentError> { self.operate("rollback", async |operator| operator.rollback(to).await).await }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORY]

#[property_test]
fn a_committed_release_names_the_request_each_app_runs_also_after_a_repair_of_one(#[strategy = pasts()] past: Past, repaired: Index) {
    let repaired = repaired.get(&past.backend.document.apps).id.name().clone();
    let mut recorded = Recorded::default();
    for step in past.steps.iter().chain(&[Step::Apply { .. }, Step::Repair(Some(repaired))]) {
        recorded = recorded.after(&past.backend, step)?;
        let history = recorded.state.releases.history().map(|committed| (committed.release, committed.apps.into_iter().map(|(app, request)| (app.into(), request)).collect::<BTreeMap<Name, _>>()));
        let want = recorded.releases.iter().rev().cloned().collect::<Vec<_>>();
        prop_assert_eq!((history.collect::<Vec<_>>(), recorded.state.releases.applied()), (want, recorded.releases.last().map(|(identity, _)| identity)), "after {:?}", step);
    }
    for (identity, _) in &recorded.releases {
        let revision = Revision { at: identity.revision.at.checked_add(SignedDuration::from_nanos(1))?, ..identity.revision };
        for reused in [DeploymentIdentity { fingerprint: Fingerprint::of(&"another definition")?, ..identity.clone() }, DeploymentIdentity { revision, ..identity.clone() }] {
            let refused = recorded.state.releases.begin(&reused, &whole());
            assert_matches!(refused, Err(StateFailure::Conflict { .. }), "{} already names {identity:?}, cannot reuse it for {reused:?}", identity.revision.id);
        }
    }
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_rename_moves_records_open_requests_and_history_once(#[strategy = pasts()] past: Past) {
    checked(async {
        let mut state = iter::once(&Step::Apply { .. }).chain(&past.steps).try_fold(Recorded::default(), |held, step| held.after(&past.backend, step))?.state;
        let [definition, recorded] = [serde_json::to_string(&past.backend.document)?, serde_json::to_string(&state)?].map(|text| text.replace("app:api", "app:store"));
        let (mut renamed, mut moved) = (Document::decode(definition.as_bytes())?, read::<Snapshot>(recorded.as_bytes())?);
        let (former, current) = ("app:api".parse::<Address>()?, "app:store".parse::<Address>()?);
        let store = renamed.apps.first_mut().ok_or("the definition holds no `store`")?;
        store.options.aliases = vec![former.clone().into()];

        let mut app = past.backend.document.apps.first().ok_or("the definition holds no `api`")?.clone();
        let (name, process) = app.processes.iter_mut().next().ok_or("`api` has no process")?;
        let dependency = Segment::Process(name.clone());
        process.entry = Some(nonempty_collections::nev![former.to_string()]);
        let identity = Fingerprint::of(&app)?;
        let object = ObjectReference::new::<Machine>(Identity { id: former.to_string(), immutable: former.to_string() }, None);
        let pending = |app: &App, owner: &Address, request: Request<Infrastructure>| Request {
            work: contents(app, identity).into(),
            dependencies: BTreeSet::from([owner.child(dependency.clone())]),
            inputs: BTreeMap::from([(owner.child(dependency.clone()), object.clone())]),
            receipt: Some(stage().into()),
            ..request
        };
        let request = Request::new(Action::Update, ());
        state.place(&former.child(Segment::Release), pending(&app, &former, request.clone()));
        moved.place(&current.child(Segment::Release), pending(&App { id: store.id.clone(), ..app.clone() }, &current, request));

        let checkout = Checkout::of(past.backend.document.clone())?;
        checkout.update(|held| *held = state).await?;
        let (renaming, at) = (checkout.store.clone().renaming(&renamed), &checkout.environment);
        let planned = renaming.read(at).await?;
        assert_eq!(planned.records, moved.records, "the pending release keeps its command and input data");
        assert_eq!(planned.releases.history().collect::<Vec<_>>(), moved.releases.history().collect::<Vec<_>>(), "the same requests run under the new name");
        assert_eq!((&planned.declared, planned.releases.pending()), (&moved.declared, moved.releases.pending()));
        let renamed_basis = planned.fingerprint()?;
        let blog = renaming.open(at, Scope::write(["app:blog"]), &holder()).await?;
        assert_eq!(checkout.state().await?.fingerprint()?, renamed_basis, "as the first run wrote it");
        let beside = renaming.open(at, Scope::write(["app:store"]), &holder()).await?;
        beside.release().await.and(blog.release().await)?;
        assert_eq!(checkout.state().await?.fingerprint()?, renamed_basis, "after two more runs");
        Ok(())
    })?;
}

#[tokio::test]
async fn an_app_never_takes_the_name_of_one_that_is_still_recorded() -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").apps(site("shop", unserved("shop")).aliases("app:web")).environments(environment("production")))?;
    checkout.place("app:web/process:serve", Request::completed((), ())).await?;
    checkout.place("app:shop/database:db", Request::completed((), ())).await?;
    let before = checkout.state().await?.fingerprint()?;
    let opened = checkout.store.clone().renaming(&checkout.document).open(&checkout.environment, Scope::everything(), &holder()).await;
    assert_matches!(opened, Err(StateFailure::Conflict { .. }), "one app would have the data of both");
    assert_eq!(checkout.state().await?.fingerprint()?, before);
    Ok(())
}

#[rstest]
#[case::of_an_app_beside_a_release(["app:web/process:serve", "app:shop/process:serve"], &["first"])]
#[case::of_a_container_before_any_release(["container:search"; 2], &[])]
#[tokio::test(start_paused = true)]
async fn a_rename_cut_at_any_call_ends_with_the_run_and_the_release_under_the_new_names(
    #[case] workloads: [&str; 2],
    #[case] versions: &[&str],
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<Box<dyn Error>>> {
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
    #[display("history/{workload}/{run}")]
    struct Finished {
        workload: Address,
        run: Uuid,
    }

    let entry = |workload: &str, on: &str| {
        let finished = Finished { workload: workload.parse()?, run: Uuid::from_u128(1) };
        let status = Status::Unknown { reason: "app:web".to_owned(), output: Some("app:shop".to_owned()) };
        let ended = WorkloadRun { id: finished.run, workload: finished.workload.clone(), requested: Timestamp::UNIX_EPOCH, target: Some(on.parse()?), due: None, status };
        Ok::<_, InvalidValue>((finished, json!({ "Completed": ended })))
    };
    let [former, current] = workloads;
    sweep(fault, 1, async |point| {
        let (memory, production, (_, web)) = (Memory::default(), literal!(Name, "production"), guarded()?);
        let renamed = document(&backend("tools").apps(site("shop", unserved("shop")).aliases("app:web")).environments(environment("production").machines(closed("edge").aliases("machine:web"))))?;
        let journal = Partition { store: Arc::new(memory.clone()), root: ["tools", "production", HostDuty::Workloads.into_str()].into_iter().collect(), .. };
        let (earlier, ended) = entry(former, "machine:web")?;
        let recording = journal.claim::<Finished, Value>(Scope::everything(), &holder()).await?;
        recording.set(earlier, Some(ended)).await?;
        recording.release().await?;
        let releasing = ClaimStore::new(memory.clone(), &renamed.backend, None).open(&production, Scope::everything(), &holder()).await?;
        releasing.update(|state| Ok::<_, StateFailure>(versions.iter().try_for_each(|name| release(state, version(&web, name)?, &whole())))).await??;
        releasing.release().await?;

        let renaming = async |store: Memory| {
            let claim = ClaimStore::new(store, &renamed.backend, None).renaming(&renamed).open(&production, Scope::write(["app:blog"]), &holder()).await?;
            claim.release().await
        };
        drop(point.run(renaming(memory.behind(point))).await);
        sleep(journal.lease * 2).await;
        renaming(memory.clone()).await?;

        let (runs, moved) = (journal.read::<Finished, Value>(&Scope::everything()).await?, entry(current, "machine:edge")?);
        assert_eq!(runs.iter().collect::<Vec<_>>(), [(&moved.0, &moved.1)], "{point}");
        let state = ClaimStore::new(memory, &renamed.backend, None).inspect(&production).await?.snapshot;
        let released = state.map(|state| state.releases.history().flat_map(|committed| committed.apps.into_keys()).map(|app| app.to_string()).collect::<Vec<_>>());
        assert_eq!(released, versions.first().map(|_| vec!["app:shop".to_owned()]), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_import_adds_to_what_earlier_ones_recorded_and_repeats_without_a_write(#[strategy = pasts()] past: Past) {
    checked(async {
        let checkout = Checkout::left(&past.backend, Snapshot::default()).await?;
        let history = TelemetryStore::new(&checkout.host.home.join("history.sqlite"));
        let (mut recorded, mut known) = (Recorded::default(), BTreeSet::new());
        for step in &past.steps {
            recorded = recorded.after(&past.backend, step)?;
            checkout.update(|state| *state = recorded.state.clone()).await?;
            let import = async || checkout.operate("telemetry", async |operator| operator.import_releases(&history, false).await).await;
            let ((first, _), (second, _)) = (import().await?, import().await?);
            let written = second.releases.iter().flat_map(|release| &release.signals).filter(|signal| signal.sequence.is_some()).count();
            assert_eq!((first.releases.len(), written), (second.releases.len(), 0), "a second import after {step:?}");

            let query = Query::<BatchFilter> { since: Some(Timestamp::UNIX_EPOCH), limit: NonZero::new(10_000), ..Query::default() };
            let batches = history.read(&query, Timestamp::now()).await?.records.into_iter().map(|stored| stored.batch).collect::<Vec<_>>();
            let logs = batches.iter().flat_map(Batch::log_records).map(|(_, log)| (text(&log.attributes, "deployment.action.id").map(str::to_owned), log.event_name.clone(), log.time_unix_nano));
            let spans = batches.iter().flat_map(Batch::spans).map(|(_, span)| (text(&span.attributes, "deployment.action.id").map(str::to_owned), span.name.clone(), span.end_time_unix_nano));
            let held = iter::chain(logs, spans).collect::<Vec<_>>();
            let distinct = held.iter().cloned().collect::<BTreeSet<_>>();
            assert_eq!(held.len(), distinct.len(), "each event once after {step:?}");
            assert_eq!(&known - &distinct, BTreeSet::new(), "what {step:?} took away");
            let released = recorded.releases.iter().flat_map(|(_, apps)| apps.values()).map(|request| Some(request.to_string())).collect::<BTreeSet<_>>();
            let named = distinct.iter().map(|(request, ..)| request.clone()).collect::<BTreeSet<_>>();
            assert_eq!(&released - &named, BTreeSet::new(), "the apps that were released after {step:?} and are not known");
            known = distinct;
        }
        Ok(())
    })?;
}

// --- [RETENTION]

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_apply_forgets_the_releases_whose_images_are_gone_and_leaves_the_others_as_they_were(#[strategy = vec(any::<(bool, bool, bool)>(), 1..8)] steps: Vec<(bool, bool, bool)>) {
    checked(async {
        let (web, public) = (guarded()?.1, document(&backend("tools").apps(app("wiki", files("public"))))?.apps.pop().ok_or("no app is declared")?);
        let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
        let mut gone = BTreeSet::new();
        for &(is_whole, is_first, is_gone) in &steps {
            let (named, built) = (if is_first { &web } else { &public }, if is_gone { &public } else { &web });
            let app = App { id: named.id.clone(), source: built.source.clone(), ..web.clone() };
            let covered = if is_whole { whole() } else { BTreeSet::from([Address::from(&app.id)]) };
            checkout.update(|state| release(state, version(&app, "")?, &covered)).await??;
            gone.extend(checkout.state().await?.record(&Address::from(&app.id).child(Segment::Release)).and_then(Record::basis).filter(|_| is_gone));
        }
        let before = checkout.state().await?;
        let outcome = checkout.apply().await?.outcome;
        assert!(outcome.is_complete(), "{outcome:?}");
        let after = checkout.state().await?;
        let [(left, returnable), (_, wanted)] = [after, before].map(|state| {
            let earlier = state.releases.history().filter(|committed| Some(&committed.release) != outcome.release.as_ref()).map(|committed| (committed.release.revision, committed.apps));
            earlier.partition::<Vec<_>, _>(|(_, returned)| returned.values().any(|request| gone.contains(request)))
        });
        assert_eq!(returnable, wanted, "a rollback finds each release that still has its images");
        assert!(left.is_empty() || steps.iter().any(|(is_whole, ..)| !is_whole), "whole releases without their images stay: {left:?}");
        Ok(())
    })?;
}

#[tokio::test]
async fn a_superseded_release_stays_while_a_copy_of_it_serves_and_retires_with_that_copy() -> Outcome {
    let ((document, app), superseded) = (guarded()?, Uuid::new_v4());
    let (owner, second, serving) = (Address::from(&app.id), version(&app, "second")?, placed("machine:web", 1, Some(member(superseded, "machine:web", Service::Serving)?))?);
    let identity = second.identity;
    let checkout = Checkout::holding(document, |state| release(state, version(&app, "first")?, &whole())).await?;
    let interrupting = checkout.update(|state| {
        state.place(&owner.child(Segment::Release), Request { release: Some(superseded), receipt: Some(stage().into()), ..Request::new(Action::Update, second) });
        state.replicas.insert(owner.child(serve()), serving);
    });
    interrupting.await?;
    checkout.update(|state| release(state, version(&app, "third")?, &whole())).await??;
    let (state, none) = (checkout.state().await?, OpenJobs::Read(Vec::new()));
    let retained = state.retained(&none);
    let serving = retained.iter().filter(|release| release.consumers.contains(&Consumer::Serving));
    assert_eq!(serving.map(|release| Some((release.request.release?, release.contents()?.identity))).collect::<Vec<_>>(), [Some((superseded, identity))]);
    checkout.update(|state| state.replicas.clear()).await?;
    let retired = checkout.state().await?.retired(&none).into_iter().map(|(_, request)| request.release).collect::<Vec<_>>();
    assert_eq!(retired, [Some(superseded)], "the first release is what a rollback returns to, and the third runs");
    Ok(())
}

#[tokio::test]
async fn a_former_release_counts_for_jobs_until_its_copies_are_gone_and_none_is_left_or_one_is_replayed() -> Outcome {
    let mail = App { resources: read(br#"{ "mail": { "queue": {} } }"#)?, ..guarded()?.1 };
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    for name in ["first", "second", "third"] {
        checkout.update(|state| release(state, version(&mail, name)?, &whole())).await??;
    }
    let (serve, none) = (Address::from(&mail.id).child(serve()), OpenJobs::Read(Vec::new()));
    let first = match checkout.state().await?.retired(&none).as_slice() {
        [(_, former)] => former.release.ok_or("the first release has no deployment")?,
        others => return Err(format!("the first release alone is what nobody returns to, not {others:?}").into()),
    };
    let origins = vec![WorkerOrigin { process: serve.to_string(), release: first.to_string() }];
    let replayed = OpenJobs::Read(vec![OpenWork { queue: "mail".to_owned(), group: None, version: Some("1".to_owned()), leased: 0, suspended: 0, waiting: 1, next_visible: None, origins }]);
    let counted = async |jobs: &OpenJobs| {
        let settling = checkout.update(|state| {
            let without = state.without_jobs(jobs);
            state.settle_jobs(&without, |_| true);
        });
        settling.await?;
        let state = checkout.state().await?;
        let counted = state.retained(&OpenJobs::Unread).into_iter().filter(|release| release.consumers.contains(&Consumer::UnreadJobs)).filter_map(|release| release.request.release);
        Ok::<_, StateFailure>(counted.collect::<Vec<_>>())
    };
    let stopped = placed("machine:web", 1, Some(member(first, "machine:web", Service::Stopped)?))?;
    checkout.update(|state| state.replicas.insert(serve, stopped)).await?;
    let copied = counted(&none).await?;
    checkout.update(|state| state.replicas.clear()).await?;
    let (unread, settled) = (counted(&OpenJobs::Unread).await?, counted(&none).await?);
    let (kept, returned) = (counted(&OpenJobs::Unread).await?, counted(&replayed).await?);
    assert_eq!([copied, unread, settled, kept, returned], [vec![first], vec![first], Vec::new(), Vec::new(), vec![first]], "the second release has no copy and no job from the start");
    Ok(())
}

// --- [IMPORTS]

#[rstest]
#[case::whose_app_never_ran(served_image("web"), false, |next: WaitingVersion| Ok(next), Some("machine:web"))]
#[case::beside_its_former_version(served_image("web"), true, |next: WaitingVersion| Ok(next), Some("machine:web"))]
#[case::whose_place_is_a_cluster(served_image("web"), true, |next: WaitingVersion| {
    let cluster = BTreeMap::from([("cluster:edge".parse()?, 1)]);
    Ok(WaitingVersion { placed: next.placed.into_keys().map(|process| (process, cluster.clone())).collect(), ..next })
}, Some("cluster:edge"))]
#[case::while_no_registry_answers(unserved("web"), true, |next: WaitingVersion| Ok(next), Some("machine:web"))]
#[case::that_waits_for_nothing_more(served_image("web"), true, |next: WaitingVersion| Ok(WaitingVersion { imports: BTreeMap::new(), ..next }), Some("machine:web"))]
#[case::and_not_of_one_that_cannot_start(served_image("web"), true, |next: WaitingVersion| {
    let refused = RefusedStart { at: Timestamp::UNIX_EPOCH, reasons: BTreeMap::from([("app:shop/release".parse()?, "app:shop/process:serve: it exited with 1".to_owned())]) };
    Ok(WaitingVersion { imports: BTreeMap::new(), refused: Some(refused), ..next })
}, None)]
fn a_repair_announces_the_import_of_a_release_that_waits(
    #[case] image: String,
    #[case] runs: bool,
    #[case] change: fn(WaitingVersion) -> Outcome<WaitingVersion>,
    #[case] on: Option<&str>,
) -> Outcome {
    let want = on.map_or_else(|| Ok(json!([])), announced)?;
    served(async |_| {
        let checkout = waiting(importing(image)?, runs, change).await?;
        let before = checkout.state().await?.waiting;
        for round in ["first", "second"] {
            let (published, ended) = checkout.repair().await?;
            assert_eq!(published, want, "after the {round} repair: {ended:?}");
        }
        assert_eq!(checkout.state().await?.waiting, before, "the release that waits");
        Ok(())
    })
}

#[rstest]
#[case::that_a_partial_apply_added(false, &[GRANTED])]
#[case::whose_former_version_runs(true, &[])]
#[tokio::test]
async fn an_app_that_waits_keeps_its_image_and_stands_in_its_running_version_if_it_has_one(#[case] runs: bool, #[case] imports: &[&str]) -> Outcome {
    let checkout = waiting(importing(served_image("web"))?, runs, Ok).await?;
    let state = checkout.state().await?;
    let web = document(&backend("tools").apps(site("web", served_image("web"))).environments(environment("production").machines(silent_server())))?;
    let standing = checkout.beside(web)?.operate("inspect", async |operator| operator.recorded_document(&state)).await?;
    let named = standing.environments.find(&checkout.environment).ok_or("the environment is gone")?;
    let bindings = named.overrides.iter().flat_map(|stated| stated.resources.values());
    let granted = bindings.filter_map(|binding| if let overrides::Binding::Granted(contract) = binding { Some(contract.to_string()) } else { None });
    let apps = named.apps.iter().flatten().map(ToString::to_string).collect::<BTreeSet<_>>();
    assert_eq!((apps, granted.collect::<Vec<_>>()), (["app:shop", "app:web"].map(str::to_owned).into(), imports.iter().map(ToString::to_string).collect()));
    let retained = state.retained(&OpenJobs::Unread);
    let kept = retained.iter().filter(|release| release.consumers.contains(&Consumer::Import)).flat_map(Retained::images);
    assert_eq!(kept.map(|(on, digest)| (on.to_string(), digest.to_string())).collect::<Vec<_>>(), [("machine:web".to_owned(), format!("sha256:{}", "1".repeat(64)))]);
    Ok(())
}

#[tokio::test]
async fn what_runs_keeps_its_size_and_its_count_and_a_new_rule_only_says_where() -> Outcome {
    let placing = |sized: fn(zirbana_declarations::Place, &zirbana_declarations::Machine) -> zirbana_declarations::Place| {
        let (web, machine) = (site("web", unserved("web")), silent_server());
        let production = environment("production").machines(&machine).place(sized(place(web.select("serve")), &machine));
        document(&backend("tools").apps(web).environments(production))
    };
    let rules = |document: &Document| document.environments.iter().flat_map(|named| named.place.clone()).collect::<Vec<_>>();
    let running = placing(|rule, _| rule.memory("512MiB"))?;
    let app = running.apps.first().ok_or("no app is declared")?;
    let mut state = Snapshot::default();
    release(&mut state, Contents { place: rules(&running), ..version(app, "first")? }, &whole())?;
    state.replicas.insert(Address::from(&app.id).child(serve()), placed("machine:web", 2, None)?);

    let edited = Checkout::of(placing(|rule, on| rule.on(on).replicas(5).memory("1GiB"))?)?;
    let standing = edited.operate("inspect", async |operator| operator.recorded_document(&state)).await?;
    assert_eq!(rules(&standing), rules(&placing(|rule, on| rule.on(on).replicas(2).memory("512MiB"))?), "the edited count and size wait for an apply");
    Ok(())
}

// --- [REPETITION]

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_apply_of_the_same_definition_writes_no_record(#[strategy = pasts()] past: Past, #[strategy = select(&EDITS[..])] edit: Edit, #[strategy = any::<Index>()] at: Index) {
    checked(async {
        let mut state = past.recorded()?.state;
        edit.make(at, &mut state)?;
        let checkout = Checkout::left(&past.backend, state).await?;
        let first = checkout.apply().await?.outcome;
        assert!(first.is_complete(), "{first:?}");
        let settled = checkout.state().await?.fingerprint()?;
        let second = checkout.apply().await?.outcome;
        assert!(second.is_complete(), "{second:?}");
        assert_eq!((checkout.state().await?.fingerprint()?, second.release), (settled, first.release), "a second apply after {}", edit.what);
        Ok(())
    })?;
}

// --- [SAVED_PLANS]

#[tokio::test]
async fn a_saved_plan_makes_a_release_of_a_new_maintenance_window_alone() -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    let previous = checkout.apply().await?.outcome.release.ok_or("missing first release")?;
    let maintained = checkout.beside(document(&backend("tools").environments(environment("production").maintenance(Maintenance::new("0 2 * * SUN", "1h"))))?)?;
    let (saved, _) = maintained.saved().await?;
    let released = maintained.execute(&saved).await?.release.ok_or("missing maintenance release")?;
    let (state, declared) = (maintained.state().await?, maintained.document.environments.first().ok_or("no environment is declared")?);
    assert_ne!(released.revision, previous.revision);
    assert_eq!((state.releases.applied(), state.declared.map(|held| held.maintenance)), (Some(&released), Some(declared.maintenance.clone())));
    Ok(())
}

#[test]
fn a_saved_plan_orders_no_build_server_that_would_join_a_mesh_nobody_reviewed() -> Outcome {
    let droplet = || digitalocean::droplet("s-4vcpu-8gb").region("nyc3").launch(Launch::new("debian-13-x64"));
    let (web, pool) = (machine("web", droplet()).connection(unprivileged()), machine_pool("builder", droplet(), 1).connection(unprivileged()));
    let page = app("web", files("public")).processes("serve", Process::new());
    let production = environment("production").builds(Builds::new().builders(Builder::machine(&pool))).place(place(&page).on(&web)).machines(web).machine_pools(pool);
    let checkout = Checkout::declaring(&backend("tools").mesh(wireguard::network().range("10.77.0.0/24")).apps(page).environments(production))?;
    let root = &checkout.host.root;
    fs_err::create_dir(root.join("public"))?;
    fs_err::write(root.join("public/index.html"), "page")?;
    assert!(Command::new("git").args(["init", "--quiet"]).arg(root).status()?.success(), "the checkout is a repository");
    served(async |shelf| {
        let (saved, _) = checkout.saved().await?;
        let servers = || shelf.change(|objects| objects.rows("droplets").count());
        let before = servers();
        let refused = checkout.execute(&saved).await;
        assert_matches!(refused, Err(DeploymentError::Resource { address, .. }) if address.to_string() == "machine-pool:builder", "the plan never said that the server joins the mesh");
        assert_eq!(servers(), before, "nothing is ordered for a plan that is refused");
        Ok(())
    })
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_saved_plan_names_a_later_change_and_else_finishes_its_run_and_repeats_without_a_write(
    #[strategy = pasts()] past: Past,
    #[strategy = select(&EDITS[..])] edit: Edit,
    #[strategy = additions()] later: Edit,
    #[strategy = any::<Index>()] at: Index,
) {
    checked(async {
        let checkout = Checkout::left(&past.backend, past.recorded()?.state).await?;
        let (saved, changes) = checkout.saved().await?;
        let mut elsewhere = checkout.beside(checkout.document.clone())?;
        elsewhere.host.engine = Engine::read(checkout.host.engine.path.with_file_name("lib.rs"))?;
        for other in [checkout.beside(past.backend.document.clone())?, elsewhere] {
            assert_matches!(other.execute(&saved).await, Err(DeploymentError::Stale { .. }), "another definition or engine");
        }

        let before = checkout.state().await?;
        let changed = checkout.update(|state| edit.make(at, state)).await??;
        let edited = checkout.state().await?.fingerprint()?;
        let refused = checkout.execute(&saved).await;
        assert!(is_refused_at(&refused, &changed), "{} at {changed}: {refused:?}", edit.what);
        assert_eq!(checkout.state().await?.fingerprint()?, edited, "a refusal after {} at {changed} writes nothing", edit.what);
        checkout.update(|state| *state = before).await?;

        let begun = changes.iter().take(at.index(changes.len() + 1)).map(|change| change.address.clone()).collect::<BTreeSet<_>>();
        let (part, _) = changes.select(|change| begun.contains(&change.address));
        let written = serde_json::to_value(&saved)?;
        let scope = Scope::deserialize(written.pointer("/basis/scope").ok_or("the saved plan has no scope")?)?;
        let revision = Revision::deserialize(written.get("revision").ok_or("the saved plan has no revision")?)?;
        let reviewed = ReviewedRelease { fingerprint: Fingerprint::of(&saved)?, scope };
        let identity = DeploymentIdentity { revision, fingerprint: Fingerprint::of(&begun)?, source: None, restores: None, reviewed: Some(reviewed.clone()), .. };
        checkout.update(|state| state.releases.begin(&identity, &whole())).await??;
        let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
        claim.begin(revision.id, Some(reviewed.fingerprint));
        let run = execution::Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), release: Some(revision.id), .. };
        let partial = part.execute(&run, async |_| Ok::<_, DeploymentError>(Outputs::default())).await;
        assert!(partial.unfinished.is_empty(), "unfinished: {:?}", partial.unfinished);
        let leaving = async {
            sleep(Duration::from_millis(50)).await;
            claim.release().await
        };
        let (finished, left) = join(Box::pin(checkout.execute(&saved)), leaving).await;
        left?;
        let finished = finished?;
        assert!(finished.failures.is_empty() && finished.withheld().next().is_none(), "after {begun:?}: {finished:?}");

        let settled = checkout.state().await?.fingerprint()?;
        let repeated = checkout.execute(&saved).await?;
        assert!(repeated.failures.is_empty() && repeated.withheld().next().is_none(), "replayed: {repeated:?}");
        assert_eq!((checkout.state().await?.fingerprint()?, finished.release, repeated.release), (settled, Some(identity.clone()), Some(identity)), "a completed plan repeats");
        let changed = checkout.update(|state| later.make(at, state)).await??;
        let refused = checkout.execute(&saved).await;
        assert!(is_refused_at(&refused, &changed), "{} at {changed} after the release: {refused:?}", later.what);
        Ok(())
    })?;
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn a_saved_removal_holds_through_the_release_of_an_app_beside_it(#[strategy = pasts()] past: Past, #[strategy = any::<Index>()] app: Index) {
    checked(async {
        let (zone, external) = ("zone:example.com".parse::<Address>()?, DnsZone::External { id: "zone:example.com".parse()? });
        let mut recorded = past.recorded()?.after(&past.backend, &Step::Apply { .. })?;
        recorded.state.place(&zone, settled(external.clone()));
        let checkout = Checkout::left(&past.backend, recorded.state.clone()).await?;
        let saved = checkout.removal(Selection::Obsolete { data: BTreeSet::new() }).await?;
        let applying = async || checkout.operate("destroy", async |operator| saved.apply(operator).await).await;
        assert_eq!(saved.removals.resources.keys().collect::<Vec<_>>(), [&zone]);

        checkout.update(|state| state.place(&zone, settled(external))).await?;
        assert_matches!(applying().await, Err(failure) if matches!(failure.find(), Some(RemovalError::Stale { difference: Difference::Recorded(address), .. }) if **address == zone));

        let chosen = vec![app.get(&past.backend.document.apps).id.name().clone()];
        let beside = recorded.after(&past.backend, &Step::Apply { chosen: chosen.clone(), changed: chosen.clone(), .. })?;
        checkout.update(|state| *state = beside.state).await?;
        let removed = applying().await?;
        assert!(!removed.is_partial(), "beside a release of {chosen:?}: {removed}");
        let left = checkout.state().await?.fingerprint()?;
        let repeated = applying().await?;
        assert!(!repeated.is_partial(), "a finished removal repeats: {repeated}");
        assert_eq!(checkout.state().await?.fingerprint()?, left, "a finished removal repeats without a write");
        Ok(())
    })?;
}

// --- [ROLLBACKS]

#[rstest]
#[case::of_the_state_it_was_planned_on(false)]
#[case::of_a_state_with_another_release_since(true)]
fn a_rollback_opens_ssh_to_its_operators_while_the_state_it_was_planned_on_holds(#[case] is_changed: bool) -> Outcome {
    let (document, app) = guarded()?;
    served(async |shelf| {
        let checkout = Checkout::of(document)?;
        let opened = || shelf.change(|objects| objects.rows("firewalls").filter_map(|(_, firewall)| firewall["inbound_rules"].as_array()).flatten().count());
        checkout.apply().await?;
        let before = opened();
        for name in ["first", "second"] {
            checkout.update(|state| release(state, version(&app, name)?, &whole())).await??;
        }
        let firewalls = shelf.change(|objects| objects.rows("firewalls").map(|(path, _)| path.clone()).collect::<Vec<_>>());
        for firewall in firewalls {
            shelf.change(|objects| objects.edit(&firewall, &json!({ "inbound_rules": [] })).map(drop));
        }

        let planned = checkout.rollback(None).await?;
        let beside = is_changed.then(|| Address::from(Segment::App(literal!(Name, "wiki"))).child(Segment::Release));
        checkout.update(|state| beside.iter().for_each(|address| state.place(address, Request::completed((), ())))).await?;
        let restored = checkout.operate("rollback", async |operator| planned.apply(operator).await).await;
        let is_attempted = restored.as_ref().is_err_and(|failure| failure.find::<PartialPlan>().is_some());
        assert!(before > 0, "`apply` opens SSH to the operators");
        assert_eq!((opened(), is_attempted), (if is_changed { 0 } else { before }, !is_changed), "the server answers no login in either case: {restored:?}");
        Ok(())
    })
}

#[test]
fn a_rollback_goes_on_with_the_one_of_an_app_after_a_later_apply_of_another_was_cut_off() -> Outcome {
    let (document, app) = guarded()?;
    served(async |_| {
        let checkout = Checkout::of(document)?;
        for name in ["first", "second"] {
            checkout.update(|state| release(state, version(&app, name)?, &whole())).await??;
        }
        let history = checkout.state().await?.releases.history().collect::<Vec<_>>();
        let [second, first] = history.as_array().ok_or("the state records two releases")?;
        for (holder, restores) in [("app:web", Some(first.release.revision.id)), ("app:wiki", None)] {
            let (identity, covered) = (DeploymentIdentity { revision: Revision::new(Timestamp::now()), restores, ..second.release.clone() }, BTreeSet::from([holder.parse()?]));
            checkout.update(|state| state.releases.begin(&identity, &covered)).await??;
        }
        let [from, to] = [second, first].map(|held| held.apps.get(&app.id).copied());
        assert_eq!(checkout.rollback(None).await?.plan.apps, BTreeMap::from([(app.id.clone(), VersionChange { from, to })]));
        Ok(())
    })
}

#[tokio::test]
async fn a_rollback_to_a_release_nobody_recorded_is_refused() -> Outcome {
    let ((document, app), unknown) = (guarded()?, Uuid::new_v4());
    let checkout = Checkout::holding(document, |state| release(state, version(&app, "first")?, &whole())).await?;
    let refused = checkout.rollback(Some(unknown)).await.map(drop);
    assert_matches!(refused, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(RedeploymentError::Unknown(id)) if *id == unknown));
    Ok(())
}
