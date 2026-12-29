use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::net::TcpListener;
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;
use zirbana::daemon::{COLLECTOR, MONITOR};
use zirbana::environment::Environment;
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::{Collection, SignalLimit, Telemetry};
use zirbana_docker::Project;
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::Exposed;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_service_manager::{Service, ServiceId};
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::{Limits, OtlpReceiver};
use zirbana_telemetry::storage::{Query, QueryKind, QueryResult, Retention, StoreError};
use zirbana_telemetry::{OtlpExporter, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{manager, service_prefix};
use crate::metrics::{HostSources, machine_service};
use crate::operator::Operator;
use crate::ownership;
use crate::record::Record;
use crate::state::Snapshot;
use crate::worker::{Duty, VARIABLE, settings_path, settings_revision, write_settings};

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
    hosted: Option<Hosted>,
    sources: HostSources,
    journal: Vec<String>,
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Hosted {
    telemetry: Telemetry,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<VariableName, SecretString>,
}

impl Hosted {
    fn destinations(&self) -> Result<Destinations, DeploymentError> { super::resolve(&self.telemetry, |name| self.secrets.get(name).map(|value| value.expose_secret().to_owned())) }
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
    let updated = serde_json::to_vec(&Settings { sources, ..settings })?;
    let replacing = (updated != contents).then(|| write_settings(machine, &path, &updated));
    let revision = OptionFuture::from(replacing).await.transpose()?.unwrap_or_else(|| settings_revision(&contents));
    Ok(Replacement::Updated(revision))
}

pub(crate) async fn search(environment: &Environment, kind: QueryKind, query: &Query) -> Result<QueryResult, DeploymentError> {
    let store =
        environment.collection.as_ref().and_then(|collection| collection.store.as_ref()).ok_or_else(|| StoreError::Query(format!("{} declares no shared observation store", environment.id)))?;
    kind.fetch(&reqwest::Client::new(), store.endpoint.as_ref(), query, Limits::default())
        .await
        .map_err(|source| DeploymentError::from(source).during(format!("query {} observations", environment.id)))
}

// --- [INSTALLATION]

pub(crate) async fn persistent_journal(machine: &Machine) -> Result<(), DeploymentError> {
    let folder = "/var/log/journal";
    machine.exec(["mkdir", "-p", folder], &[], Privilege::Root).await?;
    machine.exec(["systemd-tmpfiles", "--create", "--prefix", folder], &[], Privilege::Root).await?;
    machine.exec(["journalctl", "--flush"], &[], Privilege::Root).await?;
    Ok(())
}

pub(crate) fn unit(project: &Project, version: &str, revision: String) -> Result<Service, DeploymentError> {
    let work = Duty::Collect { path: settings_path(project, COLLECTOR), revision };
    Ok(Service {
        id: ServiceId::new(format!("{}{COLLECTOR}", service_prefix(project)), Scope::System),
        program: EngineHome::System.path(Location::Engine { version }).display().to_string(),
        arguments: Duty::command(),
        environment: [(VARIABLE.to_owned(), serde_json::to_string(&work)?)].into(),
        start: Start::Boot,
        restart: Restart::Always,
        ..
    })
}

pub(crate) async fn install(
    (operator, environment, placement, snapshot, serving): (&Operator<'_>, &Environment, &Placement, &Snapshot, &BTreeMap<&Name, &HostedEndpoint>),
    (host, machine, home, version): (&Id<{ Kind::Machine }>, &Machine, &Path, &str),
    (services, complete): (&[Service], bool),
    parallel: NonZero<usize>,
) -> Result<Option<Service>, DeploymentError> {
    let Some(collection) = configured(environment) else { return Ok(None) };
    let listens = collection.store.as_ref().is_some_and(|store| store.on == *host);
    let hosted = super::settings(operator.document, Some(environment))
        .filter(|_| listens || collection.store.is_none())
        .map(|stated| {
            let secrets = stated.headers.values().filter_map(|name| Some((name.clone(), operator.held.names.get(name.as_ref())?.clone()))).collect();
            let configured = Hosted { telemetry: stated.clone(), secrets };
            configured.destinations()?;
            Ok::<_, DeploymentError>(configured)
        })
        .transpose()?;
    let scrape_host = collection.store.as_ref().map(|collector| &collector.on).or_else(|| crate::monitoring::machines(environment).next());
    let prefix = service_prefix(&operator.project);
    let path = settings_path(&operator.project, COLLECTOR);
    let installed = (!complete).then(async || {
        let supervisor = manager(machine.clone(), home);
        let units = Scope::ALL.map(|scope| supervisor.installed(&prefix, scope));
        let (found, failures): (Vec<_>, Vec<_>) = futures::future::join_all(units).await.into_iter().partition_result();
        DeploymentError::all(failures.into_iter().map(DeploymentError::from)).map(|()| found)
    });
    let installed = OptionFuture::from(installed).await.transpose()?.unwrap_or_default();
    let retained = installed
        .into_iter()
        .flatten()
        .map(|unit| unit.service)
        .filter(|id| !matches!(id.name.strip_prefix(&prefix), Some(COLLECTOR | MONITOR)) && services.iter().all(|current| current.id.name != id.name));
    let daemons = retained.chain(services.iter().map(|service| service.id.clone())).collect::<BTreeSet<_>>();
    let user = OptionFuture::from(daemons.iter().any(|service| service.scope == Scope::User).then(|| machine.user())).await.transpose()?;
    let journal = journal::services(machine, &prefix, &daemons).await?;
    let sources = HostSources::placed(operator, placement, (snapshot, serving), host, daemons, (home, scrape_host, parallel, user)).await;
    let settings = Settings { backend: operator.document.backend.clone(), environment: environment.id.name().clone(), host: host.name().clone(), collection, hosted, sources, journal };
    let revision = write_settings(machine, &path, &serde_json::to_vec(&settings)?).await?;
    unit(&operator.project, version, revision).map(Some)
}

// --- [COLLECTION]

pub(crate) async fn run(run: &Run, path: &Path) -> Result<(), DeploymentError> {
    let Settings { backend, environment, host, collection, hosted, sources, journal } = zirbana::decoding::read(&fs_err::tokio::read(path).await?)?;
    let project = ownership::project(&backend, &environment);
    let store = store(&project);
    let policy = &collection.retention;
    let retention = [(Signal::Metrics, policy.metrics), (Signal::Logs, policy.logs), (Signal::Traces, policy.traces)];
    let retention = retention.map(|(signal, SignalLimit { age, size, backlog })| (signal, Retention { age: age.into(), bytes: size.map(|size| size.0), backlog: Some(backlog.0) }));
    store.apply_retention(retention, Timestamp::now()).await?;
    let replica = collection.store.as_ref().filter(|collector| collector.on.name() != &host);
    store.replicate(&project.name, replica.map(|collector| collector.on.name().as_ref()), Timestamp::now()).await?;
    let options = match (replica, hosted) {
        (Some(collector), _) => Some(receiver(&collector.endpoint)),
        (None, Some(hosted)) => Some(hosted.destinations()?),
        (None, None) => {
            store.abandon(&project.name, Timestamp::now()).await?;
            None
        }
    };
    let exporter = options.map(|options| OtlpExporter::new(&options, std::env::vars_os())).transpose()?;
    let destination = exporter.as_ref().map(|_| project.name.as_str());
    let receiver = OtlpReceiver::new(store.clone(), Limits::default(), exporter.map(|exporter| (project.name.clone(), exporter)));
    let address = collection.store.filter(|collector| collector.on.name() == &host).map(|collector| collector.listen);
    let identity = machine_service(&backend, &environment, Some(&host));
    let stop = CancellationToken::new();
    let sampling = measure((&project, &identity, &sources), run.parallel, collection.every.into(), &store, destination.as_slice(), &stop);
    let logs = journal::collect(&project, &identity, &store, (destination.as_slice(), &journal, policy.logs.age), &stop);
    let lifetime = run.unlimited();
    let intake = stop.clone().drop_guard();
    let shutdown = async move {
        _ = lifetime.interrupted().await;
        drop(intake);
    };
    let receiving = async {
        match address {
            Some(address) => receiver.serve(TcpListener::bind(address).await?, shutdown).await?,
            None => receiver.forward(shutdown).await,
        }
        Ok::<_, DeploymentError>(())
    };
    let (result, (), ()) = tokio::join!(Box::pin(receiving), Box::pin(sampling), Box::pin(logs));
    result
}

async fn measure(
    (project, identity, sources): (&Project, &ServiceIdentity, &HostSources),
    parallel: NonZero<usize>,
    period: core::time::Duration,
    store: &TelemetryStore,
    destinations: &[&str],
    stop: &CancellationToken,
) {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let ticks = stream::poll_fn(|context| clock.poll_tick(context).map(Some));
    ticks
        .take_until(stop.cancelled())
        .for_each(async |_| {
            if let Err(error) = sources.collect(project, identity, (parallel, Instant::now() + period), store, destinations, stop).await {
                tracing::warn!(error = %Report::new(error), "Could not retain telemetry sample");
            }
        })
        .await;
}
