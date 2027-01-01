use core::fmt::Display;
use core::pin::Pin;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::nebts;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Identity, ObjectReference, Resource};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, reply};
use zirbana_certificates::{Authority, Domain, SubjectName};
use zirbana_declarations::{Backend, backend};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::report::Plan;
use zirbana_deployment::plan::{Review, drift};
use zirbana_deployment::releases::Applied;
use zirbana_deployment::retirement::{self, Retirement};
use zirbana_deployment::state::availability::Confirmation;
use zirbana_deployment::state::release::Contents;
use zirbana_deployment::state::work::certificates::{CertificateRequest, IssuedCertificate, Issuer, KeyMaterial};
use zirbana_deployment::state::work::lifecycle::{MachineLoss, MachineOperation, MachineStage};
use zirbana_deployment::state::work::{Infrastructure, Supplied, Work};
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity, Snapshot};
use zirbana_deployment::{Context, DeploymentError, FailureClass, Operator, RemovalSelection};
use zirbana_project_tests::document;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request, State};
use zirbana_provisioning::resources;
use zirbana_registry::sha256;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Claim, Files, Holder, Partition, Scope, StateFailure};

use crate::supplied;
use crate::suppliers::suppliers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(7);

// --- [TYPES] ---------------------------------------------------------------------------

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

pub(crate) struct Checkout {
    pub document: Document,
    pub environment: Name,
    pub host: Host,
    pub store: ClaimStore,
    home: Arc<TempDir>,
    run: Run,
}

impl Checkout {
    pub(crate) fn declaring(backend: &Backend) -> Outcome<Self> { Ok(Self::of(document(backend)?)?) }
    pub(crate) fn of(document: Document) -> io::Result<Self> { Self::within(document, Arc::new(TempDir::new_in("/tmp")?)) }
    pub(crate) fn beside(&self, document: Document) -> io::Result<Self> { Self::within(document, Arc::clone(&self.home)) }
    pub(crate) fn with(environment: &zirbana_declarations::Environment) -> Outcome<Self> { Ok(Self::of(tools(environment)?)?) }
    pub(crate) fn next(&self, environment: &zirbana_declarations::Environment) -> Outcome<Self> { Ok(self.beside(tools(environment)?)?) }

    pub(crate) fn with_suppliers(backend: &Backend, run: impl AsyncFnOnce(Self) -> Outcome) -> Outcome { supplied(suppliers(|_| ()), async || run(Self::declaring(backend)?).await) }

    pub(crate) async fn holding(document: Document, change: impl FnOnce(&mut Snapshot) -> Outcome) -> Outcome<Self> {
        let checkout = Self::of(document)?;
        checkout.update(change).await??;
        Ok(checkout)
    }

    fn within(document: Document, home: Arc<TempDir>) -> io::Result<Self> {
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Store)), &document.backend, None);
        let host = host(home.path())?;
        let run = Run::new("plan");
        Ok(Self { document, environment: literal!(Name, "production"), host, store, home, run })
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, StateFailure> { self.store.read(&self.environment).await }

    pub(crate) async fn published(&self) -> Result<Option<Value>, StateFailure> {
        self.partition([".exchange"]).document::<Value>(&format!("{}/{}", self.document.backend, self.environment)).read().await
    }

    fn partition<'part>(&self, path: impl IntoIterator<Item = &'part str>) -> Partition {
        let store = Arc::new(Files::new(EngineHome::User(self.home.path()).path(Location::Store)));
        Partition { store, root: path.into_iter().collect(), .. }
    }

    pub(crate) fn operator(&self) -> Result<Operator<'_>, DeploymentError> { Context::new(&self.run, &self.host, &self.document).operator(&self.environment) }

    pub(crate) async fn preview(&self, preview: &Name) -> Result<Claim<Address, Snapshot>, StateFailure> {
        self.partition([self.document.backend.as_ref(), ".previews", preview.as_ref()]).claim(Scope::everything(), &holder()).await
    }

    pub(crate) async fn operate<T>(&self, command: &'static str, work: impl AsyncFnOnce(&Operator<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let run = Run::new(command);
        let operator = Context::new(&run, &self.host, &self.document).operator(&self.environment)?;
        boxed(|| work(&operator)).await
    }

    pub(crate) async fn planned(&self, apps: &Apps) -> Result<Plan, DeploymentError> {
        self.operate("plan", async |operator| Ok(operator.plan(&operator.intended(apps).await?, Review::default()).await?.plan)).await
    }

    pub(crate) fn local(&self) -> Result<Plan, DeploymentError> {
        let socket = format!("unix://{}", self.host.home.join("docker.sock").display());
        let planning = async {
            let run = Run::new("plan");
            Context::new(&run, &self.host, &self.document).plan_checkout().await
        };
        temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(socket))], || runtime()?.block_on(Box::pin(planning)))
    }

    pub(crate) async fn step(&self, address: &str) -> Outcome<Change<Infrastructure>> {
        let (plan, address) = (self.inspect().await?, address.parse::<Address>()?);
        let step = plan.changes.as_ref().and_then(|changes| changes.find(&address)).cloned();
        Ok(step.ok_or_else(|| plan.to_string())?)
    }

    pub(crate) async fn inspect(&self) -> Result<Plan, DeploymentError> { self.planned(&Apps::new()).await }
    pub(crate) async fn drift(&self) -> Result<drift::Report, DeploymentError> { self.operate("drift", async |operator| operator.drift().await).await }
    pub(crate) async fn apply(&self) -> Result<Applied, DeploymentError> { self.operate("apply", async |operator| operator.apply(&Apps::new()).await).await }
    pub(crate) async fn converge(&self) -> Result<(), DeploymentError> { DeploymentError::all(self.apply().await?.outcome.into_errors()) }
    pub(crate) async fn removal(&self, selection: RemovalSelection) -> Result<Retirement, DeploymentError> { self.operate("destroy", async |operator| operator.retirement(selection).await).await }

    pub(crate) async fn remove(&self, selection: RemovalSelection) -> Result<retirement::Applied, DeploymentError> {
        self.operate("destroy", async |operator| operator.retirement(selection).await?.apply(operator).await).await
    }

    pub(crate) async fn place(&self, address: &str, request: Request<Infrastructure>) -> Outcome {
        let address = address.parse::<Address>()?;
        Ok(self.update(|state| state.place(&address, request)).await?)
    }

    pub(crate) fn update<T>(&self, change: impl FnOnce(&mut Snapshot) -> T) -> Pin<Box<impl Future<Output = Result<T, StateFailure>>>> {
        Box::pin(async move {
            let claim = self.store.open(&self.environment, Scope::everything(), &holder()).await?;
            let changed = claim.update(change).await;
            claim.release().await.and(changed)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RUNS]

pub(crate) fn is_refused<T>(answer: &Result<T, DeploymentError>, name: impl Display) -> bool {
    matches!(answer, Err(failure) if failure.class() == FailureClass::Refused && failure.to_string().starts_with(&format!("`{name}`: ")))
}

pub(crate) fn runtime() -> io::Result<Runtime> { Builder::new_current_thread().enable_all().build() }
pub(crate) fn boxed<F: Future>(making: impl FnOnce() -> F) -> Pin<Box<F>> { Box::pin(making()) }

// --- [REGISTRIES]

pub(crate) fn unserved(name: &str) -> String { format!("127.0.0.1:1/{name}@sha256:{}", "0".repeat(64)) }
pub(crate) fn served_image(name: &str) -> String { format!("registry.example.net/{name}@{}", sha256(image_index().as_bytes())) }

fn image_index() -> String {
    let (platform, digest) = (json!({ "architecture": "amd64", "os": "linux" }), format!("sha256:{}", "0".repeat(64)));
    let manifest = json!({ "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": digest, "size": 2, "platform": platform });
    json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [manifest] }).to_string()
}

// --- [CHECKOUTS]

fn tools(environment: &zirbana_declarations::Environment) -> Outcome<Document> { Ok(document(&backend("tools").environments(environment))?) }
pub(crate) fn declared(environment: &zirbana_declarations::Environment) -> Outcome<Environment> { Ok(tools(environment)?.environments.pop().ok_or("no environment is declared")?) }

pub(crate) fn naming(data: &[&str]) -> Result<RemovalSelection, InvalidValue> { Ok(RemovalSelection::Obsolete { delete: data.iter().map(|address| address.parse()).collect::<Result<_, _>>()? }) }
pub(crate) fn host(home: &Path) -> io::Result<Host> { Ok(Host::new(home.to_owned(), home.to_owned(), Engine::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))?)) }

pub(crate) fn holder() -> Holder {
    Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana 1.0.0".to_owned(), command: "apply production".to_owned(), started: Timestamp::UNIX_EPOCH }
}

// --- [RECORDS]

pub(crate) fn object<T: Resource>(account: Option<&str>, id: &str) -> ObjectReference {
    let identity = Identity { id: id.to_owned(), immutable: id.to_owned() };
    ObjectReference { account: account.map(str::to_owned), ..ObjectReference::new::<T>(identity, Some(OWNER)) }
}

pub(crate) const fn bought<Details>(object: ObjectReference, details: Details) -> Supplied<Details> { Supplied { object, origin: Origin::Create, details } }

pub(crate) fn standing<K: resources::Resource<Infrastructure>>(outputs: K::Outputs) -> Request<Infrastructure> {
    let bare = Request::completed((), ());
    Request { id: OWNER, state: State::Completed { at: bare.at, outputs: Outputs::of::<K>(outputs) }, ..bare }
}

pub(crate) fn request(action: Action, work: impl Into<Work>) -> Request<Infrastructure> { Request::new(action, work) }

pub(crate) fn settled(work: impl Into<Work>) -> Request<Infrastructure> {
    let request = request(Action::Update, work);
    Request { state: State::Completed { at: request.at, outputs: Outputs::default() }, ..request }
}

pub(crate) fn certified(name: &str) -> Outcome<Record<Infrastructure>> {
    let (at, names) = (Timestamp::now(), nebts![name.parse::<SubjectName>()?]);
    let validity = at..=at + SignedDuration::from_hours(90 * 24);
    let certificate = Authority::new("ca", nebts![zirbana_certificates::Scope::from("example.com".parse::<Domain>()?)], &validity)?.issue(&names, &validity)?;
    let work = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
    let issued = IssuedCertificate { names, fingerprint: certificate.fingerprint(), expires: *certificate.validity.end() };
    let outputs = Outputs::confidential::<CertificateRequest>(issued, KeyMaterial::Issued(certificate));
    Ok(Record { current: Some(Request { state: State::Completed { at, outputs }, ..request(Action::Create, work) }), .. })
}

pub(crate) fn lost(stage: MachineStage) -> Request<Infrastructure> {
    let confirmation = Confirmation::Supplier { reason: "terminated".to_owned() };
    Request::open(MachineOperation::from(MachineLoss { since: Timestamp::UNIX_EPOCH, confirmation, abandons: None, resumes: None }), stage)
}

// --- [RELEASES]

pub(crate) fn identity(number: u32) -> Result<DeploymentIdentity, serde_json::Error> {
    let revision = Revision { at: Timestamp::UNIX_EPOCH + SignedDuration::from_secs(number.into()), id: Uuid::from_u128(number.into()) };
    Ok(DeploymentIdentity { revision, fingerprint: Fingerprint::of(&number)?, source: None, restores: None, .. })
}

pub(crate) fn deploy(
    state: &mut Snapshot,
    release: &DeploymentIdentity,
    covers: &Apps,
    requests: impl IntoIterator<Item = (Address, Request<Infrastructure>)>,
) -> Result<Option<DeploymentIdentity>, StateFailure> {
    let holders = if covers.is_empty() { BTreeSet::from([Segment::Release.into()]) } else { covers.iter().map(Address::from).collect() };
    let requests = requests.into_iter().collect::<Vec<_>>();
    let is_over = requests.iter().all(|(_, request)| !request.is_open());
    state.releases.begin(release, &holders)?;
    requests.into_iter().for_each(|(address, request)| state.place(&address, Request { release: Some(release.revision.id), ..request }));
    is_over.then(|| state.commit_release(&holders)).transpose()
}

pub(crate) fn contents(app: &App, identity: Fingerprint) -> Contents { Contents { app: app.clone(), identity, .. } }
