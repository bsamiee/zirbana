use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};

use futures::{StreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::net::TcpListener;
use tokio::time::{Instant, MissedTickBehavior, interval};
use zirbana::daemon::COLLECTOR;
use zirbana::environment::Environment;
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::{Collection, SignalLimit, Telemetry};
use zirbana_docker::{Label, Project};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::Exposed;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_service_manager::{Service, ServiceId};
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::{Limits, OtlpReceiver};
use zirbana_telemetry::storage::{Query, QueryKind, QueryResult, Retention, StoreError};
use zirbana_telemetry::{Batch, OtlpExporter, ServiceIdentity, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::service_prefix;
use crate::metrics::{HostSources, machine_service};
use crate::operator::Operator;
use crate::ownership::{self, WorkloadLabel};
use crate::record::Record;
use crate::state::Snapshot;
use crate::worker::{Duty, VARIABLE, settings_path, write_settings};

mod journal;

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn requested(environment: &Environment) -> bool {
    environment.collection.is_some() || environment.monitoring.is_some() || !environment.alerts.is_empty() || !environment.receivers.is_empty()
}

pub(crate) fn configured(environment: &Environment) -> Option<Collection> { requested(environment).then(|| environment.collection.clone().unwrap_or_default()) }

pub(crate) fn project(document: &Document, environment: &Environment) -> Project {
    let project = ownership::project(&document.backend, environment.id.name());
    let namespace = &project.namespace;
    let journal = requested(environment).then(|| [namespace.key(Label::Name), namespace.key(WorkloadLabel::Application), namespace.key(WorkloadLabel::Release)].into());
    Project { journal, ..project }
}

pub(crate) fn destination(environment: &Environment) -> Option<Destinations> { environment.collection.as_ref()?.store.as_ref().map(|store| receiver(&store.endpoint)) }

fn receiver(endpoint: &Endpoint) -> Destinations {
    let base = Destination { endpoint: endpoint.as_ref().clone(), protocol: None };
    Destinations { base: Some(base), identify_batches: true, ..Destinations::default() }
}

pub(crate) fn path(project: &Project) -> PathBuf { settings_path(project, COLLECTOR).with_file_name("observations.sqlite3") }

pub(crate) fn store(project: &Project) -> TelemetryStore { TelemetryStore::new(&path(project)) }

pub(crate) async fn replace_credentials(machine: &Machine, project: &Project, instances: &BTreeSet<&Name>, record: &Record) -> Result<Option<String>, DeploymentError> {
    let path = settings_path(project, COLLECTOR);
    let Some(contents) = machine.read(&path, Privilege::Root).await? else { return Ok(None) };
    let mut settings: Settings = zirbana::decoding::read(&contents)?;
    let replacing = settings.sources.replace_credentials(instances, record).then(async || write_settings(machine, &path, &serde_json::to_vec(&settings)?).await);
    OptionFuture::from(replacing).await.transpose()
}

pub(crate) async fn search(environment: &Environment, kind: QueryKind, query: &Query) -> Result<QueryResult, DeploymentError> {
    let store =
        environment.collection.as_ref().and_then(|collection| collection.store.as_ref()).ok_or_else(|| StoreError::Query(format!("{} declares no shared observation store", environment.id)))?;
    kind.fetch(&reqwest::Client::new(), store.endpoint.as_ref(), query, Limits::default())
        .await
        .map_err(|source| DeploymentError::from(source).during(format!("query {} observations", environment.id)))
}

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
    services: &[Service],
    parallel: NonZero<usize>,
) -> Result<Option<Service>, DeploymentError> {
    let Some(collection) = configured(environment) else { return Ok(None) };
    let listens = collection.store.as_ref().is_some_and(|store| store.on == *host);
    let hosted = super::settings(operator.document, Some(environment))
        .filter(|_| listens || collection.store.is_none())
        .map(|stated| {
            let secrets = stated.headers.values().filter_map(|name| Some((name.clone(), operator.held.names.get(name.as_ref())?.clone()))).collect::<BTreeMap<_, _>>();
            super::resolve(stated, |name| secrets.get(name).map(|value| value.expose_secret().to_owned()))?;
            Ok::<_, DeploymentError>(Hosted { telemetry: stated.clone(), secrets })
        })
        .transpose()?;
    let scrape_host = collection.store.as_ref().map(|collector| &collector.on).or_else(|| crate::monitoring::machines(environment).next());
    let user = OptionFuture::from(services.iter().any(|service| service.id.scope == Scope::User).then(|| machine.user())).await.transpose()?;
    let sources = HostSources::placed(operator, placement, (snapshot, serving), host, services, (home, scrape_host, parallel, user)).await;
    let journal = journal::services(machine, &operator.project, services).await?;
    let settings = Settings { backend: operator.document.backend.clone(), environment: environment.id.name().clone(), host: host.name().clone(), collection, hosted, sources, journal };
    let revision = write_settings(machine, &settings_path(&operator.project, COLLECTOR), &serde_json::to_vec(&settings)?).await?;
    unit(&operator.project, version, revision).map(Some)
}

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
    if replica.is_none() && hosted.is_none() {
        store.abandon(&project.name, Timestamp::now()).await?;
    }
    let options = match replica {
        Some(collector) => Some(receiver(&collector.endpoint)),
        _ => hosted.map(|Hosted { telemetry, secrets }| super::resolve(&telemetry, |name| secrets.get(name).map(|value| value.expose_secret().to_owned()))).transpose()?,
    };
    let exporter = options.map(|options| OtlpExporter::new(&options, std::env::vars_os())).transpose()?;
    let destination = exporter.as_ref().map(|_| project.name.as_str());
    let receiver = OtlpReceiver::new(store.clone(), Limits::default(), exporter.map(|exporter| (project.name.clone(), exporter)));
    let address = collection.store.filter(|collector| collector.on.name() == &host).map(|collector| collector.listen);
    let receiving = Box::pin(async {
        match address {
            Some(address) => {
                let lifetime = run.clone();
                receiver
                    .serve(TcpListener::bind(address).await?, async move {
                        _ = lifetime.interrupted().await;
                    })
                    .await?;
            }
            None => receiver.forward().await,
        }
        Ok::<_, DeploymentError>(())
    });
    let identity = machine_service(&backend, &environment, Some(&host));
    let lifetime = run.unlimited();
    let sampling = Box::pin(measure((&project, &identity, &sources), &lifetime, collection.every.into(), &store, destination.as_slice()));
    let logs = Box::pin(journal::collect(&project, &identity, &store, (destination.as_slice(), &journal, policy.logs.age)));
    run.held(async || {
        tokio::select! {
            result = receiving => result,
            () = sampling => Ok(()),
            () = logs => Ok(()),
        }
    })
    .await
}

async fn measure((project, identity, sources): (&Project, &ServiceIdentity, &HostSources), run: &Run, period: core::time::Duration, store: &TelemetryStore, destinations: &[&str]) {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut ticks = pin!(stream::poll_fn(|context| clock.poll_tick(context).map(Some)).take_until(run.interrupted()));
    while ticks.next().await.is_some() {
        if let Err(error) = sources.collect(project, identity, run.parallel, Instant::now() + period, store, destinations).await {
            tracing::warn!(error = %Report::new(error), "Could not retain telemetry sample");
        }
    }
}

async fn sample(store: &TelemetryStore, batch: &Batch, received: Timestamp, destinations: &[&str]) {
    if let Err(error) = store.record(batch, received, None, destinations).await {
        tracing::warn!(signal = %batch.signal(), %received, error = %Report::new(error), "Could not retain telemetry sample");
    }
}
