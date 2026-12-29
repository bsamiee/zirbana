use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zirbana::daemon::{COLLECTOR, MONITOR};
use zirbana::environment::Environment;
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::{Collection, ObservationStore, SignalLimit, Telemetry};
use zirbana_docker::Project;
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::outputs::Exposed;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Service, ServiceId, ServiceManager};
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::{Limits, OtlpReceiver, fetch};
use zirbana_telemetry::storage::{Request, Retention, StoreError};
use zirbana_telemetry::{OtlpExporter, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::host::duty::{Duty, SettingsFile};
use crate::host::paths::{EngineHome, Location};
use crate::host::{Run, ownership};
use crate::machines::daemons::{service_prefix, settings_path, write_settings};
use crate::observation::Recorder;
use crate::observation::metrics::{Daemons, Sources, machine_service};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::record::Record;

// --- [MODULES] -------------------------------------------------------------------------

mod journal;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Replacement {
    Missing,
    Unrelated,
    Updated(String),
}

#[derive(Deserialize, Serialize)]
struct Settings {
    backend: Name,
    environment: Name,
    host: Name,
    collection: Collection,
    forwarding: Option<Forwarding>,
    sources: Sources,
}

impl Settings {
    fn local_store(&self) -> Option<&ObservationStore> { self.collection.store.as_ref().filter(|store| store.on.name() == &self.host) }

    fn remote_store(&self) -> Option<&ObservationStore> { self.collection.store.as_ref().filter(|store| store.on.name() != &self.host) }

    fn destinations(&self) -> Result<Option<Destinations>, DeploymentError> {
        let shared = self.remote_store().map(|store| Ok(receiver(&store.endpoint)));
        shared.or_else(|| self.forwarding.as_ref().map(Forwarding::destinations)).transpose()
    }
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Forwarding {
    telemetry: Telemetry,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<VariableName, SecretString>,
}

impl Forwarding {
    fn destinations(&self) -> Result<Destinations, DeploymentError> { super::external(&self.telemetry, |name| self.secrets.get(name)) }
}

pub(crate) struct Collector<'run> {
    pub(crate) operator: &'run Operator<'run>,
    pub(crate) environment: &'run Environment,
    pub(crate) placement: &'run Placement,
    pub(crate) state: &'run Snapshot,
    pub(crate) serving: &'run BTreeMap<&'run Name, &'run DatabaseEndpoint>,
    pub(crate) machine: &'run Id<{ Kind::Machine }>,
}

impl Collector<'_> {
    pub(crate) async fn install(self, manager: &ServiceManager, version: &str, services: &[Service], complete: bool) -> Result<Option<Service>, DeploymentError> {
        let Self { operator, environment, placement, state, serving, machine } = self;
        let Some(collection) = configured(environment) else { return Ok(None) };
        let forwarding = self.forwarding(&collection)?;
        let daemons = self.daemons(manager, services, complete).await?;
        let sources = Sources::placed((operator, environment), placement, state, serving, machine, daemons).await;
        let settings = Settings { backend: operator.document.backend.clone(), environment: environment.id.name().clone(), host: machine.name().clone(), collection, forwarding, sources };
        let revision = write_settings(&manager.machine, &settings_path(&operator.project, COLLECTOR), &serde_json::to_vec(&settings)?).await?;
        unit(&operator.project, version, revision).map(Some)
    }

    fn forwarding(&self, collection: &Collection) -> Result<Option<Forwarding>, DeploymentError> {
        let forwards = collection.store.as_ref().is_none_or(|store| store.on == *self.machine);
        let telemetry = super::settings(self.operator.document, Some(self.environment)).filter(|_| forwards);
        let forwarding = telemetry.map(|telemetry| {
            let secrets = telemetry.headers.values().filter_map(|name| Some((name.clone(), self.operator.held.names.get(name.as_ref())?.clone()))).collect();
            let forwarding = Forwarding { telemetry: telemetry.clone(), secrets };
            forwarding.destinations().map(|_| forwarding)
        });
        forwarding.transpose()
    }

    async fn daemons(&self, manager: &ServiceManager, services: &[Service], complete: bool) -> Result<Daemons, DeploymentError> {
        let prefix = service_prefix(&self.operator.project);
        let listing = join_all(Scope::ALL.into_iter().filter(|_| !complete).map(|scope| manager.installed(&prefix, scope)));
        let (installed, failures): (Vec<_>, Vec<_>) = listing.await.into_iter().partition_result();
        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        let is_kept = |id: &ServiceId| !matches!(id.name.strip_prefix(&prefix), Some(COLLECTOR | MONITOR)) && services.iter().all(|service| service.id.name != id.name);
        let kept = installed.into_iter().flatten().map(|unit| unit.service).filter(is_kept);
        let watched = kept.chain(services.iter().map(|service| service.id.clone())).collect::<BTreeSet<_>>();
        let login = OptionFuture::from(watched.iter().find(|id| id.scope == Scope::User).map(|_| manager.machine.user())).await.transpose()?;
        Ok(Daemons { home: manager.home.clone(), login, services: watched })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONFIGURATION]

pub(crate) const fn requested(environment: &Environment) -> bool {
    environment.collection.is_some() || environment.monitoring.is_some() || !environment.alerts.is_empty() || !environment.receivers.is_empty()
}

pub(crate) fn configured(environment: &Environment) -> Option<Collection> { requested(environment).then(|| environment.collection.clone().unwrap_or_default()) }

pub(crate) fn project(document: &Document, environment: &Environment) -> Project {
    let project = ownership::project(&document.backend, environment.id.name());
    let journal = requested(environment).then(|| journal::labels(&project).into());
    Project { journal, ..project }
}

pub(crate) fn destination(environment: &Environment) -> Option<Destinations> { environment.collection.as_ref()?.store.as_ref().map(|store| receiver(&store.endpoint)) }

fn receiver(endpoint: &Endpoint) -> Destinations {
    let base = Destination { endpoint: endpoint.as_ref().clone(), protocol: None };
    Destinations { base: Some(base), identify_batches: true, ..Destinations::default() }
}

pub(crate) fn path(project: &Project) -> PathBuf { settings_path(project, COLLECTOR).with_file_name("observations.sqlite3") }

pub(crate) fn store(project: &Project) -> TelemetryStore { TelemetryStore::new(&path(project)) }

pub(crate) async fn replace_credentials(machine: &Machine, project: &Project, instances: &BTreeSet<&Name>, record: &Record) -> Result<Replacement, DeploymentError> {
    let path = settings_path(project, COLLECTOR);
    let Some(contents) = machine.read(&path, Privilege::Root).await? else { return Ok(Replacement::Missing) };
    let settings: Settings = zirbana::decoding::read(&contents)?;
    let Some(sources) = settings.sources.replace_credentials(instances, record) else { return Ok(Replacement::Unrelated) };
    Ok(Replacement::Updated(write_settings(machine, &path, &serde_json::to_vec(&Settings { sources, ..settings })?).await?))
}

pub(crate) async fn search<Q: Request>(environment: &Environment, request: &Q) -> Result<Q::Response, DeploymentError> {
    let store =
        environment.collection.as_ref().and_then(|collection| collection.store.as_ref()).ok_or_else(|| StoreError::Query(format!("{} declares no shared observation store", environment.id)))?;
    let answer = fetch(&reqwest::Client::new(), store.endpoint.as_ref(), request, Limits::default()).await;
    answer.map_err(|source| DeploymentError::from(source).during(format!("query {} observations", environment.id)))
}

// --- [INSTALLATION]

pub(crate) async fn persistent_journal(machine: &Machine) -> Result<(), DeploymentError> {
    const FOLDER: &str = "/var/log/journal";
    let commands: [&[&str]; 3] = [&["mkdir", "-p", FOLDER], &["systemd-tmpfiles", "--create", "--prefix", FOLDER], &["journalctl", "--flush"]];
    for command in commands {
        machine.exec(command, &[], Privilege::Root).await?;
    }
    Ok(())
}

pub(crate) fn unit(project: &Project, version: &str, revision: String) -> Result<Service, DeploymentError> {
    let id = ServiceId::new(format!("{}{COLLECTOR}", service_prefix(project)), Scope::System);
    let duty = Duty::Collect(SettingsFile { path: settings_path(project, COLLECTOR), revision });
    Ok(Service { restart: Restart::Always, ..duty.service(id, &EngineHome::System.path(Location::Engine { version }))? })
}

// --- [COLLECTION]

pub(crate) async fn run(run: &Run, path: &Path) -> Result<(), DeploymentError> {
    let settings: Settings = zirbana::decoding::read(&fs_err::tokio::read(path).await?)?;
    let Settings { backend, environment, host, collection, sources, .. } = &settings;
    let (project, identity) = (ownership::project(backend, environment), machine_service(backend, environment, Some(host)));
    let (store, policy) = (store(&project), &collection.retention);
    let retention = [(Signal::Metrics, policy.metrics), (Signal::Logs, policy.logs), (Signal::Traces, policy.traces)];
    let retention = retention.map(|(signal, SignalLimit { age, size, backlog })| (signal, Retention { age: age.into(), bytes: size.map(|size| size.0), backlog: Some(backlog.0) }));
    store.apply_retention(retention, Timestamp::now()).await?;
    store.replicate(&project.name, settings.remote_store().map(|shared| shared.on.name().as_ref()), Timestamp::now()).await?;
    let exporter = settings.destinations()?.map(|destinations| OtlpExporter::new(&destinations, env::vars_os())).transpose()?;
    if exporter.is_none() {
        store.abandon(&project.name, Timestamp::now()).await?;
    }
    let recorder = Recorder { store: &store, destination: exporter.as_ref().map(|_| project.name.as_str()) };
    let receiver = OtlpReceiver::new(store.clone(), Limits::default(), exporter.map(|exporter| (project.name.clone(), exporter)));
    let (stop, lifetime) = (CancellationToken::new(), run.unlimited());
    let intake = stop.clone().drop_guard();
    let shutdown = async move {
        _ = lifetime.interrupted().await;
        drop(intake);
    };
    let receiving = async {
        match settings.local_store() {
            Some(shared) => receiver.serve(TcpListener::bind(shared.listen).await?, shutdown).await?,
            None => receiver.forward(shutdown).await,
        }
        Ok::<_, DeploymentError>(())
    };
    let sampling = sources.measure(&project, &identity, run.parallel, collection.every.into(), recorder, &stop);
    let logs = journal::collect(&project, &identity, &sources.daemons, recorder, policy.logs.age, &stop);
    let (result, (), ()) = tokio::join!(Box::pin(receiving), Box::pin(sampling), Box::pin(logs));
    result
}
