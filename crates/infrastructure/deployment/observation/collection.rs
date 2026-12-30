use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Report;
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Client;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use url::Url;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::{Collection, ObservationStore, SignalLimit, SignalRetention, Telemetry};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_provisioning::outputs::Exposed;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceId, ServiceManager};
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer, fetch};
use zirbana_telemetry::storage::{QueueQuery, Request, Retention, StoreError, Subscription};
use zirbana_telemetry::{OtlpExporter, Signal, TelemetryStore};

use crate::DeploymentError;
use crate::host::Run;
use crate::machines::daemons::{service_prefix, settings_path};
use crate::observation::duties::HostDuties;
use crate::observation::metrics::{Daemons, Sources, machine_service};
use crate::observation::service::Settings;
use crate::observation::stores::first_answer;
use crate::observation::{Recorder, monitoring};
use crate::state::record::Record;

// --- [MODULES] -------------------------------------------------------------------------

mod journal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Collecting {
    keep: SignalRetention,
    forwarding: Option<External>,
    sources: Sources,
}

impl Collecting {
    pub(super) async fn new(duties: &HostDuties<'_>, manager: &ServiceManager, beside: &[Service], is_complete: bool) -> Result<Option<Self>, DeploymentError> {
        let HostDuties { operator, environment, placement, state, machine, .. } = *duties;
        let Some(Collection { keep, .. }) = configured(environment) else { return Ok(None) };
        let telemetry = super::settings(operator.document, Some(environment)).filter(|_| forwards(environment, machine));
        let forwarding = telemetry.map(|telemetry| {
            let secrets = telemetry.headers.values().filter_map(|name| Some((name.clone(), operator.held.names.get(name.as_ref())?.clone()))).collect();
            let external = External { telemetry: telemetry.clone(), secrets };
            external.destinations().map(|_| external)
        });
        let (forwarding, daemons) = (forwarding.transpose()?, daemons(&operator.project, manager, beside, is_complete).await?);
        let sources = Sources::placed((operator, environment), placement, state, machine, daemons);
        Ok(Some(Self { keep, forwarding, sources }))
    }

    pub(super) fn replace_credentials(self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let sources = self.sources.replace_credentials(instances, record)?;
        Some(Self { sources, ..self })
    }
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct External {
    telemetry: Telemetry,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<VariableName, SecretString>,
}

impl External {
    fn destinations(&self) -> Result<Destinations, DeploymentError> { super::external(&self.telemetry, |name| self.secrets.get(name)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONFIGURATION]

pub(crate) fn configured(environment: &Environment) -> Option<Collection> { environment.is_observed().then(|| environment.collection.clone().unwrap_or_default()) }

pub(crate) fn period(environment: &Environment) -> Duration { environment.collection.as_ref().map_or_else(|| Collection::default().every, |collection| collection.every).into() }

pub(crate) fn stores(environment: &Environment) -> impl Iterator<Item = &ObservationStore> { environment.collection.iter().flat_map(|collection| &collection.stores) }

pub(crate) fn forwards(environment: &Environment, machine: &Id<{ Kind::Machine }>) -> bool { stores(environment).next().is_none() || stores(environment).any(|store| store.on == *machine) }

pub(super) fn ahead<'stores>(stores: impl IntoIterator<Item = &'stores ObservationStore>, host: &Name) -> impl Iterator<Item = Url> {
    stores.into_iter().take_while(move |store| store.on.name() != host).map(|store| store.endpoint.as_ref().clone())
}

pub(super) async fn is_first<'store>(client: &Client, ahead: impl IntoIterator<Item = &'store Url>) -> bool {
    let query = QueueQuery::default();
    join_all(ahead.into_iter().map(|store| fetch(client, store, &query, Limits::default()))).await.iter().all(Result::is_err)
}

pub(super) fn reads_endpoints(environment: &Environment, machine: &Id<{ Kind::Machine }>) -> bool {
    match stores(environment).next() {
        Some(_) => forwards(environment, machine),
        None => monitoring::machines(environment).next() == Some(machine),
    }
}

pub(super) fn peers<'stores>(project: &Project, stores: impl IntoIterator<Item = &'stores ObservationStore>, host: &Name) -> impl Iterator<Item = (String, (u32, &'stores ObservationStore))> {
    (0..).zip(stores).filter(move |(_, store)| store.on.name() != host).map(move |(position, store)| (format!("{}/{}", project.name, store.on.name()), (position, store)))
}

pub(crate) fn destination(environment: &Environment, on: Option<&Id<{ Kind::Machine }>>) -> Option<Destinations> {
    let own = stores(environment).find(|store| on == Some(&store.on));
    own.or_else(|| stores(environment).next()).map(|store| receiver(store.endpoint.as_ref().clone()))
}

pub(super) fn receiver(endpoint: Url) -> Destinations {
    let base = Destination { endpoint, protocol: None };
    Destinations { base: Some(base), identify_batches: true, ..Destinations::default() }
}

pub(super) fn path(project: &Project) -> PathBuf { settings_path(project, HostDuty::Monitor.into_str()).with_file_name("observations.sqlite3") }

pub(crate) async fn search<Q: Request>(environment: &Environment, request: &Q) -> Result<Q::Response, DeploymentError> {
    let client = Client::new();
    let asked = first_answer(stores(environment), async |store| {
        let answer = fetch(&client, store.endpoint.as_ref(), request, Limits::default()).await;
        answer.map_err(|source| DeploymentError::from(source).during(format!("query the observations of {} on {}", environment.id, store.on)))
    });
    asked.await.map(|(_, answer)| answer).or_else(|failures| {
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))?;
        Err(StoreError::Query(format!("{} declares no shared observation store", environment.id)).into())
    })
}

// --- [INSTALLATION]

pub(crate) async fn persistent_journal(machine: &Machine) -> Result<(), DeploymentError> {
    const FOLDER: &str = "/var/log/journal";
    let commands: [&[&str]; 3] = [&["mkdir", "-p", FOLDER], &["systemd-tmpfiles", "--create", "--prefix", FOLDER], &["journalctl", "--flush"]];
    for command in commands {
        machine.root().exec(command).await?;
    }
    Ok(())
}

async fn daemons(project: &Project, manager: &ServiceManager, beside: &[Service], is_complete: bool) -> Result<Daemons, DeploymentError> {
    let prefix = service_prefix(project);
    let listing = join_all(Scope::ALL.into_iter().filter(|_| !is_complete).map(|scope| manager.installed(&prefix, scope)));
    let (installed, failures): (Vec<_>, Vec<_>) = listing.await.into_iter().partition_result();
    DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
    let is_kept = |id: &ServiceId| !matches!(id.name.strip_prefix(&prefix).map(str::parse), Some(Ok(HostDuty::Monitor))) && beside.iter().all(|service| service.id.name != id.name);
    let kept = installed.into_iter().flatten().map(|unit| unit.service).filter(is_kept);
    let watched = kept.chain(beside.iter().map(|service| service.id.clone())).collect::<BTreeSet<_>>();
    let login = OptionFuture::from(watched.iter().find(|id| id.scope == Scope::User).map(|_| manager.machine.user())).await.transpose()?;
    Ok(Daemons { home: manager.home.clone(), login, services: watched })
}

// --- [COLLECTION]

pub(super) async fn collect(run: &Run, settings: &Settings, Collecting { keep, forwarding, sources }: &Collecting) -> Result<(), DeploymentError> {
    let Settings { backend, environment, host, database, period, stores, .. } = settings;
    let (project, identity, store) = (settings.project(), machine_service(backend, environment, Some(host)), TelemetryStore::new(database));
    let retention = [(Signal::Metrics, keep.metrics), (Signal::Logs, keep.logs), (Signal::Traces, keep.traces)];
    let retention = retention.map(|(signal, SignalLimit { age, size, backlog })| (signal, Retention { age: age.into(), bytes: size.map(|size| size.0), backlog: Some(backlog.0) }));
    store.apply_retention(retention, Timestamp::now()).await?;
    let shared = settings.peers().into_iter().map(|(name, (position, store))| {
        let endpoint = store.endpoint.as_ref();
        Ok((name, (Subscription::History { endpoint: endpoint.to_string(), position }, receiver(endpoint.clone()))))
    });
    let external = forwarding.iter().map(|external| Ok((project.name.clone(), (Subscription::Arrivals, external.destinations()?))));
    let declared = shared.chain(external).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let names = declared.keys().map(String::as_str).collect::<Vec<_>>();
    let recorder = Recorder { store: &store, destinations: &names };
    let subscriptions = declared.iter().map(|(name, (subscription, _))| (name.clone(), subscription.clone())).collect();
    let leaving = store.subscribe(&subscriptions, Timestamp::now()).await?.into_iter().map(|(name, endpoint)| {
        let endpoint = endpoint.parse().map_err(|error: url::ParseError| StoreError::Query(format!("{name} left its history at `{endpoint}`: {error}")))?;
        Ok::<_, DeploymentError>((name, receiver(endpoint)))
    });
    let destinations = leaving.chain(declared.iter().map(|(name, (_, destinations))| Ok((name.clone(), destinations.clone()))));
    let destinations = destinations.map(|destination| destination.and_then(|(name, destinations)| Ok((name, OtlpExporter::new(&destinations, env::vars_os())?))));
    let forwarding = Forwarding { destinations: destinations.collect::<Result<_, _>>()?, ..Forwarding::default() };
    let server = TelemetryServer::new(store.clone(), Limits::default(), forwarding);
    let (stop, lifetime) = (CancellationToken::new(), run.unlimited());
    let intake = stop.clone().drop_guard();
    let ending = async move {
        _ = lifetime.interrupted().await;
        drop(intake);
    };
    let receiving = async {
        match stores.iter().find(|store| store.on.name() == host) {
            Some(own) => receive(&server, own.listen, &stop).await,
            None => server.forward(stop.cancelled()).await,
        }
    };
    let ahead = ahead(stores, host).collect::<Vec<_>>();
    let sampling = sources.measure(&project, &identity, (run.parallel, *period), &ahead, recorder, &stop);
    let logs = journal::collect(&project, &identity, &sources.daemons, recorder, keep.logs.age, &stop);
    tokio::join!(ending, Box::pin(receiving), Box::pin(sampling), Box::pin(logs));
    Ok(())
}

async fn receive(server: &TelemetryServer, listen: SocketAddr, stop: &CancellationToken) {
    let serving = async || server.clone().serve(TcpListener::bind(listen).await?, stop.clone().cancelled_owned()).await;
    while let Err(error) = serving().await {
        tracing::error!(%listen, error = %Report::new(error), "the shared observation store does not receive");
        let Some(()) = stop.run_until_cancelled(server.forward(sleep(Forwarding::INTERVAL))).await else { break };
    }
}
