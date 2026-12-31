use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use url::Url;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::{Collection, ObservationStore, SignalLimit, SignalRetention, Telemetry};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceId, ServiceManager};
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer, fetch};
use zirbana_telemetry::storage::{Query, QueueFilter, Retention, StoreError, Subscription};
use zirbana_telemetry::{OtlpExporter, ServiceIdentity, Signal, TelemetryStore};

use super::duties::HostDuties;
use super::metrics::{Daemons, Sources, machine_service};
use super::service::Settings;
use super::{Recorder, Supplied, external};
use crate::DeploymentError;
use crate::host::Run;
use crate::machines::daemons::{UnitName, service_prefix};
use crate::state::record::Record;

// --- [MODULES] -------------------------------------------------------------------------

mod journal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Collecting {
    keep: SignalRetention,
    forwarding: Option<Supplied<Telemetry>>,
    pub(super) sources: Sources,
}

impl Collecting {
    pub(super) async fn new(duties: &HostDuties<'_>, manager: &ServiceManager, beside: &[Service], is_complete: bool) -> Result<Option<Self>, DeploymentError> {
        let HostDuties { operator, placement, state, machine, .. } = *duties;
        let Some(Collection { keep, .. }) = configured(operator.environment) else { return Ok(None) };
        let telemetry = operator.telemetry().filter(|_| forwards(operator.environment, machine));
        let forwarding = telemetry.map(|telemetry| Supplied::new(telemetry.clone(), telemetry.headers.values(), &operator.secrets));
        forwarding.iter().try_for_each(|forwarding| external(&forwarding.declaration, &forwarding.secrets).map(drop))?;
        let sources = Sources::placed(operator, placement, state, machine, daemons(&operator.project, manager, beside, is_complete).await?);
        Ok(Some(Self { keep, forwarding, sources }))
    }

    pub(super) fn replace_credentials(self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let sources = self.sources.replace_credentials(instances, record)?;
        Some(Self { sources, ..self })
    }
}

pub(super) struct Collector<'run> {
    pub(super) settings: &'run Settings,
    pub(super) collecting: &'run Collecting,
    pub(super) project: Project,
    pub(super) identity: ServiceIdentity,
    pub(super) recorder: Recorder<'run>,
    pub(super) parallel: NonZero<usize>,
    pub(super) stop: CancellationToken,
}

impl Collector<'_> {
    async fn receive(&self, server: &TelemetryServer, listen: SocketAddr) {
        let serving = async || server.clone().serve(TcpListener::bind(listen).await?, self.stop.clone().cancelled_owned()).await;
        while let Err(error) = serving().await {
            tracing::error!(%listen, error = %Report::new(error), "the shared observation store does not receive");
            let Some(()) = self.stop.run_until_cancelled(server.forward(sleep(Forwarding::INTERVAL))).await else { break };
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONFIGURATION]

pub(crate) fn configured(environment: &Environment) -> Option<Collection> { environment.is_observed().then(|| environment.collection.clone().unwrap_or_default()) }

pub(crate) fn period(environment: &Environment) -> Duration { environment.collection.as_ref().map_or_else(|| Collection::default().every, |collection| collection.every).into() }

pub(crate) fn stores(environment: &Environment) -> impl Iterator<Item = &ObservationStore> { environment.collection.iter().flat_map(|collection| &collection.stores) }

pub(crate) fn forwards(environment: &Environment, machine: &Id<{ Kind::Machine }>) -> bool { stores(environment).next().is_none() || stores(environment).any(|store| store.on == *machine) }

pub(super) fn reads_endpoints(environment: &Environment, machine: &Id<{ Kind::Machine }>) -> bool {
    match stores(environment).next() {
        Some(_) => forwards(environment, machine),
        None => environment.hosts().next().map(|first| &first.id) == Some(machine),
    }
}

pub(super) async fn is_first<'store>(client: &Client, ahead: impl IntoIterator<Item = &'store Url>) -> bool {
    let query = Query::from(QueueFilter::default());
    join_all(ahead.into_iter().map(|store| fetch(client, store, &query, Limits::default()))).await.iter().all(Result::is_err)
}

pub(super) fn receiver(endpoint: Url) -> Destinations { Destinations { base: Some(Destination { endpoint, protocol: None }), identify_batches: true, ..Destinations::default() } }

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
    let is_kept = |id: &ServiceId| UnitName::read(project, &id.name) != Some(HostDuty::Monitor.into()) && beside.iter().all(|service| service.id.name != id.name);
    let kept = installed.into_iter().flatten().map(|unit| unit.service).filter(is_kept);
    let watched = kept.chain(beside.iter().map(|service| service.id.clone())).collect::<BTreeSet<_>>();
    let login = OptionFuture::from(watched.iter().find(|id| id.scope == Scope::User).map(|_| manager.machine.user())).await.transpose()?;
    Ok(Daemons { home: manager.home.clone(), login, services: watched })
}

// --- [COLLECTION]

impl Settings {
    pub(super) async fn collect(&self, run: &Run, collecting: &Collecting) -> Result<(), DeploymentError> {
        let SignalRetention { metrics, logs, traces } = collecting.keep;
        let (project, store) = (self.project(), TelemetryStore::new(&self.database));
        let retention = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
        let retention = retention.map(|(signal, SignalLimit { age, size, backlog })| (signal, Retention { age: age.into(), bytes: size.map(|size| size.0), backlog: Some(backlog.0) }));
        store.apply_retention(retention, Timestamp::now()).await?;
        let shared = self.peers().into_iter().map(|(name, (position, store))| {
            let endpoint = store.endpoint.as_ref();
            Ok((name, (Subscription::History { endpoint: endpoint.to_string(), position }, receiver(endpoint.clone()))))
        });
        let outside = collecting.forwarding.iter().map(|Supplied { declaration, secrets }| Ok((project.name.clone(), (Subscription::Arrivals, external(declaration, secrets)?))));
        let declared = shared.chain(outside).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let subscriptions = declared.iter().map(|(name, (subscription, _))| (name.clone(), subscription.clone())).collect();
        let leaving = store.subscribe(&subscriptions, Timestamp::now()).await?.into_iter().map(|(name, endpoint)| {
            let endpoint = endpoint.parse().map_err(|error: url::ParseError| StoreError::Query(format!("{name} left its history at `{endpoint}`: {error}")))?;
            Ok::<_, DeploymentError>((name, receiver(endpoint)))
        });
        let destinations = leaving.chain(declared.iter().map(|(name, (_, destinations))| Ok((name.clone(), destinations.clone()))));
        let destinations = destinations.map(|destination| destination.and_then(|(name, destinations)| Ok((name, OtlpExporter::new(&destinations, env::vars_os())?))));
        let server = TelemetryServer::new(store.clone(), Limits::default(), Forwarding { destinations: destinations.collect::<Result<_, _>>()?, .. });

        let names = declared.keys().map(String::as_str).collect::<Vec<_>>();
        let (recorder, identity) = (Recorder { store: &store, destinations: &names }, machine_service(&self.backend, &self.environment, Some(&self.host)));
        let collector = Collector { settings: self, collecting, project, identity, recorder, parallel: run.parallel, stop: CancellationToken::new() };
        let (lifetime, _intake) = (run.unlimited(), collector.stop.clone().drop_guard());
        let ending = async {
            _ = lifetime.interrupted().await;
            collector.stop.cancel();
        };
        let receiving = async {
            match self.stores.iter().find(|store| *store.on.name() == self.host) {
                Some(own) => collector.receive(&server, own.listen).await,
                None => server.forward(collector.stop.cancelled()).await,
            }
        };
        tokio::join!(ending, Box::pin(receiving), Box::pin(collector.sample()), Box::pin(collector.follow_journals()));
        Ok(())
    }
}
