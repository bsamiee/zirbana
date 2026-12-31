use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use futures::StreamExt;
use futures::future::join;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::telemetry::Scrape;
use zirbana::values::View;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host};
use zirbana_machine::Machine;
use zirbana_telemetry::prometheus::Scraper;

use super::databases::{Hosted, local};
use super::routes::Route;
use super::{Collection, Daemons, Reading, Sampler, Source, USER_AGENT};
use crate::DeploymentError;
use crate::observation::collection::{Collecting, Collector};
use crate::observation::duties::HostDuties;
use crate::observation::monitoring::Monitor;
use crate::observation::ticks;
use crate::operator::Context;
use crate::services::hosted::managed;
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Sources {
    pub(super) servers: Record,
    pub(super) queues: BTreeSet<Database>,
    pub(super) hosted: BTreeMap<Name, Result<Hosted, String>>,
    pub(in crate::observation) daemons: Daemons,
    pub(super) routes: Vec<Route>,
}

impl From<Daemons> for Sources {
    fn from(daemons: Daemons) -> Self { Self { daemons, ..Self::default() } }
}

impl Sources {
    // --- [SELECTION]

    pub(in crate::observation) fn placed(HostDuties { operator, placement, state, machine, .. }: &HostDuties<'_>, daemons: Daemons) -> Self {
        let (servers, queues) = local(state, Some(machine.name()));
        let ordered = placement.resources.instances.iter().filter(|instance| managed(instance).is_some()).map(|instance| instance.address().child(Segment::Runtime));
        Self {
            servers,
            queues,
            hosted: operator.hosted_servers(state, machine, ordered),
            daemons,
            routes: placement.entrances.get(*machine).map_or_default(|_| Route::declared(operator.environment, &placement.routes)),
        }
    }

    pub(super) async fn recorded(sampler: &Sampler<'_>, context: &Context<'_>, state: &Snapshot, on: Option<&Id<{ Kind::Machine }>>) -> (Self, Vec<Reading>) {
        let (servers, queues) = local(state, on.map(Id::name));
        let (daemons, unlisted) = Box::pin(sampler.installed(context)).await;
        let hosted = on.map_or_default(|machine| context.hosted_servers(state, machine, []));
        let entered = on.and_then(|machine| state.entrance(machine)).map(|_| &context.view);
        let routes = Route::declared(context.environment, entered.into_iter().flat_map(View::routes));
        let unaddressed = DeploymentError::all(entered.into_iter().flat_map(View::unaddressed).cloned().map(DeploymentError::from)).err().map(|error| sampler.subject([]).failed(Source::Route, error));
        (Self { servers, queues, hosted, daemons, routes }, unlisted.into_iter().chain(unaddressed).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub(in crate::observation) fn scrapes(&self) -> impl Iterator<Item = Scrape> {
        self.environment.prometheus.iter().map(|scrape| Scrape { timeout: scrape.timeout.or(self.document.timeout), ..scrape.clone() })
    }
}

impl Collector<'_> {
    pub(in crate::observation) async fn sample(&self) {
        let (Collecting { sources, endpoints, .. }, Monitor { backend, environment, host, stores, period, .. }) = (self.collecting, self.settings);
        let (docker, scraper) = (OnceLock::new(), Scraper::new(USER_AGENT));
        let sampling = ticks(*period).take_until(self.stop.cancelled()).for_each(async |_| {
            let sampler = Sampler {
                machine: Machine::LOCAL,
                project: &self.project,
                entrance: Cow::Borrowed(&self.project),
                identity: self.identity.clone(),
                parallel: self.parallel,
                until: Some(Instant::now() + *period),
            };
            let connected =
                docker.get_or_try_init(|| Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref())).map(|docker| docker.project(&self.project, self.parallel))).cloned().map_err(DeploymentError::from);
            let endpoints = endpoints.get(..).filter(|_| self.turns.is_first(stores.iter().map(|store| store.on.name()))).unwrap_or_default();
            let sampling = join(Box::pin(sampler.sample(connected, sources)), sampler.endpoints(&scraper, endpoints));
            let Some((readings, prometheus)) = self.stop.run_until_cancelled(sampling).await else { return };
            let collection = Collection { namespace: backend.clone(), environment: environment.clone(), machines: [(host.clone(), readings)].into(), prometheus };
            if let Err(error) = collection.retain(self.recorder, Timestamp::now()).await {
                tracing::warn!(%error, "Could not retain telemetry sample");
            }
        });
        sampling.await;
    }
}
