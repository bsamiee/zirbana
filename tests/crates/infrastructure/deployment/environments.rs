use core::iter;
use core::pin::Pin;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use http::StatusCode;
use jiff::Timestamp;
use proptest::array::uniform2;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_oneof};
use proptest::sample::{Index, subsequence};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::resource::Request;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, reply};
use zirbana_deployment::host::Host;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::release::{Contents, RolloutStage};
use zirbana_deployment::state::work::workloads::{Artifacts, Attempt};
use zirbana_deployment::state::work::{Receipt, Work};
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity, Snapshot};
use zirbana_placement_tests::{Backend, backends};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::sha256;
use zirbana_rollouts::rollout;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Files, Holder, Partition, Scope, StateFailure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Step {
    Apply { chosen: Vec<Name>, changed: Vec<Name>, unfinished: Vec<Name> },
    Repair,
    Return(Index),
}

#[derive(Debug, Clone)]
pub(crate) struct Past {
    pub backend: Backend,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone)]
struct Release {
    identity: DeploymentIdentity,
    covered: Vec<Name>,
    moved: Vec<Name>,
}

impl Release {
    fn holders(&self) -> BTreeSet<Address> {
        match self.covered.as_slice() {
            [] => BTreeSet::from([Segment::Release.into()]),
            chosen => chosen.iter().map(|app| Segment::App(app.clone()).into()).collect(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Recorded {
    pub state: Snapshot,
    pub releases: Vec<(DeploymentIdentity, BTreeMap<Name, Uuid>)>,
    running: BTreeMap<Name, Uuid>,
    last: Option<Release>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn pasts() -> impl Strategy<Value = Past> {
    backends().prop_flat_map(|backend| {
        let apps = backend.document.apps.iter().map(|app| app.id.name().clone()).collect::<Vec<_>>();
        let some = subsequence(apps.clone(), 0..=apps.len());
        let apply = (uniform2(some.clone()), prop_oneof![Just(Vec::new()), some]).prop_map(|([chosen, changed], unfinished)| Step::Apply { chosen, changed, unfinished }).boxed();
        let step = prop_oneof![3 => apply.clone(), 1 => Just(Step::Repair), 1 => any::<Index>().prop_map(Step::Return)];
        let [interrupted, replaced] = [apps.first(), apps.last()].map(|app| app.cloned().into_iter().collect::<Vec<_>>());
        let replacement = vec![
            Step::Apply { chosen: Vec::new(), changed: Vec::new(), unfinished: interrupted },
            Step::Apply { chosen: replaced.clone(), changed: replaced.clone(), unfinished: replaced.clone() },
            Step::Apply { chosen: replaced, changed: Vec::new(), unfinished: Vec::new() },
        ];
        let steps = prop_oneof![7 => (apply, vec(step, 0..5)).prop_map(|(first, later)| iter::once(first).chain(later).collect()), 1 => Just(replacement)];
        (Just(backend), steps).prop_map(|(backend, steps)| Past { backend, steps })
    })
}

impl Past {
    pub(crate) fn recorded(&self) -> Result<Recorded, StateFailure> { self.steps.iter().try_fold(Recorded::default(), |held, step| held.after(&self.backend, step)) }
}

impl Recorded {
    pub(crate) fn committed(&self) -> Option<(DeploymentIdentity, BTreeSet<Address>)> {
        let last = self.last.as_ref()?;
        let (identity, _) = self.releases.last()?;
        (identity == &last.identity).then(|| (identity.clone(), last.holders()))
    }

    pub(crate) fn after(self, backend: &Backend, step: &Step) -> Result<Self, StateFailure> {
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
            Step::Repair => match self.last.clone() {
                Some(last) => self.released(backend, last, &[]),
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
        let holders = release.holders();
        self.state.declared = covered.is_empty().then(|| Box::new(backend.environment.clone())).or_else(|| self.state.declared.take());
        self.state.releases.begin(identity, &holders)?;
        for app in backend.document.apps.iter().filter(|app| moved.contains(app.id.name())) {
            let (name, owner) = (app.id.name(), Address::from(&app.id));
            let is_finished = !unfinished.contains(name);
            let mut request = |address: Address, work: Work, receipt: Receipt| {
                let record = self.state.records.entry(address.clone()).or_default();
                if record.open().is_some_and(|request| request.work != work) {
                    record.reject("superseded by the next generated release".to_owned());
                }
                let id = record.intend(&address, Action::Update, work, Some(receipt), Some(identity.revision.id)).map_err(|error| StateFailure::conflict(&address, error.to_string()))?;
                if is_finished {
                    record.complete(Outputs::default());
                }
                Ok::<_, StateFailure>(id)
            };
            let stored = app.resources.iter().filter(|(_, held)| !matches!(held, Request::Process(_))).map(|(key, held)| held.address(&app.id, key));
            let work = Work::from(Artifacts::Checkout(Some(identity.revision.id.to_string())));
            stored.chain([owner.child(Segment::Process(literal!(Name, "web")))]).try_for_each(|address| request(address, work.clone(), Attempt::Due(owner.clone()).into()).map(drop))?;
            if is_finished {
                self.running.insert(name.clone(), request(owner.child(Segment::Release), contents(app, identity.fingerprint).into(), stage().into())?);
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

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [REGISTRIES]

#[derive(Debug)]
pub(crate) struct WithImage<Supplier>(pub Supplier);

#[async_trait]
impl<Supplier: Cloud> Cloud for WithImage<Supplier> {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        match request.uri().path() {
            "/v2/" => reply(StatusCode::OK, "{}"),
            path if path.contains("/manifests/") => reply(StatusCode::OK, image_index()),
            _ => self.0.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

fn image_index() -> String {
    let (platform, digest) = (json!({ "architecture": "amd64", "os": "linux" }), format!("sha256:{}", "0".repeat(64)));
    let manifest = json!({ "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": digest, "size": 2, "platform": platform });
    json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [manifest] }).to_string()
}

pub(crate) fn served_image(name: &str) -> String { format!("registry.example.net/{name}@{}", sha256(image_index().as_bytes())) }

// --- [CHECKOUTS]

pub(crate) struct Checkout {
    pub document: Document,
    pub environment: Name,
    pub host: Host,
    pub store: ClaimStore,
    home: Arc<TempDir>,
}

impl Checkout {
    pub(crate) fn of(document: Document) -> io::Result<Self> { Self::within(document, Arc::new(TempDir::new_in("/tmp")?)) }

    pub(crate) fn beside(&self, document: Document) -> io::Result<Self> { Self::within(document, Arc::clone(&self.home)) }

    fn within(document: Document, home: Arc<TempDir>) -> io::Result<Self> {
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Store)), &document.backend, None);
        Ok(Self { document, environment: literal!(Name, "production"), host: host(home.path())?, store, home })
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, StateFailure> { self.store.read(&self.environment).await }

    pub(crate) async fn published(&self) -> Result<Option<Value>, StateFailure> {
        let store = Arc::new(Files::new(EngineHome::User(self.home.path()).path(Location::Store)));
        let exchange = Partition { store, root: object_store::path::Path::from(".exchange"), key: None, .. };
        exchange.document::<Value>(&format!("{}/{}", self.document.backend, self.environment)).read().await
    }

    pub(crate) fn update<T>(&self, change: impl FnOnce(&mut Snapshot) -> T) -> Pin<Box<impl Future<Output = Result<T, StateFailure>>>> {
        Box::pin(async move {
            let claim = self.store.open(&self.environment, Scope::everything(), &holder()).await?;
            let changed = claim.update(|state| Ok::<_, StateFailure>(change(state))).await;
            claim.release().await.and(changed)
        })
    }
}

pub(crate) fn host(home: &Path) -> io::Result<Host> { Ok(Host::new(home.to_owned(), home.to_owned(), Engine::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))?)) }

pub(crate) fn contents(app: &App, identity: Fingerprint) -> Contents {
    Contents { app: app.clone(), repository: None, place: Vec::new(), overrides: Vec::new(), routes: Vec::new(), schemas: Vec::new(), identity, credentials: BTreeSet::new(), imports: BTreeMap::new() }
}

pub(crate) fn stage() -> RolloutStage { RolloutStage { rollout: None, strategy: rollout::Strategy::default(), images: BTreeMap::new(), inputs: None, parts: BTreeMap::new(), .. } }

pub(crate) fn holder() -> Holder {
    Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana 1.0.0".to_owned(), command: "apply production".to_owned(), started: Timestamp::UNIX_EPOCH }
}

pub(crate) fn runtime() -> io::Result<Runtime> { Builder::new_current_thread().enable_all().build() }
