use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;

use bytesize::ByteSize;
use futures::FutureExt;
use futures::future::join_all;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::ResourceLogs;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics};
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::{Serialize, Serializer};
use serde_with::skip_serializing_none;
use tokio::time::{Instant, timeout_at};
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana_docker::statistics::ContainerUsage;
use zirbana_docker::{Project, ProjectClient};
use zirbana_machine::{Machine, facts};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::statistics::ServerSample;
use zirbana_telemetry::metrics::{Instrument, Observation, Point, metrics, number, points};
use zirbana_telemetry::prometheus::Scraper;
use zirbana_telemetry::signals::{resource_logs, resource_metrics, text};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::{Recorder, Source};
use crate::host::{boxed, each};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod containers;
mod daemons;
mod databases;
mod endpoints;
mod routes;
mod sources;

// --- [VALUES] --------------------------------------------------------------------------

const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Collection {
    namespace: Name,
    environment: Name,
    machines: BTreeMap<Name, Vec<Reading>>,
    prometheus: Vec<Reading>,
}

impl Collection {
    pub fn has_failures(&self) -> bool { self.batches().flatten().any(|reading| reading.failure.is_some()) }

    pub(super) async fn retain(&self, recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
        DeploymentError::settled(self.batches().map(|readings| retain(readings, recorder, received))).await
    }

    fn batches(&self) -> impl Iterator<Item = &[Reading]> { self.machines.values().map(Vec::as_slice).chain(self.prometheus.chunks(1)) }
}

impl fmt::Display for Collection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(name, readings)| write!(out, "Machine {name}\n{}", readings.iter().format("")))?;
        write!(out, "{}", self.prometheus.iter().format(""))
    }
}

// --- [READINGS]

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
struct Subject {
    #[serde(flatten)]
    identity: ServiceIdentity,
    #[serde(serialize_with = "attributes", skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<serde_json::Value>")]
    attributes: Vec<KeyValue>,
    #[schemars(with = "String")]
    observed: Timestamp,
}

impl Subject {
    fn new(identity: ServiceIdentity, attributes: impl IntoIterator<Item = KeyValue>) -> Self { Self { identity, attributes: attributes.into_iter().collect(), observed: Timestamp::now() } }

    fn reading<S, E>(&self, source: Source, outcome: Result<S, E>) -> Reading
    where
        Sample: From<S>,
        DeploymentError: From<E>,
    {
        outcome.map_or_else(|error| self.failed(source, error), |sample| self.measured(source, sample))
    }

    fn measured(&self, source: Source, sample: impl Into<Sample>) -> Reading { Reading { subject: self.clone(), source, sample: Some(sample.into()), failure: None } }

    fn failed(&self, source: Source, error: impl Into<DeploymentError>) -> Reading { Reading { subject: self.clone(), source, sample: None, failure: Some(error.into()) } }

    fn metrics(&self, readings: impl IntoIterator<Item = (&'static str, &'static str, Instrument, Option<Value>)>) -> Vec<Metric> {
        metrics(Observation { time: self.observed, start: None }.points([], readings))
    }

    fn resource(&self) -> impl Iterator<Item = KeyValue> { self.identity.attributes().chain(self.attributes.iter().cloned()) }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct Reading {
    #[serde(flatten)]
    subject: Subject,
    source: Source,
    sample: Option<Sample>,
    failure: Option<DeploymentError>,
}

impl Reading {
    fn metrics(&self) -> impl Iterator<Item = ResourceMetrics> {
        let source = self.subject.resource().chain([self.source.label()]);
        let status = resource_metrics(source, self.subject.metrics([("collection.success", "1", Instrument::Gauge, Some(number(self.failure.is_none().into())))]));
        self.sample.iter().flat_map(|sample| sample.metrics(&self.subject)).chain([status])
    }

    fn log(&self) -> Option<ResourceLogs> {
        let record = self.source.failure(self.subject.observed, self.failure.as_ref()?);
        Some(resource_logs(self.subject.resource(), vec![record]))
    }
}

impl fmt::Display for Reading {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { subject: Subject { identity, attributes, observed }, source, sample, failure } = self;
        let details = attributes.iter().map(|attribute| format!("{}={}", attribute.key, attribute.value.as_str()));
        writeln!(out, "{} at {observed}", chain!([source.to_string()], identity.name.clone(), details).format(" "))?;
        sample.iter().try_for_each(|measured| write!(out, "{measured}"))?;
        failure.iter().try_for_each(|failure| writeln!(out, "  failed: {failure}"))
    }
}

#[derive(Debug, Serialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Sample {
    #[from(facts::Host)]
    #[display("  {_0}\n")]
    Host(Box<facts::Host>),
    #[from]
    #[display("  {_0} listed\n")]
    Listing(usize),
    #[from(ContainerUsage)]
    Container(Box<ContainerUsage>),
    #[from(ServerSample)]
    Postgres(Box<ServerSample>),
    #[from]
    Pooler(PoolerSample),
    #[from]
    KeyValue(zirbana_valkey::ServerSample),
    #[from]
    #[display("  {} points\n", _0.record_count())]
    Exposition(Batch),
    #[from]
    #[display("{}", listed(_0))]
    Metrics(#[schemars(with = "Vec<serde_json::Value>")] Vec<Metric>),
}

impl Sample {
    fn metrics(&self, subject: &Subject) -> Vec<ResourceMetrics> {
        let metrics = match self {
            Self::Exposition(Batch::Metrics(exposed)) => return exposed.resource_metrics.clone(),
            Self::Exposition(Batch::Logs(_) | Batch::Traces(_)) | Self::Listing(_) => Vec::new(),
            Self::Host(facts) => facts.metrics(subject.observed).collect(),
            Self::Container(usage) => usage.metrics().collect(),
            Self::Postgres(server) => server.metrics().collect(),
            Self::Pooler(pools) => pools.metrics().collect(),
            Self::KeyValue(server) => server.metrics().collect(),
            Self::Metrics(metrics) => metrics.clone(),
        };
        (!metrics.is_empty()).then(|| resource_metrics(subject.resource(), metrics)).into_iter().collect()
    }
}

// --- [SAMPLING]

struct Sampler<'run> {
    machine: Machine,
    project: &'run Project,
    entrance: Cow<'run, Project>,
    identity: ServiceIdentity,
    parallel: NonZero<usize>,
    until: Option<Instant>,
}

impl Sampler<'_> {
    fn subject(&self, attributes: impl IntoIterator<Item = KeyValue>) -> Subject { Subject::new(self.identity.clone(), attributes) }

    fn deadline(&self) -> Instant {
        let ordinary = Instant::now() + Duration::from(Ready::within());
        self.until.map_or(ordinary, |until| until.min(ordinary))
    }

    async fn within<T, E>(&self, source: Source, work: impl Future<Output = Result<T, E>>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        Ok(timeout_at(self.deadline(), work).await.map_err(|error| DeploymentError::reported(FailureClass::Unavailable, error).during(format!("sample {source}")))??)
    }

    async fn attempt<T, E>(&self, source: Source, work: impl Future<Output = Result<T, E>>) -> (Source, Result<Sample, DeploymentError>)
    where
        Sample: From<T>,
        DeploymentError: From<E>,
    {
        (source, self.within(source, work).await.map(Sample::from))
    }

    async fn sample(&self, docker: Result<ProjectClient, DeploymentError>, sources: &Sources) -> Vec<Reading> {
        let (docker, unreached) = docker.map_or_else(|error| (None, Some(self.subject([]).failed(Source::Docker, error))), |docker| (Some(docker), None));
        let contained = docker.iter().flat_map(|docker| {
            [self.containers(docker, &sources.servers).boxed_local(), self.queues(docker, &sources.servers, &sources.queues).boxed_local(), self.ingress(docker, &sources.routes).boxed_local()]
        });
        let beside = [self.hosted(&sources.hosted).boxed_local(), self.supervised(&sources.daemons).boxed_local(), self.edge_certificates(&sources.routes).boxed_local()];
        let (host, readings) = tokio::join!(self.host(), join_all(contained.chain(beside)));
        chain!([host], unreached, readings.into_iter().flatten()).collect()
    }

    async fn host(&self) -> Reading {
        let attempted = self.subject([]);
        let facts = self.within(Source::Host, facts::Host::observe(&self.machine)).await;
        let unread = failures(facts.iter().flat_map(facts::Host::failures));
        let reading = attempted.reading(Source::Host, facts);
        Reading { failure: reading.failure.or(unread), ..reading }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

async fn retain(readings: &[Reading], recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
    let stored = recorder.record(&readings.iter().flat_map(Reading::metrics).collect(), received).await;
    let lost = readings.first().zip(stored.err()).map(|(Reading { subject, source, .. }, error)| {
        let retaining = format!("retain the {source} sample of {}", subject.identity);
        subject.failed(*source, error.during(retaining))
    });
    let marked = recorder.record(&lost.iter().flat_map(Reading::metrics).collect(), received).await;
    let logged = recorder.record(&readings.iter().chain(&lost).filter_map(Reading::log).collect(), received).await;
    DeploymentError::all(chain!(lost.and_then(|reading| reading.failure), marked.err(), logged.err()))
}

fn failures(errors: impl IntoIterator<Item = impl Error>) -> Option<DeploymentError> {
    DeploymentError::all(errors.into_iter().map(|error| DeploymentError::reported(FailureClass::Unavailable, Report::new(error).to_string()))).err()
}

fn attributes<S: Serializer>(attributes: &[KeyValue], serializer: S) -> Result<S::Ok, S::Error> { Attributes::from(attributes.iter().cloned()).0.serialize(serializer) }

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "A number of bytes is whole and above zero")]
fn listed(metrics: &[Metric]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        metrics.iter().flat_map(points).flat_map(Point::readings).try_for_each(|reading| {
            let labels = reading.point.attributes.iter().filter_map(|attribute| text(reading.point.attributes, &attribute.key)).map(str::to_owned);
            let (value, unit) = match (reading.value, reading.unit) {
                (Some(bytes), "By") => (ByteSize(bytes as u64).to_string(), None),
                (value, unit) => (value.map_or_else(|| "unknown".to_owned(), |value| value.to_string()), Some(unit.to_owned()).filter(|unit| unit != "1")),
            };
            writeln!(out, "  {} {}", reading.name, chain!(labels, [value], unit).format(" "))
        })
    })
}

// --- [COLLECTION]

impl Context<'_> {
    pub async fn sample(&self) -> Result<Collection, DeploymentError> {
        let (until, unlimited, name) = (self.run.deadline(), self.run.unlimited(), self.name());
        let (context, scraper) = (self.with_run(&unlimited), Scraper::new(USER_AGENT));
        let sampling = unlimited.bounded(async || {
            let (sampler, scrapes) = (context.sampler(None, until), context.scrapes().collect::<Vec<_>>());
            let state = sampler.within(Source::Placements, context.state()).await;
            let hosts = chain!(context.environment.is_local().then_some(None), context.environment.hosts().map(Some));
            let sampling = each(hosts, self.run.parallel, async |machine| {
                let host = machine.map_or(name, |machine| machine.id.name());
                (host.clone(), boxed(|| context.sample_host(host, machine, &state, until)).await)
            });
            let (machines, prometheus) = tokio::join!(sampling, sampler.endpoints(&scraper, &scrapes));
            Ok::<_, DeploymentError>(Collection { namespace: self.document.backend.clone(), environment: name.clone(), machines: machines.into_iter().collect(), prometheus })
        });
        sampling.await
    }

    fn sampler(&self, host: Option<&Name>, until: Option<Instant>) -> Sampler<'_> {
        let identity = ServiceIdentity { host: host.map(ToString::to_string), ..self.origin() };
        Sampler { machine: Machine::LOCAL, project: &self.project, entrance: self.entrance(), identity, parallel: self.run.parallel, until }
    }

    async fn sample_host(&self, host: &Name, declared: Option<&zirbana::machine::Machine>, state: &Result<Snapshot, DeploymentError>, until: Option<Instant>) -> Vec<Reading> {
        let (sampler, unrecorded) = (self.sampler(Some(host), until), Snapshot::default());
        let attempted = sampler.subject([]);
        let connecting = async {
            let Some((operator, machine)) = self.to_operator().zip(declared) else { return Ok(None) };
            Ok::<_, DeploymentError>(Some(operator.client(machine, state.as_ref().map_err(DeploymentError::clone)?).await?))
        };
        let connection = match sampler.within(Source::Host, connecting).await {
            Ok(connection) => connection,
            Err(error) => return vec![attempted.failed(Source::Host, error)],
        };
        let docker = match &connection {
            Some(connection) => self.engine(connection),
            None => sampler.within(Source::Docker, self.local_docker()).await,
        };
        let sampler = Sampler { machine: connection.map_or(Machine::LOCAL, Machine::from), ..sampler };
        let (sources, unread) = Sources::recorded(&sampler, self, state.as_ref().unwrap_or(&unrecorded), declared.map(|machine| &machine.id)).await;
        let unplaced = state.as_ref().err().map(|failure| attempted.failed(Source::Placements, failure.clone()));
        chain!(sampler.sample(docker, &sources).await, unread, unplaced).collect()
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::daemons::Daemons;
pub use self::sources::Sources;
