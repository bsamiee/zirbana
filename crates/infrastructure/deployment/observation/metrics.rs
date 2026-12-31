use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::join_all;
use futures::{FutureExt, StreamExt, stream};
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
use zirbana::reference::{Id, Kind};
use zirbana_docker::statistics::ContainerUsage;
use zirbana_docker::{Project, ProjectClient};
use zirbana_machine::{Machine, MachineError, facts};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample};
use zirbana_telemetry::metrics::{Instrument, Observation, Point, metrics, number, points};
use zirbana_telemetry::prometheus::Scraper;
use zirbana_telemetry::signals::{resource_logs, resource_metrics, text};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::{Recorder, Source};
use crate::host::{boxed, each};
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::{DeploymentError, Failure, FailureClass};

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
    machines: BTreeMap<Name, MachineSample>,
    prometheus: Vec<Reading>,
}

impl Collection {
    pub fn has_failures(&self) -> bool { self.attempts().flat_map(|(first, others)| iter::once(first).chain(others)).any(|reading| reading.failure.is_some()) }

    pub(super) async fn retain(&self, recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
        let failed = stream::iter(self.attempts()).filter_map(async |(first, others)| first.retain(others, recorder, received).await.err());
        DeploymentError::all(failed.collect::<Vec<_>>().await)
    }

    fn attempts(&self) -> impl Iterator<Item = (&Reading, &[Reading])> {
        let machines = self.machines.values().map(|MachineSample { host, readings }| (host, readings.as_slice()));
        machines.chain(self.prometheus.iter().map(|reading| (reading, <&[Reading]>::default())))
    }
}

impl fmt::Display for Collection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(name, MachineSample { host, readings })| write!(out, "Machine {name}\n{host}{}", readings.iter().format("")))?;
        write!(out, "{}", self.prometheus.iter().format(""))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct MachineSample {
    host: Reading,
    readings: Vec<Reading>,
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
        Failure: From<E>,
    {
        outcome.map_or_else(|error| self.failed(source, error), |sample| self.measured(source, sample))
    }

    fn measured(&self, source: Source, sample: impl Into<Sample>) -> Reading { Reading { subject: self.clone(), source, sample: Some(sample.into()), failure: None } }

    fn failed(&self, source: Source, error: impl Into<Failure>) -> Reading { Reading { subject: self.clone(), source, sample: None, failure: Some(error.into()) } }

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
    failure: Option<Failure>,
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

    async fn retain(&self, others: &[Self], recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
        let Self { subject, source, .. } = self;
        let readings = || iter::once(self).chain(others);
        let stored = recorder.record(&readings().flat_map(Self::metrics).collect(), received).await;
        let lost = stored.err().map(|error| subject.failed(*source, error.during(format!("retain the {source} sample of {}", subject.identity))));
        let marked = recorder.record(&lost.iter().flat_map(Self::metrics).collect(), received).await;
        let logged = recorder.record(&readings().chain(&lost).filter_map(Self::log).collect(), received).await;
        DeploymentError::all(chain!(lost.and_then(|reading| reading.failure).map(DeploymentError::from), marked.err(), logged.err()))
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
    #[from]
    Host(HostSample),
    #[from]
    #[display("  {_0} listed\n")]
    Listing(usize),
    #[from(ContainerUsage)]
    Container(Box<ContainerUsage>),
    #[from(ServerSample)]
    Postgres(Box<ServerSample>),
    #[from]
    Databases(DatabaseSizes),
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

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("  {facts}\n")]
struct HostSample {
    #[schemars(with = "String")]
    observed: Timestamp,
    #[serde(flatten)]
    facts: Box<facts::Host>,
}

impl Sample {
    fn metrics(&self, subject: &Subject) -> Vec<ResourceMetrics> {
        let metrics = match self {
            Self::Exposition(Batch::Metrics(exposed)) => return exposed.resource_metrics.clone(),
            Self::Exposition(Batch::Logs(_) | Batch::Traces(_)) | Self::Listing(_) => Vec::new(),
            Self::Host(HostSample { observed, facts }) => facts.metrics(*observed).collect(),
            Self::Container(usage) => usage.metrics().collect(),
            Self::Postgres(server) => server.metrics().collect(),
            Self::Databases(sizes) => sizes.metrics().collect(),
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
        Ok(timeout_at(self.deadline(), work).await.map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error).during(format!("sample {source}")))??)
    }

    async fn attempt<T, E>(&self, source: Source, work: impl Future<Output = Result<T, E>>) -> (Source, Result<Sample, DeploymentError>)
    where
        Sample: From<T>,
        DeploymentError: From<E>,
    {
        (source, self.within(source, work).await.map(Sample::from))
    }

    async fn sample(&self, attempted: Timestamp, docker: Result<ProjectClient, DeploymentError>, sources: &Sources) -> MachineSample {
        let (docker, unreached) = docker.map_or_else(|error| (None, Some(self.subject([]).failed(Source::Docker, error))), |docker| (Some(docker), None));
        let contained = docker.iter().flat_map(|docker| {
            [self.containers(docker, &sources.servers).boxed_local(), self.queues(docker, &sources.servers, &sources.queues).boxed_local(), self.ingress(docker, &sources.routes).boxed_local()]
        });
        let beside = [self.hosted(&sources.hosted).boxed_local(), self.supervised(&sources.daemons).boxed_local(), self.edge_certificates(&sources.routes).boxed_local()];
        let (host, readings) = tokio::join!(self.host(attempted), join_all(contained.chain(beside)));
        MachineSample { host, readings: unreached.into_iter().chain(readings.into_iter().flatten()).collect() }
    }

    async fn sample_recorded(&self, context: &Context<'_>, state: &Snapshot, on: Option<&Id<{ Kind::Machine }>>, docker: Result<ProjectClient, DeploymentError>) -> MachineSample {
        let attempted = Timestamp::now();
        let (sources, unread) = Sources::recorded(self, context, state, on).await;
        let sample = self.sample(attempted, docker, &sources).await;
        MachineSample { readings: sample.readings.into_iter().chain(unread).collect(), ..sample }
    }

    async fn host(&self, attempted: Timestamp) -> Reading {
        let observing = async {
            let facts = Box::new(facts::Host::observe(&self.machine).await?);
            Ok::<_, MachineError>(HostSample { observed: Timestamp::now(), facts })
        };
        let observed = self.within(Source::Host, observing).await;
        let unread = failures(observed.iter().flat_map(|sample| sample.facts.failures()));
        let reading = Subject { observed: attempted, ..self.subject([]) }.reading(Source::Host, observed);
        Reading { failure: reading.failure.or(unread), ..reading }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(crate) fn machine_service(namespace: &Name, environment: &Name, host: Option<&Name>) -> ServiceIdentity {
    ServiceIdentity { namespace: Some(namespace.to_string()), environment: Some(environment.to_string()), host: host.map(ToString::to_string), ..ServiceIdentity::default() }
}

fn failures(errors: impl IntoIterator<Item = impl Error>) -> Option<Failure> {
    DeploymentError::all(errors.into_iter().map(|error| DeploymentError::reported(FailureClass::Unavailable, Report::new(error).to_string()))).err().map(Failure::from)
}

fn attributes<S: Serializer>(attributes: &[KeyValue], serializer: S) -> Result<S::Ok, S::Error> { Attributes::from(attributes.iter().cloned()).0.serialize(serializer) }

fn listed(metrics: &[Metric]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        metrics.iter().flat_map(points).flat_map(Point::readings).try_for_each(|reading| {
            let labels = reading.point.attributes.iter().filter_map(|attribute| text(reading.point.attributes, &attribute.key)).map(str::to_owned);
            let value = reading.value.map_or_else(|| "unknown".to_owned(), |value| value.to_string());
            let unit = Some(reading.unit.to_owned()).filter(|unit| unit != "1");
            writeln!(out, "  {} {}", reading.name, chain!(labels, [value], unit).format(" "))
        })
    })
}

// --- [COLLECTION]

impl Context<'_> {
    pub async fn sample(&self) -> Result<Collection, DeploymentError> {
        let unlimited = self.run.unlimited();
        let (context, name) = (self.with_run(&unlimited), self.name());
        let sampling = unlimited.bounded(async || {
            let (machines, prometheus) = match context.to_operator() {
                None => (BTreeMap::from([(name.clone(), boxed(|| context.sample_here(self.run.deadline())).await)]), Vec::new()),
                Some(operator) => {
                    let (scraper, sampler) = (Scraper::new(USER_AGENT), context.sampler(Machine::LOCAL, None, self.run.deadline()));
                    let scrapes = operator.scrapes();
                    tokio::join!(operator.sample_machines(self.run.deadline()), sampler.endpoints(&scraper, &scrapes))
                }
            };
            Ok::<_, DeploymentError>(Collection { namespace: self.document.backend.clone(), environment: name, machines, prometheus })
        });
        sampling.await
    }

    fn sampler(&self, machine: Machine, host: Option<&Name>, until: Option<Instant>) -> Sampler<'_> {
        Sampler { machine, project: &self.project, identity: machine_service(&self.document.backend, &self.name(), host), parallel: self.run.parallel, until }
    }

    async fn sample_here(&self, until: Option<Instant>) -> MachineSample {
        let sampler = self.sampler(Machine::LOCAL, Some(&self.name()), until);
        let (state, unplaced) = match sampler.within(Source::Placements, self.state()).await {
            Ok(state) => (state, None),
            Err(error) => (Snapshot::default(), Some(sampler.subject([]).failed(Source::Placements, error))),
        };
        let docker = sampler.within(Source::Docker, self.docker(None, &state)).await;
        let sample = sampler.sample_recorded(self, &state, None, docker).await;
        MachineSample { readings: sample.readings.into_iter().chain(unplaced).collect(), ..sample }
    }
}

impl Operator<'_> {
    async fn sample_machines(&self, until: Option<Instant>) -> BTreeMap<Name, MachineSample> {
        let state = self.sampler(Machine::LOCAL, None, until).within(Source::Placements, self.state()).await.map_err(Failure::from);
        let sampled = each(self.environment.hosts(), self.run.parallel, async |machine| {
            let sampler = self.sampler(Machine::LOCAL, Some(machine.id.name()), until);
            let attempt = sampler.subject([]);
            let reached = async {
                let state = state.as_ref().map_err(Failure::clone)?;
                let connection = sampler.within(Source::Host, self.client(machine, state)).await?;
                let docker = self.engine(&connection);
                Ok::<_, Failure>(Sampler { machine: connection.into(), ..sampler }.sample_recorded(self, state, Some(&machine.id), docker).await)
            };
            let sample = boxed(|| reached).await.unwrap_or_else(|error| MachineSample { host: attempt.failed(Source::Host, error), readings: Vec::new() });
            (machine.id.name().clone(), sample)
        });
        sampled.await.into_iter().collect()
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::daemons::Daemons;
pub(crate) use self::sources::Sources;
