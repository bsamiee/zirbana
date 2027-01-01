use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, error::Error, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::Arc;

use futures::future::join;
use jiff::Timestamp;
use nonempty_collections::nev;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{Index, subsequence};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::telemetry::Telemetry;
use zirbana::{decoding::read, literal, resource};
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_compute::machines::Machine;
use zirbana_declarations::cloudflare;
use zirbana_declarations::digitalocean::{self, Launch};
use zirbana_declarations::{Builder, Builds, Maintenance, Process, Unnamed, wireguard};
use zirbana_declarations::{app, backend, environment, files, granted, image, machine, machine_pool, override_, place, postgres, queue, subnet, vpc};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::plan::report::PartialPlan;
use zirbana_deployment::plan::{Executable, Intended, Proposal, Review, VersionChange};
use zirbana_deployment::releases::redeployment::RedeploymentError;
use zirbana_deployment::requests::programs::{Status, WorkloadRun};
use zirbana_deployment::retirement::Retirement;
use zirbana_deployment::retirement::report::Target;
use zirbana_deployment::state::release::{Contents, RefusedStart, RolloutStage, Running, WaitingVersion};
use zirbana_deployment::state::replicas::{Replicas, Service};
use zirbana_deployment::state::retention::{Consumer, OpenJobs, Retained};
use zirbana_deployment::state::work::Infrastructure;
use zirbana_deployment::state::work::workloads::{Artifacts, Attempt, Purpose, TaskRun};
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity, Snapshot};
use zirbana_deployment::{Context, DeploymentError, RemovalSelection, Stale, releases};
use zirbana_dns::zones::Zone;
use zirbana_faults::{Fault, sweep};
use zirbana_jobs::WorkerOrigin;
use zirbana_jobs::postgres::OpenWork;
use zirbana_placement_tests::{Backend, backends};
use zirbana_project_tests::document;
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_rollouts::autoscaling::{Cause, Desired};
use zirbana_rollouts::rollout;
use zirbana_service_manager::runs::Exit;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Partition, Scope, StateFailure};
use zirbana_state_tests::Memory;
use zirbana_telemetry::storage::{BatchFilter, Query};
use zirbana_telemetry::{TelemetryStore, signals::text};

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, bought, boxed, contents, declared, deploy, holder, identity, is_refused, object, request, runtime, served_image, settled, unserved};
use crate::state::member;
use crate::{closed, server, supplied, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

const TASK: &str = "app:web/process:migrate";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Deployment {
    number: u32,
    covers: Apps,
    changes: Apps,
    leaves: Apps,
    breaks: Apps,
}

impl Deployment {
    fn covers(&self, app: &Id<{ Kind::App }>) -> bool { self.covers.is_empty() || self.covers.contains(app) }

    fn record(&self, backend: &Backend, state: &mut Snapshot) -> Result<Option<DeploymentIdentity>, StateFailure> {
        let Self { number, covers, changes, leaves, breaks } = self;
        let release = identity(*number)?;
        state.declared = covers.is_empty().then(|| Box::new(backend.environment.clone())).or_else(|| state.declared.take());
        state.records.retain(|address, _| !leaves.iter().any(|app| self.covers(app) && Address::from(app).contains(address)));
        let is_moved = |app: &&App| self.covers(&app.id) && !leaves.contains(&app.id) && (changes.contains(&app.id) || running(state, &app.id).is_none());
        let requests = backend.document.apps.iter().filter(is_moved).flat_map(|app| {
            let (owner, is_over) = (Address::from(&app.id), !breaks.contains(&app.id));
            let stored = app.connections().filter(|connection| !matches!(connection.request, resource::Request::Process(_))).map(resource::connection::Connection::address);
            let started = || Request { receipt: Some(Attempt::Due(Purpose::Seed(owner.clone())).into()), ..request(Action::Update, Artifacts::Checkout(None)) };
            let program = if is_over { settled(Artifacts::Checkout(None)) } else { started() };
            let version = is_over.then(|| released(contents(app, release.fingerprint)));
            let program = (owner.child(Segment::Process(literal!(Name, "web"))), program);
            stored.map(|part| (part, settled(Artifacts::Checkout(None)))).chain([program]).chain(version).collect::<Vec<_>>()
        });
        let requests = requests.collect::<Vec<_>>();
        deploy(state, &release, covers, requests)
    }
}

#[derive(Debug, Clone)]
struct Past {
    backend: Backend,
    deployments: Vec<Deployment>,
}

impl Past {
    fn state(&self) -> Result<Snapshot, StateFailure> {
        let mut state = Snapshot::default();
        self.deployments.iter().try_for_each(|deployment| deployment.record(&self.backend, &mut state).map(drop))?;
        Ok(state)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn running(state: &Snapshot, app: &Id<{ Kind::App }>) -> Option<Uuid> { state.record(&release_of(app))?.basis() }

fn is_refused_at<T>(applied: &Result<T, DeploymentError>, changed: &Address) -> bool {
    matches!(applied.as_ref().err().and_then(DeploymentError::only), Some(Stale { reason, .. }) if reason.split_whitespace().any(|word| word == changed.to_string()))
}

fn renamed<T: Serialize + DeserializeOwned>(stored: &T) -> Outcome<T> {
    let text = serde_json::to_string(stored)?.replace("app:api", "app:store").replace("machine:web", "machine:edge");
    Ok(read(text.replace(r#"["app:store"]"#, r#"["app:api"]"#).as_bytes())?)
}

fn checked(law: impl AsyncFnOnce() -> Outcome) -> Result<(), TestCaseError> { runtime()?.block_on(boxed(|| law())).map_err(|error| TestCaseError::fail(error.to_string())) }

impl Checkout {
    async fn left(backend: &Backend, state: Snapshot) -> Outcome<Self> {
        let emptied = Environment { id: backend.environment.id.clone(), .. };
        let checkout = Self::of(Document { environments: vec![emptied], ..Document::new(backend.document.backend.clone()) })?;
        checkout.update(|held| *held = state).await?;
        Ok(checkout)
    }

    async fn deploy(&self, number: u32, requests: impl IntoIterator<Item = (Address, Request<Infrastructure>)>) -> Outcome {
        self.update(|state| deploy(state, &identity(number)?, &Apps::new(), requests)).await??;
        Ok(())
    }

    async fn saved(&self) -> Result<Box<Executable>, DeploymentError> {
        let planning = self.operate("plan", async |operator| {
            let Proposal { plan, executable, .. } = operator.plan(&operator.intended(&Apps::new()).await?, Review::saving()).await?;
            executable.ok_or_else(|| PartialPlan(Arc::new(plan)).into())
        });
        planning.await
    }

    async fn execute(&self, saved: &Executable) -> Result<releases::Outcome, DeploymentError> { Ok(self.operate("apply", async |operator| saved.apply(operator).await).await?.outcome) }

    async fn repeated(&self, run: impl AsyncFn() -> Result<releases::Outcome, DeploymentError>) -> Outcome<Option<DeploymentIdentity>> {
        let first = run().await?;
        let settled = self.state().await?.fingerprint()?;
        let second = run().await?;
        assert!(first.is_complete() && second.is_complete(), "{first:?}, then {second:?}");
        assert_eq!((self.state().await?.fingerprint()?, &second.release), (settled, &first.release), "a second run writes nothing");
        Ok(first.release)
    }

    async fn interrupt(&self, saved: &Executable, [stopped, killed]: [usize; 2]) -> Result<(), DeploymentError> {
        let (seen, stop, death) = (AtomicUsize::new(0), CancellationToken::new(), CancellationToken::new());
        let ends = [(stopped, stop.clone()), (killed, death.clone())];
        let run = Run::new("apply").with_cancellation(stop).with_progress(move |_| {
            let event = seen.fetch_add(1, Ordering::Relaxed);
            ends.iter().filter(|(at, _)| *at == event).for_each(|(_, end)| end.cancel());
        });
        let operator = Context::new(&run, &self.host, &self.document).operator(&self.environment)?;
        drop(death.run_until_cancelled(boxed(|| saved.apply(&operator))).await);
        Ok(())
    }

    async fn refuses_elsewhere(&self, saved: &Executable, another: Document) -> Outcome {
        let mut elsewhere = self.beside(self.document.clone())?;
        elsewhere.host.engine = Engine::read(self.host.engine.path.with_file_name("lib.rs"))?;
        for other in [self.beside(another)?, elsewhere] {
            assert_matches!(other.execute(saved).await, Err(failure) if failure.only::<Stale>().is_some(), "another definition or engine");
        }
        Ok(())
    }

    async fn refuses_after(&self, saved: &Executable, change: Index) -> Outcome {
        let at = self.update(|state| changed(state, change)).await?;
        let edited = self.state().await?.fingerprint()?;
        let refused = self.execute(saved).await;
        assert!(is_refused_at(&refused, &at), "a change at {at}: {refused:?}");
        assert_eq!(self.state().await?.fingerprint()?, edited, "a refusal after a change at {at} writes nothing");
        Ok(())
    }

    async fn releases_a_window_alone(&self) -> Outcome {
        let applied = self.repeated(async || Ok(self.apply().await?.outcome)).await?;
        let window = declared(&environment("production").maintenance(Maintenance::new("0 2 * * SUN", "1h")))?;
        let maintained = self.beside(Document { environments: vec![window], ..self.document.clone() })?;
        let saved = maintained.saved().await?;
        assert_ne!(maintained.execute(&saved).await?.release, applied, "a new maintenance window alone is a release");
        Ok(())
    }

    async fn finishes_after_another(&self, saved: &Executable) -> Outcome {
        let begun = self.state().await?.releases.pending().cloned();
        let claim = self.store.open(&self.environment, Scope::everything(), &holder()).await?;
        let leaving = async {
            sleep(Duration::from_millis(50)).await;
            claim.release().await
        };
        let (finished, left) = join(boxed(|| self.repeated(async || self.execute(saved).await)), leaving).await;
        left?;
        let finished = finished?;
        assert!(begun.is_none() || finished == begun, "the run that waited for another command goes on with the release that began: {finished:?}");
        Ok(())
    }

    async fn rollback(&self, to: Option<Uuid>) -> Result<Intended<'static>, DeploymentError> { self.operate("rollback", async |operator| operator.rollback(to).await).await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn served(work: impl AsyncFnOnce(&Shelf) -> Outcome) -> Outcome {
    let shelf = Arc::new(Shelf::digitalocean(|objects| {
        let size = json!({ "slug": "s-4vcpu-8gb", "available": true, "regions": ["nyc3"], "vcpus": 4, "memory": 8192, "disk": 160, "price_hourly": 0.071_43, "price_monthly": 48.0 });
        objects.stock("droplets/7", &json!({ "id": 7 }));
        objects.stock("sizes/s-4vcpu-8gb", &size);
    }));
    supplied(Arc::clone(&shelf), async || work(&shelf).await)
}

fn serve() -> Segment { Segment::Process(literal!(Name, "serve")) }
fn site(name: &str, reference: String) -> zirbana_declarations::App { app(name, image(reference)).processes("serve", Process::new()) }
fn compiled(app: zirbana_declarations::App) -> Outcome<App> { Ok(document(&backend("tools").apps(app))?.apps.pop().ok_or("no app is declared")?) }
fn silent_server() -> zirbana_declarations::Machine { server("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3")).existing("7") }

fn guarded() -> Outcome<(Document, App)> {
    let web = silent_server();
    let shop = vpc("shop", "10.20.0.0/16").provider(digitalocean::vpc("nyc3")).operators("198.51.100.0/24").subnets(subnet("10.20.1.0/24").machines(&web));
    let document = document(&backend("tools").apps(site("web", unserved("web"))).environments(environment("production").machines(web).networks(shop)))?;
    let app = document.apps.first().cloned().ok_or("the document declares no app")?;
    Ok((document, app))
}

// --- [VERSIONS]

fn release_of(app: &Id<{ Kind::App }>) -> Address { Address::from(app).child(Segment::Release) }
fn version(app: &App, name: &str) -> Outcome<Contents> { Ok(contents(app, Fingerprint::of(&name)?)) }
fn released(version: Contents) -> (Address, Request<Infrastructure>) { (release_of(&version.app.id), Request::completed(version, Running::default())) }

fn cut_off(version: Contents) -> (Address, Request<Infrastructure>) {
    let stage = RolloutStage { strategy: rollout::Strategy::default(), running: Running::default(), parts: BTreeMap::new(), .. };
    (release_of(&version.app.id), Request { receipt: Some(stage.into()), ..request(Action::Update, version) })
}

pub(crate) fn placed(copies: usize) -> Outcome<Replicas> {
    let desired = Desired { copies, since: Timestamp::UNIX_EPOCH, cause: Cause::Declared };
    Ok(Replicas { desired, places: [("machine:web".parse()?, copies)].into(), .. })
}

async fn waiting(reference: String, ran: &[&str], change: fn(WaitingVersion) -> Outcome<WaitingVersion>) -> Outcome<Checkout> {
    const GRANTED: &str = "studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b";
    let shop = site("shop", reference.clone()).resources("orders", postgres());
    let production = environment("production").machines(silent_server()).overrides(override_(&shop).resources("orders", granted::database(GRANTED)));
    let document = document(&backend("tools").apps([site("web", reference), shop]).environments(production))?;
    let [web, shop] = document.apps.as_array().cloned().ok_or("the document declares two apps")?;
    let overrides = document.environments.first().map_or_default(|named| named.overrides.clone());
    let (owner, on) = (Address::from(&shop.id), "machine:web".parse::<ComputeTarget>()?);
    let running = Running { images: BTreeMap::from([(on.clone(), format!("sha256:{}", "1".repeat(64)).parse()?)]), .. };
    let next = change(WaitingVersion {
        request: Request::completed(Contents { overrides, ..version(&shop, "waiting")? }, running),
        placed: BTreeMap::from([(owner.child(serve()), BTreeMap::from([(on, 1)]))]),
        imports: BTreeMap::from([(GRANTED.parse()?, BTreeSet::new())]),
        refused: None,
    })?;
    let former = App { resources: BTreeMap::new(), ..shop };
    let versions = iter::chain([version(&web, "first")], ran.iter().map(|name| version(&former, name))).map(|version| version.map(released)).collect::<Outcome<Vec<_>>>()?;
    let checkout = Checkout::of(document)?;
    checkout.deploy(1, versions).await?;
    checkout.update(|state| drop(state.waiting.insert(owner, next))).await?;
    Ok(checkout)
}

// --- [HISTORIES]

fn pasts() -> impl Strategy<Value = Past> {
    backends().prop_flat_map(|backend| {
        let apps = backend.document.apps.iter().map(|app| app.id.clone()).collect::<Vec<_>>();
        let some = || subsequence(apps.clone(), 0..=apps.len()).prop_map(Apps::from_iter);
        let releases = vec((some(), some(), vec((some(), some()), 1..=2)), 1..=4).prop_map(|releases| {
            let runs = releases
                .into_iter()
                .zip(1..)
                .flat_map(|((covers, leaves, runs), number)| runs.into_iter().map(move |(changes, breaks)| Deployment { number, covers: covers.clone(), changes, leaves: leaves.clone(), breaks }));
            runs.collect()
        });
        (Just(backend), releases).prop_map(|(backend, deployments)| Past { backend, deployments })
    })
}

fn changed(state: &mut Snapshot, at: Index) -> Address {
    let new = [Address::from(&literal!(Id<Machine>, "box")), release_of(&literal!(Id<App>, "wiki"))];
    let address = at.get(&state.records.keys().cloned().chain(new).collect::<Vec<_>>()).clone();
    match Id::<{ Kind::Machine }>::try_from(&address) {
        Ok(machine) => drop(state.hosts.insert(machine, HOST_KEY.to_owned())),
        Err(_) => state.place(&address, Request::completed((), ())),
    }
    address
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORY]

#[property_test]
fn a_committed_release_names_the_request_each_app_runs_also_after_a_repair_of_one(#[strategy = pasts()] past: Past) {
    let (mut state, mut committed) = (Snapshot::default(), Vec::<(DeploymentIdentity, BTreeMap<Id<{ Kind::App }>, Uuid>)>::new());
    for deployment in &past.deployments {
        if let Some(release) = deployment.record(&past.backend, &mut state)? {
            let (covered, others) = past.backend.document.apps.iter().map(|app| &app.id).partition::<Vec<_>, _>(|app| deployment.covers(app));
            let stays = others.into_iter().filter_map(|app| Some((app.clone(), *committed.last()?.1.get(app)?)));
            let apps = stays.chain(covered.into_iter().filter_map(|app| Some((app.clone(), running(&state, app)?)))).collect();
            committed.retain(|(former, _)| *former != release);
            committed.push((release, apps));
        }
        let named = state.releases.history().map(|committed| (committed.release, committed.apps)).collect::<Vec<_>>();
        let want = committed.iter().rev().cloned().collect::<Vec<_>>();
        prop_assert_eq!((named, state.releases.applied()), (want, committed.last().map(|(release, _)| release)), "after {:?}", deployment);
    }
    for (release, _) in committed {
        let reused = DeploymentIdentity { fingerprint: Fingerprint::of(&"another definition")?, ..release };
        assert_matches!(state.releases.begin(&reused, &BTreeSet::new()), Err(StateFailure::Conflict { .. }), "{reused:?} takes the ID of another release");
    }
}

#[tokio::test]
async fn an_app_never_takes_the_name_of_one_that_is_still_recorded() -> Outcome {
    let recorded = ["app:web/process:serve", "app:shop/database:db"].try_map(str::parse::<Address>)?;
    let renamed = document(&backend("tools").apps(site("shop", unserved("shop")).aliases("app:web")).environments(environment("production")))?;
    let checkout = Checkout::of(renamed)?;
    checkout.update(|state| recorded.iter().for_each(|address| state.place(address, Request::completed((), ())))).await?;
    let opened = checkout.store.clone().renaming(&checkout.document).open(&checkout.environment, Scope::everything(), &holder()).await;
    assert_matches!(opened, Err(StateFailure::Conflict { .. }), "one app would have the data of both");
    assert_eq!(checkout.state().await?.records.into_keys().collect::<BTreeSet<_>>(), recorded.into());
    Ok(())
}

#[rstest]
#[case::of_an_app_with_releases("app:api/process:serve", site("api", unserved("api")).resources("db", postgres()))]
#[case::of_a_container_before_any_release("container:search", _)]
#[tokio::test(start_paused = true)]
async fn a_rename_cut_at_any_call_ends_with_every_record_run_and_release_under_the_new_names(
    #[case] workload: Address,
    #[case(opt)] api: Option<zirbana_declarations::App>,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Outcome {
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
    #[display("history/{workload}/{run}")]
    struct Finished {
        workload: Address,
        run: Uuid,
    }

    let next = backend("tools").apps(site("store", unserved("api")).resources("db", postgres()).aliases("app:api"));
    let next = document(&next.environments(environment("production").machines(closed("edge").aliases("machine:web"))))?;
    let former = api.map(|api| {
        let (mut api, mut state) = (compiled(api)?, Snapshot::default());
        api.processes.values_mut().for_each(|process| process.entry = Some(nev!["app:api".to_owned()]));
        let [database, program] = ["app:api/database:db", "app:api/process:serve"].try_map(str::parse::<Address>)?;
        deploy(&mut state, &identity(1)?, &Apps::new(), [(database.clone(), Request::completed((), ())), released(version(&api, "first")?)])?;
        let (address, open) = cut_off(version(&api, "second")?);
        let open = Request { dependencies: [program].into(), inputs: [(database, object::<Machine>(None, "7"))].into(), ..open };
        deploy(&mut state, &identity(2)?, &Apps::from([api.id]), [(address, open)])?;
        state.hosts.insert(literal!(Id<Machine>, "web"), HOST_KEY.to_owned());
        Outcome::Ok(state)
    });
    let former = former.transpose()?;
    let moved = former.as_ref().map(renamed).transpose()?.map(serde_json::to_value).transpose()?;
    let finished = Finished { workload: workload.clone(), run: Uuid::from_u128(1) };
    let ended = WorkloadRun { id: finished.run, workload, requested: Timestamp::UNIX_EPOCH, target: Some("machine:web".parse()?), due: None, status: Status::Queued };
    let ended = json!({ "Completed": ended });

    let trials = sweep(fault, 1, async |point| {
        let (memory, mut checkout) = (Memory::default(), Checkout::of(next.clone())?);
        checkout.store = ClaimStore::new(memory.clone(), &next.backend, None);
        checkout.update(|state| former.iter().for_each(|former| state.clone_from(former))).await?;
        let journal = Partition { store: Arc::new(memory.clone()), root: ["tools", "production", HostDuty::Workloads.into_str()].into_iter().collect(), .. };
        journal.claim::<Finished, Value>(Scope::everything(), &holder()).await?.during(async |claim| claim.set(finished.clone(), Some(ended.clone())).await).await?;

        let renaming = async |store: Memory| {
            let claim = ClaimStore::new(store, &next.backend, None).renaming(&next).open(&checkout.environment, Scope::write(["app:blog"]), &holder()).await?;
            claim.release().await
        };
        drop(point.run(renaming(memory.behind(point))).await);
        sleep(journal.lease * 2).await;
        renaming(memory.clone()).await?;

        let runs = journal.read::<Finished, Value>(&Scope::everything()).await?;
        assert_eq!(runs.iter().collect::<Vec<_>>(), [(&renamed(&finished)?, &renamed(&ended)?)], "{point}");
        let state = checkout.store.inspect(&checkout.environment).await?.snapshot;
        assert_eq!(state.map(serde_json::to_value).transpose()?, moved, "{point}");
        Ok::<_, Box<dyn Error>>(())
    });
    trials.await.map_err(|failed| failed.to_string().into())
}

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_import_adds_what_is_new_and_a_destination_that_came_later_is_owed_all_of_the_releases_in_state(#[strategy = pasts()] past: Past) {
    let importing = || {
        checked(async || {
            let mut checkout = Checkout::left(&past.backend, Snapshot::default()).await?;
            checkout.document.telemetry = Some(Telemetry { endpoint: "http://127.0.0.1:9".parse()?, .. });
            let store = TelemetryStore::new(&checkout.host.home.join("history.sqlite"));
            let import = async |otlp| checkout.operate("telemetry", async |operator| operator.import_releases(&store, otlp).await).await.map(|(import, _)| import);
            let query = Query::<BatchFilter> { since: Some(Timestamp::UNIX_EPOCH), limit: NonZero::new(10_000), ..Query::default() };
            let mut state = Snapshot::default();
            for deployment in &past.deployments {
                deployment.record(&past.backend, &mut state)?;
                checkout.update(|held| held.clone_from(&state)).await?;
                let (first, second) = (import(false).await?, import(false).await?);
                let written = second.releases.iter().map(|release| release.added).sum::<usize>();
                assert_eq!((first.releases.len(), written), (second.releases.len(), 0), "a second import after {deployment:?}");
                let held = store.read(&query, Timestamp::now()).await?;
                let named = held.log_records().filter_map(|(_, log)| text(&log.attributes, "deployment.action.id")).collect::<BTreeSet<_>>();
                let released = state.releases.history().flat_map(|committed| committed.apps.into_values()).map(|request| request.to_string()).collect::<Vec<_>>();
                assert!(released.iter().all(|request| named.contains(request.as_str())), "{released:?} ran after {deployment:?}, and the history has {named:?}");
            }

            let sent = import(true).await?;
            let listed = sent.releases.iter().map(|release| release.revision.id.simple().to_string()).collect::<BTreeSet<_>>();
            let owed = store.read(&query, Timestamp::now()).await?.records.into_iter().filter(|stored| !stored.traces.is_disjoint(&listed)).count();
            assert_eq!(sent.exported.into_values().map(|export| export.pending).collect::<Vec<_>>(), [owed as u64], "after {:?}", past.deployments);
            Ok(())
        })
    };
    temp_env::with_var("OTEL_EXPORTER_OTLP_TIMEOUT", Some("500"), importing)?;
}

// --- [RETENTION]

#[property_test(config = ProptestConfig::with_cases(16))]
fn an_apply_forgets_the_releases_whose_images_are_gone_and_leaves_the_others_as_they_were(#[strategy = vec(any::<(bool, bool, bool)>(), 1..8)] steps: Vec<(bool, bool, bool)>) {
    checked(async || {
        let [web, wiki] = [compiled(site("web", unserved("web")))?, compiled(app("wiki", files("public")))?];
        let (checkout, mut gone) = (Checkout::with(&environment("production"))?, BTreeSet::new());
        for (&(is_whole, is_first, is_gone), number) in steps.iter().zip(1..) {
            let (named, built) = (if is_first { &web } else { &wiki }, if is_gone { &wiki } else { &web });
            let app = App { id: named.id.clone(), source: built.source.clone(), ..web.clone() };
            let covers = if is_whole { Apps::new() } else { Apps::from([app.id.clone()]) };
            let (address, request) = released(version(&app, "")?);
            gone.extend(is_gone.then_some(request.id));
            checkout.update(|state| deploy(state, &identity(number)?, &covers, [(address, request)])).await??;
        }
        let before = checkout.state().await?;
        let latest = checkout.repeated(async || Ok(checkout.apply().await?.outcome)).await?;
        let [(left, returnable), (_, wanted)] = [checkout.state().await?, before].map(|state| {
            let earlier = state.releases.history().filter(|committed| Some(&committed.release) != latest.as_ref()).map(|committed| (committed.release.revision, committed.apps));
            earlier.partition::<Vec<_>, _>(|(_, returned)| returned.values().any(|request| gone.contains(request)))
        });
        assert_eq!(returnable, wanted, "a rollback finds each release that still has its images");
        assert!(left.is_empty() || steps.iter().any(|(is_whole, ..)| !is_whole), "whole releases without their images stay: {left:?}");
        Ok(())
    })?;
}

#[rstest]
#[case::nothing(None, &[], Some(0), None)]
#[case::a_copy_that_serves(Some(Service::Serving), &[], Some(0), Some(Consumer::Serving))]
#[case::a_copy_that_drains(Some(Service::Leaving { until: Timestamp::UNIX_EPOCH }), &[], Some(0), Some(Consumer::Draining { until: Timestamp::UNIX_EPOCH }))]
#[case::no_copy_that_stopped(Some(Service::Stopped), &[], Some(0), None)]
#[case::a_job_that_its_workers_alone_can_finish(None, &[], Some(1), Some(Consumer::Jobs { queue: "mail".to_owned() }))]
#[case::jobs_that_nobody_could_read(None, &[], None, Some(Consumer::UnreadJobs))]
#[case::no_jobs_once_none_was_left(None, &[Some(0)], None, None)]
#[case::no_jobs_after_a_look_that_failed_since(None, &[Some(0), None], None, None)]
#[case::jobs_of_a_copy_that_stopped_and_still_stands(Some(Service::Stopped), &[Some(0)], None, Some(Consumer::UnreadJobs))]
#[case::a_job_that_somebody_replayed(None, &[Some(0), Some(1)], None, Some(Consumer::UnreadJobs))]
#[tokio::test]
async fn a_release_before_the_one_a_rollback_returns_to_stays_for(
    #[case] copy: Option<Service>,
    #[case] looks: &[Option<u64>],
    #[case] jobs: Option<u64>,
    #[case] want: Option<Consumer>,
    #[values(released, cut_off)] ended: fn(Contents) -> (Address, Request<Infrastructure>),
) -> Outcome {
    let (checkout, mail) = (Checkout::with(&environment("production"))?, compiled(site("web", unserved("web")).resources("mail", queue(Unnamed)))?);
    let (process, [first, second]) = (Address::from(&mail.id).child(serve()), [1, 2].map(Uuid::from_u128));
    checkout.deploy(1, [ended(version(&mail, "first")?)]).await?;
    checkout.deploy(2, [released(version(&mail, "second")?)]).await?;
    checkout.deploy(3, [released(version(&mail, "third")?)]).await?;
    let copied = copy.map(|service| Outcome::Ok((process.clone(), Replicas { members: [("web".to_owned(), member(first, "machine:web", service)?)].into(), ..placed(1)? })));
    let copied = copied.transpose()?;
    checkout.update(|state| state.replicas.extend(copied)).await?;

    let read = |waiting: Option<u64>| {
        let origins = vec![WorkerOrigin { process: process.to_string(), release: first.to_string() }];
        let open = |waiting| OpenWork { queue: "mail".to_owned(), group: None, version: Some("1".to_owned()), leased: 0, suspended: 0, waiting, next_visible: None, origins };
        waiting.map_or(OpenJobs::Unread, |waiting| OpenJobs::Read(Some(waiting).filter(|waiting| *waiting > 0).map(open).into_iter().collect()))
    };
    for waiting in looks {
        checkout.update(|state| state.settle_jobs(&state.without_jobs(&read(*waiting)), |_| true)).await?;
    }
    let state = checkout.state().await?;
    let retained = state.retained(&read(jobs));
    let consumers = |id| retained.iter().filter(|release| release.request.release == Some(id)).flat_map(|release| release.consumers.iter().cloned()).collect::<Vec<_>>();
    assert_eq!((consumers(first).as_slice(), consumers(second).contains(&Consumer::Rollback)), (want.as_slice(), true));
    Ok(())
}

// --- [IMPORTS]

#[rstest]
#[case::whose_app_never_ran(Some("machine:web"), _, &[])]
#[case::beside_its_former_version(Some("machine:web"))]
#[case::whose_place_is_a_cluster(Some("cluster:edge"), _, _, |next: WaitingVersion| {
    let cluster = BTreeMap::from([("cluster:edge".parse()?, 1)]);
    Ok(WaitingVersion { placed: next.placed.into_keys().map(|process| (process, cluster.clone())).collect(), ..next })
})]
#[case::while_no_registry_answers(Some("machine:web"), unserved("web"))]
#[case::that_waits_for_nothing_more(Some("machine:web"), _, _, |next: WaitingVersion| Ok(WaitingVersion { imports: BTreeMap::new(), ..next }))]
#[case::and_not_of_one_that_cannot_start(None, _, _, |next: WaitingVersion| {
    let refused = RefusedStart { at: Timestamp::UNIX_EPOCH, reasons: BTreeMap::from([("app:shop/release".parse()?, "app:shop/process:serve: it exited with 1".to_owned())]) };
    Ok(WaitingVersion { imports: BTreeMap::new(), refused: Some(refused), ..next })
})]
fn a_repair_announces_the_import_of_a_release_that_waits(
    #[case] on: Option<&str>,
    #[case(default(served_image("web")))] image: String,
    #[case(default(&["first"]))] ran: &[&str],
    #[case(default(Ok))] change: fn(WaitingVersion) -> Outcome<WaitingVersion>,
) -> Outcome {
    served(async |_| {
        let checkout = waiting(image, ran, change).await?;
        let (before, want) = (checkout.state().await?, on.map(|on| json!(["app:shop", [on], true])).into_iter().collect::<Value>());
        for round in ["first", "second"] {
            let ended = checkout.operate("repair", async |operator| operator.repair(Uuid::from_u128(1)).await).await;
            let published = checkout.published().await?.unwrap_or_default();
            let uses = published["uses"].as_array().into_iter().flatten().map(|used| json!([used[0][0], used[1]["on"], used[1].get("taken").map(Value::is_null)]));
            assert_eq!(uses.collect::<Value>(), want, "after the {round} repair: {ended:?}");
        }
        assert_eq!(checkout.state().await?.waiting, before.waiting, "the release that waits");

        let retained = before.retained(&OpenJobs::Unread);
        let kept = retained.iter().filter(|release| release.consumers.contains(&Consumer::Import)).flat_map(Retained::images);
        assert_eq!(kept.map(|(on, _)| on.to_string()).collect::<Vec<_>>(), ["machine:web"], "its image stays");
        let unnamed = checkout.beside(Document { apps: Vec::new(), ..checkout.document.clone() })?;
        let standing = unnamed.operate("inspect", async |operator| operator.recorded_document(&before)).await?;
        let imports = standing.environments.iter().flat_map(|named| &named.overrides).count();
        assert_eq!((standing.apps.len(), imports), (2, usize::from(ran.is_empty())), "it stands in for a version that never ran, also where no definition names it");
        Ok(())
    })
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
    deploy(&mut state, &identity(1)?, &Apps::new(), [released(Contents { place: rules(&running), ..version(app, "first")? })])?;
    state.replicas.insert(Address::from(&app.id).child(serve()), placed(2)?);

    let edited = Checkout::of(placing(|rule, on| rule.on(on).replicas(5).memory("1GiB"))?)?;
    let standing = edited.operate("inspect", async |operator| operator.recorded_document(&state)).await?;
    assert_eq!(rules(&standing), rules(&placing(|rule, on| rule.on(on).replicas(2).memory("512MiB"))?), "the edited count and size wait for an apply");
    Ok(())
}

// --- [SAVED_PLANS]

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
        let saved = checkout.saved().await?;
        let servers = || shelf.change(|objects| objects.rows("droplets").count());
        let before = servers();
        let refused = checkout.execute(&saved).await;
        assert!(is_refused(&refused, "machine-pool:builder"), "the plan never said that the server joins the mesh");
        assert_eq!(servers(), before, "nothing is ordered for a plan that is refused");
        Ok(())
    })
}

#[property_test(config = ProptestConfig::with_cases(24))]
fn a_saved_plan_names_a_later_change_and_else_finishes_its_run_wherever_that_stopped_and_repeats_without_a_write(
    #[strategy = pasts()] past: Past,
    #[strategy = any::<[Index; 2]>()] [edit, later]: [Index; 2],
    #[strategy = any::<[Index; 2]>()] ends: [Index; 2],
) {
    checked(async || {
        let checkout = Checkout::left(&past.backend, past.state()?).await?;
        let (saved, before) = (checkout.saved().await?, checkout.state().await?);
        let ends = ends.map(|end| end.index(2 * before.records.len() + 2));
        boxed(|| checkout.refuses_elsewhere(&saved, past.backend.document.clone())).await?;
        boxed(|| checkout.refuses_after(&saved, edit)).await?;
        let edited = Checkout::left(&past.backend, checkout.state().await?).await?;
        boxed(|| edited.releases_a_window_alone()).await?;

        checkout.update(|state| *state = before).await?;
        checkout.interrupt(&saved, ends).await?;
        boxed(|| checkout.finishes_after_another(&saved)).await?;
        boxed(|| checkout.refuses_after(&saved, later)).await
    })?;
}

#[test]
fn a_saved_removal_is_refused_over_a_target_recorded_again_and_holds_through_the_release_of_an_app() -> Outcome {
    let (checkout, target, wiki) = (Checkout::with(&environment("production"))?, "zone:example.com".parse::<Address>()?, compiled(site("wiki", unserved("wiki")))?);
    let ordered = declared(&environment("production").zone(cloudflare::zone("example.com")))?.zone.ok_or("no zone is declared")?;
    let recorded = || (target.clone(), Request::completed(ordered.clone(), bought(object::<Zone>(None, "shop"), ())));
    let reviewing = async || checkout.removal(RemovalSelection::default()).await;
    let applying = async |saved: &Retirement| checkout.operate("destroy", async |operator| saved.apply(operator).await).await;
    let shelf = Arc::new(Shelf::cloudflare(|objects| objects.stock("zones/shop", &json!({ "type": "internal" }))));
    supplied(Arc::clone(&shelf), async || {
        checkout.deploy(1, [recorded(), released(version(&wiki, "first")?)]).await?;
        let outdated = reviewing().await?;
        assert_eq!(outdated.removals.iter().map(|removal| &removal.target).collect::<Vec<_>>(), [&Target::from(target.clone())]);
        checkout.deploy(2, [recorded()]).await?;
        let refused = applying(&outdated).await.err().ok_or("a removal goes on over a zone that somebody recorded again")?;
        let reason = refused.only::<Stale>().map_or_default(|stale| stale.reason.as_str());
        assert!(reason.split_whitespace().any(|word| word == target.to_string()), "{refused}");
        assert_eq!(refused.advice().map(|call| call.to_string()).as_deref(), Some("destroy production"), "the same removal");

        let saved = reviewing().await?;
        let next = released(version(&wiki, "second")?);
        checkout.update(|state| deploy(state, &identity(3)?, &Apps::from([wiki.id.clone()]), [next])).await??;
        let zones = || shelf.change(|objects| objects.rows("zones").count());
        let (before, removed) = (zones(), applying(&saved).await?);
        let left = checkout.state().await?.fingerprint()?;
        let repeated = applying(&saved).await?;
        assert!(!removed.is_partial() && !repeated.is_partial(), "beside a release: {removed}, and once more: {repeated}");
        assert_eq!((before, zones(), checkout.state().await?.fingerprint()?), (1, 0, left), "a finished removal repeats without a write");
        Ok(())
    })
}

// --- [ROLLBACKS]

#[test]
fn a_rollback_opens_ssh_to_its_operators_while_the_state_it_was_planned_on_holds() -> Outcome {
    let (document, app) = guarded()?;
    served(async |shelf| {
        let (checkout, wiki) = (Checkout::of(document)?, release_of(&literal!(Id<App>, "wiki")));
        let opened = || shelf.change(|objects| objects.rows("firewalls").any(|(_, firewall)| firewall["inbound_rules"].as_array().is_some_and(|rules| !rules.is_empty())));
        checkout.apply().await?;
        assert!(opened(), "`apply` opens SSH to the operators");
        checkout.deploy(1, [released(version(&app, "first")?)]).await?;
        checkout.deploy(2, [released(version(&app, "second")?)]).await?;
        let firewalls = shelf.change(|objects| objects.rows("firewalls").map(|(path, _)| path.clone()).collect::<Vec<_>>());
        firewalls.iter().for_each(|firewall| shelf.change(|objects| _ = objects.edit(firewall, &json!({ "inbound_rules": [] }))));

        let planned = checkout.rollback(None).await?;
        let attempted = async || {
            let restored = checkout.operate("rollback", async |operator| operator.plan(&planned, Review::default()).await?.apply().await).await;
            [opened(), restored.is_err_and(|failure| failure.find::<PartialPlan>().is_some())]
        };
        checkout.update(|state| state.place(&wiki, Request::completed((), ()))).await?;
        assert_eq!(attempted().await, [false; 2], "another app was released since");
        checkout.update(|state| drop(state.records.remove(&wiki))).await?;
        assert_eq!(attempted().await, [true; 2], "the server answers no login, also once its firewall is open");
        Ok(())
    })
}

#[test]
fn a_rollback_goes_on_with_the_one_of_an_app_after_a_later_apply_of_another_was_cut_off() -> Outcome {
    let (document, app) = guarded()?;
    served(async |_| {
        let checkout = Checkout::of(document)?;
        let [(address, first), (_, second)] = [released(version(&app, "first")?), released(version(&app, "second")?)];
        let change = VersionChange { from: Some(second.id), to: Some(first.id) };
        checkout.deploy(1, [(address.clone(), first)]).await?;
        checkout.deploy(2, [(address, second)]).await?;
        for (number, holder, restores) in [(3, "app:web", Some(Uuid::from_u128(1))), (4, "app:wiki", None)] {
            let (release, holder) = (DeploymentIdentity { restores, ..identity(number)? }, holder.parse::<Address>()?);
            checkout.update(|state| state.releases.begin(&release, &BTreeSet::from([holder]))).await??;
        }
        assert_eq!(checkout.rollback(None).await?.provenance.apps, BTreeMap::from([(app.id.clone(), change)]));
        Ok(())
    })
}

#[rstest]
#[case::whose_task_ran_last(1, _, 0, "first")]
#[case::before_a_later_task_that_succeeded(1, Action::Update, 0, "second", TASK)]
#[case::before_a_later_task_that_failed(1, _, 1, "second", TASK)]
#[case::of_an_app_that_left_the_definition_after_such_a_task(1, Action::Remove, 0, "second", TASK)]
#[case::and_never_to_one_that_nobody_recorded(9, _, 0, "first", "00000000-0000-0000-0000-000000000009")]
#[tokio::test]
async fn a_rollback_returns_to_a_release(#[case] to: u128, #[case(opt)] next: Option<Action>, #[case] status: u32, #[case] ran: &str, #[case(opt)] refused: Option<&str>) -> Outcome {
    let ((document, app), task) = (guarded()?, TASK.parse::<Address>()?);
    let checkout = Checkout::of(document)?;
    let last_runs = BTreeMap::from([(task.clone(), "first".to_owned())]);
    checkout.deploy(1, [(release_of(&app.id), Request::completed(version(&app, "first")?, Running { last_runs, .. }))]).await?;
    let purpose = Purpose::Release { contents: Fingerprint::of(&ran)?, data: Fingerprint::of(&"data")? };
    let run = TaskRun { purpose, target: None, id: ran.to_owned(), at: Timestamp::UNIX_EPOCH, timeout: None, exit: Some(Exit { status, cause: None }) };
    let record: Record<Infrastructure> = Record { current: Some(Request { receipt: Some(Attempt::Started(run).into()), ..Request::completed((), ()) }), .. };
    let claim = checkout.store.open(&checkout.environment, Scope::everything(), &holder()).await?;
    for task in ["app:wiki/process:migrate".parse()?, task] {
        claim.write(&task, record.clone()).await?;
    }
    claim.release().await?;
    if let Some(action) = next {
        let (address, second) = released(version(&app, "second")?);
        checkout.deploy(2, [(address, Request { action, ..second })]).await?;
    }

    let blocking = checkout.rollback(Some(Uuid::from_u128(to))).await.err().map(|failure| match failure.only() {
        Some(RedeploymentError::UnresolvedEffects(task)) => task.to_string(),
        Some(RedeploymentError::Unknown(release)) => release.to_string(),
        _ => failure.to_string(),
    });
    assert_eq!(blocking.as_deref(), refused, "the task whose effects outlive the release, or the release that is unknown");
    Ok(())
}
