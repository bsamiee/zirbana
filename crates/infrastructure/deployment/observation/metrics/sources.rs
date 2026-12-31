use core::iter;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::OnceLock;

use futures::StreamExt;
use futures::future::join;
use jiff::Timestamp;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::telemetry::Scrape;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::EngineRole;
use zirbana_telemetry::prometheus::Scraper;

use super::databases::{Hosted, administered, local, logins};
use super::routes::Route;
use super::{Collection, Daemons, Reading, Sampler, Source, USER_AGENT};
use crate::DeploymentError;
use crate::observation::collection::{self, Collector};
use crate::observation::service::Settings;
use crate::observation::ticks;
use crate::operator::{Context, Operator};
use crate::services::hosted::managed;
use crate::state::Snapshot;
use crate::state::record::{Location, Record};
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Sources {
    pub(super) servers: Record,
    pub(super) queues: BTreeSet<Database>,
    pub(super) hosted: BTreeMap<Name, Result<Hosted, String>>,
    pub(crate) daemons: Daemons,
    pub(super) routes: Vec<Route>,
    endpoints: Vec<Scrape>,
}

impl Sources {
    // --- [SELECTION]

    pub(crate) fn placed(operator: &Operator<'_>, placement: &Placement, state: &Snapshot, machine: &Id<{ Kind::Machine }>, daemons: Daemons) -> Self {
        let (servers, queues) = local(state, Some(machine.name()));
        let ordered = placement.resources.instances.iter().filter(|instance| managed(instance).is_some()).map(|instance| instance.address().child(Segment::Runtime));
        Self {
            servers,
            queues,
            hosted: operator.hosted_servers(state, machine, ordered),
            daemons,
            routes: placement.entrances.get(machine).map_or_default(|_| Route::declared(operator.environment, &placement.routes)),
            endpoints: if collection::reads_endpoints(operator.environment, machine) { operator.scrapes() } else { Vec::new() },
        }
    }

    pub(super) async fn recorded(sampler: &Sampler<'_>, context: &Context<'_>, state: &Snapshot, on: Option<&Id<{ Kind::Machine }>>) -> (Self, Vec<Reading>) {
        let (servers, queues) = local(state, on.map(Id::name));
        let (daemons, unlisted) = Box::pin(sampler.installed(context)).await;
        let sources = Self { servers, queues, hosted: BTreeMap::new(), daemons, routes: Vec::new(), endpoints: Vec::new() };
        let Some((operator, machine)) = context.to_operator().zip(on) else { return (sources, unlisted) };
        let (addressed, refused) = state.entrance(machine).map_or_default(|_| operator.addressed_routes());
        let addressed = addressed.into_iter().map(|(_, route)| route).collect::<Vec<_>>();
        let unaddressed = DeploymentError::all(refused.into_iter().map(DeploymentError::from)).err().map(|error| sampler.subject([]).failed(Source::Route, error));
        let sources = Self { hosted: operator.hosted_servers(state, machine, []), routes: Route::declared(operator.environment, &addressed), ..sources };
        (sources, unlisted.into_iter().chain(unaddressed).collect())
    }

    // --- [CREDENTIALS]

    pub(crate) fn replace_credentials(mut self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let current = |name: &Name| record.instances.get(name).filter(|_| instances.contains(name));
        let servers = self.servers.instances.iter_mut().filter_map(|(name, server)| {
            let machine = server.members.keys().find_map(Location::machine).map(Id::name);
            *server = administered(record.member(name, machine).ok().filter(|_| instances.contains(&**name))?);
            Some(())
        });
        let hosted = self.hosted.iter_mut().filter_map(|(name, server)| {
            let (hosted, instance) = (server.as_mut().ok()?, current(name)?);
            (hosted.readers, hosted.relays) = (logins(instance, EngineRole::Reader), logins(instance, EngineRole::Mover));
            Some(())
        });
        (servers.chain(hosted).count() != 0).then_some(self)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) fn scrapes(&self) -> Vec<Scrape> { self.environment.prometheus.iter().map(|scrape| Scrape { timeout: scrape.timeout.or(self.document.timeout), ..scrape.clone() }).collect() }
}

impl Collector<'_> {
    pub(in crate::observation) async fn sample(&self) {
        let (sources, period, ahead) = (&self.collecting.sources, self.settings.period, self.settings.ahead().map(|store| store.endpoint.as_ref()).collect::<Vec<_>>());
        let (docker, scraper, client, is_first) = (OnceLock::new(), Scraper::new(USER_AGENT), Client::new(), AtomicBool::new(ahead.is_empty()));
        let sampled = ticks(period).take_until(self.stop.cancelled()).for_each(async |_| {
            let (machine, identity) = (Machine::LOCAL, self.identity.clone());
            let sampler = Sampler { machine, project: &self.project, identity, parallel: self.parallel, until: Some(Instant::now() + period) };
            let connected =
                docker.get_or_try_init(|| Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref())).map(|docker| docker.project(&self.project, self.parallel))).cloned().map_err(DeploymentError::from);
            let endpoints = sources.endpoints.get(..).filter(|_| is_first.load(Ordering::Relaxed)).unwrap_or_default();
            let sampling = join(Box::pin(sampler.sample(Timestamp::now(), connected, sources)), sampler.endpoints(&scraper, endpoints));
            let Some((machine, prometheus)) = self.stop.run_until_cancelled(sampling).await else { return };
            let Settings { backend, environment, host, .. } = self.settings;
            let collection = Collection { namespace: backend.clone(), environment: environment.clone(), machines: iter::once((host.clone(), machine)).collect(), prometheus };
            if let Err(error) = collection.retain(self.recorder, Timestamp::now()).await {
                tracing::warn!(error = %Report::new(error), "Could not retain telemetry sample");
            }
        });
        let asking = async {
            while let Some(answer) = self.stop.run_until_cancelled(collection::is_first(&client, ahead.iter().copied())).await {
                is_first.store(answer, Ordering::Relaxed);
                _ = self.stop.run_until_cancelled(sleep(period)).await;
            }
        };
        join(asking, sampled).await;
    }
}
