use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::sync::OnceLock;

use futures::StreamExt;
use futures::future::join;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::View;
use zirbana::app::process::Lifecycle;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::telemetry::Scrape;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host};
use zirbana_machine::Machine;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::prometheus::{Scraper, Target};

use super::databases::Databases;
use super::routes::Route;
use super::{Collection, Daemons, Reading, Sampler, Source, Subject, USER_AGENT, failures};
use crate::definition::disclosure::Withheld;
use crate::host::each;
use crate::observation::collection::Collector;
use crate::observation::duties::HostDuties;
use crate::observation::monitoring::Monitor;
use crate::observation::ticks;
use crate::operator::Context;
use crate::services::hosted::managed;
use crate::state::Snapshot;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Sources {
    pub(super) databases: Databases,
    pub(in crate::observation) daemons: Daemons,
    pub(super) routes: Vec<Route>,
}

impl Sources {
    pub(in crate::observation) fn placed(HostDuties { operator, placement, state, machine, .. }: &HostDuties<'_>, daemons: Daemons) -> Self {
        let ordered = placement.resources.instances.iter().filter(|instance| managed(instance).is_some()).map(|instance| instance.address().child(Segment::Runtime));
        let routes = placement.entrances.get(*machine).map_or_default(|_| Route::declared(operator.environment, &placement.routes));
        Self { databases: Databases::new(operator, state, Some(machine), ordered), daemons, routes }
    }

    pub(super) async fn recorded(sampler: &Sampler<'_>, context: &Context<'_>, state: &Snapshot, on: Option<&Id<{ Kind::Machine }>>) -> (Self, Vec<Reading>) {
        let (daemons, unlisted) = Box::pin(sampler.installed(context)).await;
        let entered = on.and_then(|machine| state.entrance(machine)).map(|_| &context.view);
        let routes = Route::declared(context.environment, entered.into_iter().flat_map(View::routes));
        let unaddressed = DeploymentError::all(entered.into_iter().flat_map(View::unaddressed).cloned().map(DeploymentError::from)).err().map(|error| sampler.subject([]).failed(Source::Route, error));
        (Self { databases: Databases::new(context, state, on, []), daemons, routes }, unlisted.into_iter().chain(unaddressed).collect())
    }
}

impl From<Daemons> for Sources {
    fn from(daemons: Daemons) -> Self { Self { daemons, ..Self::default() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub(in crate::observation) fn scrapes(&self) -> impl Iterator<Item = Scrape> {
        self.environment.prometheus.iter().map(|scrape| Scrape { timeout: scrape.timeout.or(self.document.timeout), ..scrape.clone() })
    }
}

impl Sampler<'_> {
    pub(super) async fn endpoints(&self, scraper: &Scraper, targets: &[Scrape]) -> Vec<Reading> {
        const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
        let scraping = each(targets, self.parallel, async |scrape| {
            let identity = ServiceIdentity { name: Some(scrape.service.to_string()), instance: Some(scrape.target().to_owned()), ..self.identity.clone() };
            let subject = Subject::new(identity, [KeyValue::new("collection.target", scrape.identity())]);
            let attributes = Attributes::from(subject.resource().chain([Source::Prometheus.label()])).0;
            let limit = Duration::from(scrape.timeout.unwrap_or(Lifecycle::START_TIMEOUT));
            let within = self.until.map_or(limit, |until| limit.min(until.saturating_duration_since(Instant::now())));
            match scraper.scrape(scrape.endpoint.as_ref(), within, scrape.maximum.map_or(LIMIT, |size| size.0), Target { attributes, .. }).await {
                Ok(exposed) => Reading { failure: failures(&exposed.errors), ..subject.measured(Source::Prometheus, exposed.batch) },
                Err(error) => {
                    let operation = format!("scrape {}", Withheld::from(scrape.endpoint.clone()));
                    subject.failed(Source::Prometheus, DeploymentError::reported(FailureClass::Unavailable, error).during(operation))
                }
            }
        });
        scraping.await
    }
}

impl Collector<'_> {
    pub(in crate::observation) async fn sample(&self) {
        let Self { sources, settings, project, identity, parallel, .. } = self;
        let (docker, scraper) = (OnceLock::new(), Scraper::new(USER_AGENT));
        let (Monitor { backend, environment, host, collection, endpoints, .. }, period) = (settings, settings.period());
        let sampling = ticks(period).take_until(self.stop.cancelled()).for_each(async |_| {
            let sampler = Sampler { machine: Machine::LOCAL, project, entrance: Cow::Borrowed(project), identity: identity.clone(), parallel: *parallel, until: Some(Instant::now() + period) };
            let connected = docker.get_or_try_init(|| Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref())).map(|docker| docker.project(project, *parallel))).cloned().map_err(DeploymentError::from);
            let endpoints = endpoints.get(..).filter(|_| self.turns.is_first(collection.stores.iter().map(|store| store.on.name()))).unwrap_or_default();
            let sampling = join(Box::pin(sampler.sample(connected, sources)), sampler.endpoints(&scraper, endpoints));
            let Some((readings, prometheus)) = self.stop.run_until_cancelled(sampling).await else { return };
            let collection = Collection { namespace: backend.clone(), environment: environment.clone(), machines: [(host.clone(), readings)].into(), prometheus };
            if let Err(error) = collection.retain(&self.store, Timestamp::now()).await {
                tracing::warn!(%error, "Could not retain telemetry sample");
            }
        });
        sampling.await;
    }
}
