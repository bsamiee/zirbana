use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::OnceLock;

use futures::future::join;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::telemetry::Scrape;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::prometheus::Scraper;

use super::databases::{Hosted, administered, local, readers};
use super::routes::Route;
use super::{Attempt, Daemons, Reading, Sampler, Sampling, USER_AGENT, retain};
use crate::DeploymentError;
use crate::continuity::Database;
use crate::network::ingress::publications;
use crate::observation::{Recorder, monitoring};
use crate::operator::Operator;
use crate::services::hosted::managed;
use crate::state::Snapshot;
use crate::state::record::Record;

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

    pub(crate) async fn placed(
        (operator, environment): (&Operator<'_>, &Environment),
        placement: &Placement,
        state: &Snapshot,
        serving: &BTreeMap<&Name, &DatabaseEndpoint>,
        machine: &Id<{ Kind::Machine }>,
        daemons: Daemons,
    ) -> Self {
        let instances = &placement.resources.instances;
        let placed = instances.iter().filter(|instance| instance.placed.machine() == Some(machine)).map(Instance::name).collect::<BTreeSet<_>>();
        let (servers, queues) = local(&state.services, |name| placed.contains(name) || state.home(name) == Some(machine.name()));
        let ordered = instances.iter().filter(|instance| managed(instance).is_some()).map(|instance| instance.address().child(Segment::Runtime));
        let hosted = Sampling { parallel: operator.parallel, until: None }.locate(operator, state, serving, machine, ordered).await;
        let store = environment.collection.as_ref().and_then(|collection| collection.store.as_ref()).map(|store| &store.on);
        Self {
            servers,
            queues,
            hosted,
            daemons,
            routes: placement.ingress.as_ref().filter(|gateway| *gateway == machine).map_or_default(|_| Route::declared(environment, &placement.routes)),
            endpoints: store.or_else(|| monitoring::machines(environment).next()).filter(|scraping| *scraping == machine).map_or_default(|_| scrapes(operator.document, environment)),
        }
    }

    pub(super) async fn recorded(sampler: &Sampler<'_>, operator: &Operator<'_>, state: &Snapshot, machine: Option<&Id<{ Kind::Machine }>>, home: Option<&Path>) -> (Self, Vec<Reading>) {
        let (servers, queues) = local(&state.services, |name| machine.is_none_or(|id| state.home(name) == Some(id.name())));
        let locating = async {
            match machine {
                Some(machine) => sampler.sampling.locate(operator, state, &BTreeMap::new(), machine, []).await,
                None => BTreeMap::new(),
            }
        };
        let (hosted, (daemons, unlisted)) = join(locating, Box::pin(sampler.installed(home))).await;
        let deployed = operator.environment.zip(machine).map(|(environment, gateway)| published(operator.document, environment, state, gateway));
        let (routes, addressed) = deployed.unwrap_or_else(|| (Vec::new(), Ok(())));
        let unaddressed = addressed.err().map(|error| sampler.subject([]).failed("route", error));
        (Self { servers, queues, hosted, daemons, routes, endpoints: Vec::new() }, unlisted.into_iter().chain(unaddressed).collect())
    }

    // --- [CREDENTIALS]

    pub(crate) fn replace_credentials(mut self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let current = |name: &Name| record.instances.get(name).filter(|_| instances.contains(name));
        let servers = self.servers.instances.iter_mut().filter_map(|(name, server)| {
            *server = administered(current(name)?);
            Some(())
        });
        let hosted = self.hosted.iter_mut().filter_map(|(name, server)| {
            server.as_mut().ok()?.readers = readers(current(name)?);
            Some(())
        });
        (servers.chain(hosted).count() != 0).then_some(self)
    }

    // --- [COLLECTION]

    pub(crate) async fn measure(&self, project: &Project, identity: &ServiceIdentity, parallel: NonZero<usize>, period: Duration, recorder: Recorder<'_>, stop: &CancellationToken) {
        let (docker, scraper) = (OnceLock::new(), Scraper::new(USER_AGENT));
        let mut clock = interval(period);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let ticks = stream::poll_fn(|context| clock.poll_tick(context).map(Some)).take_until(stop.cancelled());
        let sampled = ticks.for_each(async |_| {
            let sampler = Sampler { machine: Machine::Local, project, identity: identity.clone(), sampling: Sampling { parallel, until: Some(Instant::now() + period) } };
            let connecting = async { Ok(docker.get_or_try_init(|| Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref())))?.clone()) };
            let sampling = join(Box::pin(sampler.sample(Timestamp::now(), connecting, self)), sampler.sampling.endpoints(&scraper, identity, &self.endpoints));
            let Some((machine, endpoints)) = stop.run_until_cancelled(sampling).await else { return };
            let attempts = iter::once(Attempt::from(&machine)).chain(endpoints.iter().map(Attempt::from));
            if let Err(error) = retain(attempts, recorder, Timestamp::now()).await {
                tracing::warn!(error = %Report::new(error), "Could not retain telemetry sample");
            }
        });
        sampled.await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn scrapes(document: &Document, environment: &Environment) -> Vec<Scrape> {
    environment.prometheus.iter().map(|scrape| Scrape { timeout: scrape.timeout.or(document.timeout), ..scrape.clone() }).collect()
}

fn published(document: &Document, environment: &Environment, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> (Vec<Route>, Result<(), DeploymentError>) {
    match publications(state) {
        Ok(publications) if publications.iter().any(|(_, published)| published.gateway == *machine && !published.is_empty()) => {
            let (addressed, refused) = environment.addressed_routes(&document.apps);
            let addressed = addressed.into_iter().map(|(_, route)| route).collect::<Vec<_>>();
            (Route::declared(environment, &addressed), DeploymentError::all(refused.into_iter().map(DeploymentError::from)))
        }
        Ok(_) => (Vec::new(), Ok(())),
        Err(error) => (Vec::new(), Err(error)),
    }
}
