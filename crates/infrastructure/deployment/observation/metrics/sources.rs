use core::iter;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::OnceLock;

use futures::future::join;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep};
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::telemetry::Scrape;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::EngineRole;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::prometheus::Scraper;

use super::databases::{self, Hosted, administered, local, logins};
use super::routes::Route;
use super::{Attempt, Daemons, Reading, Sampler, Sampling, USER_AGENT, retain};
use crate::DeploymentError;
use crate::observation::{Recorder, collection};
use crate::operator::Operator;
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

    pub(crate) fn placed((operator, environment): (&Operator<'_>, &Environment), placement: &Placement, state: &Snapshot, machine: &Id<{ Kind::Machine }>, daemons: Daemons) -> Self {
        let instances = &placement.resources.instances;
        let (servers, queues) = local(state, Some(machine.name()));
        let ordered = instances.iter().filter(|instance| managed(instance).is_some()).map(|instance| instance.address().child(Segment::Runtime));
        let hosted = databases::hosted(environment, state, machine, ordered);
        Self {
            servers,
            queues,
            hosted,
            daemons,
            routes: placement.entrances.get(machine).map_or_default(|_| Route::declared(environment, &placement.routes)),
            endpoints: if collection::reads_endpoints(environment, machine) { scrapes(operator.document, environment) } else { Vec::new() },
        }
    }

    pub(super) async fn recorded(sampler: &Sampler<'_>, operator: &Operator<'_>, state: &Snapshot, machine: Option<&Id<{ Kind::Machine }>>, home: Option<&Path>) -> (Self, Vec<Reading>) {
        let (servers, queues) = local(state, machine.map(Id::name));
        let (daemons, unlisted) = Box::pin(sampler.installed(home)).await;
        let hosted = operator.environment.zip(machine).map_or_default(|(environment, machine)| databases::hosted(environment, state, machine, []));
        let deployed = operator.environment.zip(machine).map(|(environment, machine)| published(operator.document, environment, state, machine));
        let (routes, addressed) = deployed.unwrap_or_else(|| (Vec::new(), Ok(())));
        let unaddressed = addressed.err().map(|error| sampler.subject([]).failed("route", error));
        (Self { servers, queues, hosted, daemons, routes, endpoints: Vec::new() }, unlisted.into_iter().chain(unaddressed).collect())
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

    // --- [COLLECTION]

    pub(crate) async fn measure(&self, project: &Project, identity: &ServiceIdentity, (parallel, period): (NonZero<usize>, Duration), ahead: &[Url], recorder: Recorder<'_>, stop: &CancellationToken) {
        let (docker, scraper, client, is_first) = (OnceLock::new(), Scraper::new(USER_AGENT), Client::new(), AtomicBool::new(ahead.is_empty()));
        let mut clock = interval(period);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let ticks = stream::poll_fn(|context| clock.poll_tick(context).map(Some)).take_until(stop.cancelled());
        let sampled = ticks.for_each(async |_| {
            let sampler = Sampler { machine: Machine::LOCAL, project, identity: identity.clone(), sampling: Sampling { parallel, until: Some(Instant::now() + period) } };
            let connecting = async { Ok(docker.get_or_try_init(|| Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref())))?.clone()) };
            let endpoints = self.endpoints.get(..).filter(|_| is_first.load(Ordering::Relaxed)).unwrap_or_default();
            let sampling = join(Box::pin(sampler.sample(Timestamp::now(), connecting, self)), sampler.sampling.endpoints(&scraper, identity, endpoints));
            let Some((machine, endpoints)) = stop.run_until_cancelled(sampling).await else { return };
            let attempts = iter::once(Attempt::from(&machine)).chain(endpoints.iter().map(Attempt::from));
            if let Err(error) = retain(attempts, recorder, Timestamp::now()).await {
                tracing::warn!(error = %Report::new(error), "Could not retain telemetry sample");
            }
        });
        let asking = async {
            while let Some(answer) = stop.run_until_cancelled(collection::is_first(&client, ahead)).await {
                is_first.store(answer, Ordering::Relaxed);
                _ = stop.run_until_cancelled(sleep(period)).await;
            }
        };
        join(asking, sampled).await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn scrapes(document: &Document, environment: &Environment) -> Vec<Scrape> {
    environment.prometheus.iter().map(|scrape| Scrape { timeout: scrape.timeout.or(document.timeout), ..scrape.clone() }).collect()
}

fn published(document: &Document, environment: &Environment, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> (Vec<Route>, Result<(), DeploymentError>) {
    let is_entrance = state.entrance(machine).is_some();
    let (addressed, refused) = if is_entrance { environment.addressed_routes(&document.apps) } else { Default::default() };
    let addressed = addressed.into_iter().map(|(_, route)| route).collect::<Vec<_>>();
    (Route::declared(environment, &addressed), DeploymentError::all(refused.into_iter().map(DeploymentError::from)))
}
