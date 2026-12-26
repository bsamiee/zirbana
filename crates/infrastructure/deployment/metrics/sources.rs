use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use futures::{StreamExt, future::join, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Project};
use zirbana_machine::Machine;
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::{ActiveState, ProcessState, Service, ServiceId, ServiceStatus, supervision::Scope};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

use super::databases::{self, Hosted};
use super::routes::{self, Route};
use super::{MachineSample, Reading, Sampling, batches, endpoints, retain};
use crate::DeploymentError;
use crate::continuity::Database;
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::record::Record;
use crate::state::Snapshot;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HostSources {
    home: PathBuf,
    login: Option<String>,
    runtime: Sources,
    endpoints: Vec<zirbana::telemetry::Scrape>,
    timeout: Option<Duration>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Sources {
    pub(super) record: Record,
    queues: BTreeSet<Database>,
    hosted: Vec<Hosted>,
    daemons: Option<Vec<ServiceId>>,
    routes: Vec<Route>,
}

impl HostSources {
    pub(crate) async fn collect(
        &self,
        project: &Project,
        identity: &ServiceIdentity,
        parallel: NonZero<usize>,
        until: Instant,
        store: &TelemetryStore,
        destinations: &[&str],
    ) -> Result<(), DeploymentError> {
        static DOCKER: OnceLock<Docker> = OnceLock::new();
        let sampling = Sampling { parallel, until: Some(until) };
        let docker = async { Ok(DOCKER.get_or_try_init(|| Docker::connect(zirbana_docker::Host::socket(SYSTEM_SOCKET.as_ref())))?.clone()) };
        let hosts = MachineSample::observe(&Machine::Local, docker, project, identity, &self.runtime, (Some(&self.home), self.login.as_deref()), &sampling);
        let external = endpoints(identity, &self.endpoints, self.timeout, &sampling);
        let (host, mut external) = join(Box::pin(hosts), external).await;
        retain(store, destinations, Timestamp::now(), batches([(identity.clone(), &host)]), &mut external).await
    }

    pub(crate) fn replace_credentials(&mut self, instances: &BTreeSet<&Name>, record: &Record) -> bool {
        let local = self.runtime.record.replace_administrators(instances, record);
        let hosted = self.runtime.hosted.iter_mut().filter_map(|source| source.replace_credentials(instances, record)).count();
        local || hosted != 0
    }

    pub(crate) async fn placed(
        operator: &Operator<'_>,
        placement: &Placement,
        (state, serving): (&Snapshot, &BTreeMap<&Name, &HostedEndpoint>),
        host: &Id<{ Kind::Machine }>,
        services: &[Service],
        (home, scrape_host, parallel, login): (&Path, Option<&Id<{ Kind::Machine }>>, NonZero<usize>, Option<String>),
    ) -> Self {
        let (document, named) = (operator.document, operator.environment);
        let sampling = Sampling { parallel, until: None };
        let instances = placement.resources.instances.iter().filter(|instance| instance.placed.machine() == Some(host)).map(Instance::name).collect::<BTreeSet<_>>();
        let (record, queues) = databases::local(&state.services, |name| instances.contains(name) || state.home(name) == Some(host.name()));
        let (remote, endpoints, routes) = match named {
            Some(named) => {
                let mut remote = databases::hosted(named, host, state, operator, serving, &sampling).await;
                let fallback = crate::monitoring::machines(named).next();
                let unread = placement.resources.instances.iter().filter(|instance| fallback == Some(host) && crate::hosted::managed(instance).is_some()).filter_map(|instance| {
                    let address = instance.address().child(Segment::Runtime);
                    crate::hosted::configuration(state, &address)
                        .is_ok_and(|configured| configured.is_none())
                        .then(|| Hosted::unread(instance.name().clone(), format!("{address} has no recorded database server")))
                });
                remote.extend(unread);
                let endpoints = scrape_host.filter(|&selected| selected == host).map_or_else(Vec::new, |_| named.prometheus.clone());
                let routes = placement.ingress.as_ref().filter(|&selected| selected == host).map_or_else(Vec::new, |_| Route::declared(named, &placement.routes));
                (remote, endpoints, routes)
            }
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        let daemons = Some(services.iter().map(|service| service.id.clone()).collect());
        Self { home: home.to_owned(), login, runtime: Sources { record, queues, hosted: remote, daemons, routes }, endpoints, timeout: document.timeout.map(Into::into) }
    }
}

impl Sources {
    pub(super) async fn manual(operator: &Operator<'_>, environment: Option<&Environment>, state: &Snapshot, host: Option<&Id<{ Kind::Machine }>>, sampling: &Sampling) -> Self {
        let (record, queues) = databases::local(&state.services, |name| host.is_none_or(|host| state.home(name) == Some(host.name())));
        let (hosted, routes) = match environment.zip(host) {
            Some((environment, host)) => {
                let hosted = databases::hosted(environment, host, state, operator, &BTreeMap::new(), sampling).await;
                let is_gateway = crate::ingress::publications(state).is_ok_and(|publications| publications.iter().any(|(_, published)| published.gateway == *host && !published.is_empty()));
                let routes = is_gateway.then(|| {
                    let declared = environment.addressed_routes(&operator.document.apps).0.into_iter().map(|(_, route)| route).collect::<Vec<_>>();
                    Route::declared(environment, &declared)
                });
                (hosted, routes.unwrap_or_default())
            }
            None => (Vec::new(), Vec::new()),
        };
        Self { record, queues, hosted, daemons: None, routes }
    }

    pub(super) async fn runtime(&self, docker: &Docker, project: &Project, identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
        let route = async {
            match self.routes.as_slice() {
                [] => Vec::new(),
                routes => routes::observe(docker, project, routes, identity, sampling).await,
            }
        };
        let (mut queues, routes) = join(databases::queues(docker, project, &self.record, &self.queues, identity, sampling), Box::pin(route)).await;
        queues.extend(routes);
        queues
    }

    pub(super) async fn host(&self, machine: &Machine, (home, login): (Option<&Path>, Option<&str>), project: &Project, identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
        let hosted = stream::iter(&self.hosted).map(|hosted| hosted.observe(machine, identity, sampling)).buffer_unordered(sampling.parallel.get()).collect::<Vec<_>>();
        let daemons = self.daemons(machine, (home, login), project, identity, sampling);
        let (mut hosted, daemons) = join(hosted, Box::pin(daemons)).await;
        hosted.extend(daemons);
        hosted
    }

    async fn daemons(&self, machine: &Machine, (home, login): (Option<&Path>, Option<&str>), project: &Project, identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
        let unavailable = |error| vec![Reading::new(identity.clone(), "daemon", Timestamp::now(), [], Err(Report::new(error).to_string()))];
        let manager = match home {
            Some(path) => manager(machine.clone(), path),
            None => match sampling.within("read the login home", machine.home()).await {
                Ok(path) => manager(machine.clone(), &path),
                Err(error) => return unavailable(error),
            },
        };
        let prefix = service_prefix(project);
        match self.daemons.as_ref() {
            Some(ids) => {
                let scopes = [Scope::System, Scope::User].into_iter().filter(|scope| *scope == Scope::System || ids.iter().any(|id| id.scope == *scope));
                let listing = stream::iter(scopes).map(async |scope| {
                    let names = ids.iter().filter(|id| id.scope == scope).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
                    let statuses = Box::pin(sampling.within("sample the daemons", manager.statuses(scope, &prefix, names.clone(), login)))
                        .await
                        .map_err(|error| Report::new(&error).to_string())
                        .and_then(|status| status.ok_or_else(|| format!("the {scope} supervisor is unavailable")));
                    match statuses {
                        Ok(mut statuses) => {
                            names.into_iter().for_each(|name| {
                                statuses.entry(name).or_default();
                            });
                            statuses.into_iter().map(|(name, status)| daemon(identity, &prefix, &ServiceId::new(name, scope), Ok(status))).collect()
                        }
                        Err(error) if names.is_empty() =>
                            vec![Reading::new(identity.clone(), "daemon", Timestamp::now(), [opentelemetry::KeyValue::new("daemon.scope", scope.to_string())], Err(error))],
                        Err(error) => names.into_iter().map(|name| daemon(identity, &prefix, &ServiceId::new(name, scope), Err(error.clone()))).collect(),
                    }
                });
                listing.buffer_unordered(sampling.parallel.get()).collect::<Vec<_>>().await.into_iter().flatten().collect()
            }
            None => {
                let observed = sampling.within("sample the daemon supervisor", async { manager.observe(&prefix, &[]).await.map_err(DeploymentError::from) }).await;
                observed.map_or_else(unavailable, |observed| observed.services.into_iter().map(|(id, status)| daemon(identity, &prefix, &id, Ok(status))).collect())
            }
        }
    }
}

fn daemon(identity: &ServiceIdentity, prefix: &str, id: &ServiceId, status: Result<ServiceStatus, String>) -> Reading {
    let observed = Timestamp::now();
    let service = id.name.strip_prefix(prefix).unwrap_or(&id.name).to_owned();
    let identity = ServiceIdentity { name: Some(service), instance: Some(id.name.clone()), ..identity.clone() };
    let series = |name, unit, instrument| Series { time: observed, start: None, name, unit, instrument };
    let measurements = status.and_then(|status| {
        (status.active != Some(ActiveState::Other)).ok_or_else(|| format!("the supervisor did not recognize the state of {}", id.name))?;
        let present = status.active.map_or(matches!(status.process, ProcessState::Running { .. }), |_| status.is_active());
        let active = series("daemon.active", "1", Instrument::Gauge).point(number(present.into()), []);
        let restarts = status.restarts.map(|restarts| series("daemon.restarts", "{restart}", Instrument::Counter).point(number(restarts.into()), []));
        Ok(metrics(core::iter::once(active).chain(restarts)))
    });
    Reading::new(identity, "daemon", observed, [opentelemetry::KeyValue::new("daemon.scope", id.scope.to_string())], measurements)
}
