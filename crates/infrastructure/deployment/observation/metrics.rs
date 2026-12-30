use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::ResourceLogs;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics};
use opentelemetry_proto::transform::common::tonic::Attributes;
use serde::{Serialize, Serializer};
use serde_with::{serde_as, skip_serializing_none};
use tokio::time::{Instant, timeout_at};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::statistics::ContainerUsage;
use zirbana_docker::{Docker, Project};
use zirbana_machine::{Machine, MachineError, facts};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample};
use zirbana_telemetry::metrics::{Instrument, Point, Series, metrics, number, points};
use zirbana_telemetry::prometheus::Scraper;
use zirbana_telemetry::signals::{resource_logs, resource_metrics, text};
use zirbana_telemetry::{Batch, ServiceIdentity};

use self::sources::scrapes;
use super::{Recorder, failure};
use crate::DeploymentError;
use crate::definition::target::Target;
use crate::errors::ErrorReport;
use crate::errors::class::FailureClass;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;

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
    #[must_use]
    pub fn has_failures(&self) -> bool { self.attempts().flat_map(Attempt::readings).any(|reading| reading.failure.is_some()) }

    pub(crate) fn subject(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    pub(crate) async fn retain(&self, recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> { retain(self.attempts(), recorder, received).await }

    fn attempts(&self) -> impl Iterator<Item = Attempt<'_>> { self.machines.values().map(Attempt::from).chain(self.prometheus.iter().map(Attempt::from)) }
}

impl fmt::Display for Collection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(name, sample)| {
            writeln!(out, "Machine {name}")?;
            Attempt::from(sample).readings().try_for_each(|reading| write!(out, "{reading}"))
        })?;
        self.prometheus.iter().try_for_each(|reading| write!(out, "{reading}"))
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

    fn reading<S, E>(&self, source: &'static str, outcome: Result<S, E>) -> Reading
    where
        Sample: From<S>,
        Arc<DeploymentError>: From<E>,
    {
        outcome.map_or_else(|error| self.failed(source, error), |sample| self.measured(source, sample))
    }

    fn measured(&self, source: &'static str, sample: impl Into<Sample>) -> Reading { Reading { subject: self.clone(), source, sample: Some(sample.into()), failure: None } }

    fn failed(&self, source: &'static str, error: impl Into<Arc<DeploymentError>>) -> Reading { Reading { subject: self.clone(), source, sample: None, failure: Some(error.into()) } }

    fn gauge(&self, name: &'static str, unit: &'static str, value: Value) -> Vec<Metric> {
        metrics([Series { time: self.observed, start: None, name, unit, instrument: Instrument::Gauge }.point(value, [])])
    }

    fn resource(&self) -> impl Iterator<Item = KeyValue> { self.identity.attributes().chain(self.attributes.iter().cloned()) }
}

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct Reading {
    #[serde(flatten)]
    subject: Subject,
    source: &'static str,
    sample: Option<Sample>,
    #[serde_as(serialize_as = "Option<ErrorReport>")]
    #[schemars(with = "Option<String>")]
    failure: Option<Arc<DeploymentError>>,
}

impl Reading {
    fn metrics(&self) -> impl Iterator<Item = ResourceMetrics> {
        let source = self.subject.resource().chain([KeyValue::new("collection.source", self.source)]);
        let status = resource_metrics(source, self.subject.gauge("collection.success", "1", number(self.failure.is_none().into())));
        self.sample.iter().flat_map(|sample| sample.metrics(&self.subject)).chain([status])
    }

    fn log(&self) -> Option<ResourceLogs> {
        let record = failure(self.source, self.subject.observed, Report::new(self.failure.as_ref()?));
        Some(resource_logs(self.subject.resource(), vec![record]))
    }
}

impl fmt::Display for Reading {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { subject: Subject { identity, attributes, observed }, source, sample, failure } = self;
        let details = attributes.iter().map(|attribute| format!("{}={}", attribute.key, attribute.value.as_str()));
        writeln!(out, "{} at {observed}", chain!([(*source).to_owned()], identity.name.clone(), details).format(" "))?;
        sample.iter().try_for_each(|measured| write!(out, "{measured}"))?;
        failure.iter().try_for_each(|error| writeln!(out, "  failed: {}", Report::new(error)))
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

// --- [ATTEMPTS]

#[derive(Clone, Copy)]
struct Attempt<'sample> {
    marker: &'sample Reading,
    others: &'sample [Reading],
}

impl<'sample> From<&'sample MachineSample> for Attempt<'sample> {
    fn from(MachineSample { host, readings }: &'sample MachineSample) -> Self { Self { marker: host, others: readings } }
}

impl<'sample> From<&'sample Reading> for Attempt<'sample> {
    fn from(marker: &'sample Reading) -> Self { Self { marker, others: &[] } }
}

impl<'sample> Attempt<'sample> {
    fn readings(self) -> impl Iterator<Item = &'sample Reading> { iter::once(self.marker).chain(self.others) }

    async fn retain(self, recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
        let Reading { subject, source, .. } = self.marker;
        let stored = recorder.record(&self.readings().flat_map(Reading::metrics).collect(), received).await;
        let lost = stored.err().map(|error| subject.failed(source, error.during(format!("retain the {source} sample of {}", subject.identity))));
        let marked = recorder.record(&lost.iter().flat_map(Reading::metrics).collect(), received).await;
        let logged = recorder.record(&self.readings().chain(&lost).filter_map(Reading::log).collect(), received).await;
        DeploymentError::all(chain!(lost.and_then(|reading| reading.failure).map(DeploymentError::from), marked.err(), logged.err()))
    }
}

// --- [SAMPLING]

#[derive(Clone, Copy)]
struct Sampling {
    parallel: NonZero<usize>,
    until: Option<Instant>,
}

impl Sampling {
    fn deadline(&self) -> Instant {
        let ordinary = Instant::now() + Duration::from(Ready::within());
        self.until.map_or(ordinary, |until| until.min(ordinary))
    }

    async fn within<T, E>(&self, operation: &'static str, work: impl Future<Output = Result<T, E>>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        Ok(timeout_at(self.deadline(), work).await.map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error).during(operation))??)
    }
}

struct Sampler<'run> {
    machine: Machine,
    project: &'run Project,
    identity: ServiceIdentity,
    sampling: Sampling,
}

impl Sampler<'_> {
    fn subject(&self, attributes: impl IntoIterator<Item = KeyValue>) -> Subject { Subject::new(self.identity.clone(), attributes) }

    async fn sample(&self, attempted: Timestamp, docker: impl Future<Output = Result<Docker, DeploymentError>>, sources: &Sources) -> MachineSample {
        let contained = async {
            match docker.await {
                Ok(docker) => {
                    let (containers, queues, ingress) =
                        tokio::join!(Box::pin(self.containers(&docker, &sources.servers)), self.queues(&docker, sources), Box::pin(self.ingress(&docker, &sources.routes)));
                    chain!(containers, queues, ingress).collect()
                }
                Err(error) => vec![self.subject([]).failed("docker", error)],
            }
        };
        let supervised = async {
            let restarts = self.restarts(&sources.daemons).await;
            (self.daemons(&sources.daemons, restarts.as_ref().ok()).await, self.restarted(restarts))
        };
        let (host, contained, hosted, (daemons, restarts), certificates) =
            tokio::join!(self.host(attempted), Box::pin(contained), self.hosted(&sources.hosted), Box::pin(supervised), self.edge_certificates(&sources.routes));
        MachineSample { host, readings: chain!(contained, hosted, daemons, restarts, certificates).collect() }
    }

    async fn host(&self, attempted: Timestamp) -> Reading {
        let observing = async {
            let facts = Box::new(facts::Host::observe(&self.machine).await?);
            Ok::<_, MachineError>(HostSample { observed: Timestamp::now(), facts })
        };
        let observed = self.sampling.within("sample machine host", observing).await;
        let unread = failures(observed.iter().flat_map(|sample| sample.facts.failures()));
        let reading = Subject { observed: attempted, ..self.subject([]) }.reading("host", observed);
        Reading { failure: reading.failure.or(unread), ..reading }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(crate) fn machine_service(namespace: &Name, environment: &Name, host: Option<&Name>) -> ServiceIdentity {
    ServiceIdentity { namespace: Some(namespace.to_string()), environment: Some(environment.to_string()), host: host.map(ToString::to_string), ..ServiceIdentity::default() }
}

fn failures(errors: impl IntoIterator<Item = impl Error>) -> Option<Arc<DeploymentError>> {
    DeploymentError::all(errors.into_iter().map(|error| DeploymentError::reported(FailureClass::Unavailable, Report::new(error).to_string()))).err().map(Arc::new)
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

async fn retain<'sample>(attempts: impl Iterator<Item = Attempt<'sample>>, recorder: Recorder<'_>, received: Timestamp) -> Result<(), DeploymentError> {
    let failed = stream::iter(attempts).filter_map(async |attempt| attempt.retain(recorder, received).await.err());
    DeploymentError::all(failed.collect::<Vec<_>>().await)
}

// --- [COLLECTION]

pub async fn collect(run: &Run, document: &Document, target: &Target, host: &Host) -> Result<Collection, DeploymentError> {
    let unlimited = run.unlimited();
    let sampling = Sampling { parallel: run.parallel, until: run.deadline() };
    let collecting = unlimited.bounded(async || {
        let namespace = document.backend.clone();
        let Some(environment) = target.environment(document)? else {
            let name = literal!(Name, LOCAL);
            let sample = Box::pin(local_machine(&unlimited, document, host, machine_service(&namespace, &name, Some(&name)), sampling)).await;
            return Ok(Collection { namespace, environment: name.clone(), machines: BTreeMap::from([(name, sample)]), prometheus: Vec::new() });
        };
        let (scraper, targets, collector) = (Scraper::new(USER_AGENT), scrapes(document, environment), machine_service(&namespace, environment.id.name(), None));
        let (machines, prometheus) = tokio::join!(remote_machines(&unlimited, document, environment, host, sampling), sampling.endpoints(&scraper, &collector, &targets));
        Ok(Collection { namespace, environment: environment.id.name().clone(), machines, prometheus })
    });
    collecting.await
}

async fn local_machine(run: &Run, document: &Document, host: &Host, identity: ServiceIdentity, sampling: Sampling) -> MachineSample {
    let operator = Operator::connecting(run, document, None, host);
    let sampler = Sampler { machine: Machine::LOCAL, project: &operator.project, identity, sampling };
    let (attempt, state) = (sampler.subject([]), sampling.within("read local service placements", operator.state()).await);
    let (state, unplaced) = state.map_or_else(|error| (Snapshot::default(), Some(attempt.failed("placements", error))), |placements| (placements, None));
    let (sources, unread) = Box::pin(Sources::recorded(&sampler, &operator, &state, None, Some(&host.home))).await;
    let docker = sampling.within("reach local Docker", operator.docker(None, &state));
    let sample = Box::pin(sampler.sample(attempt.observed, docker, &sources)).await;
    MachineSample { readings: chain!(sample.readings, unread, unplaced).collect(), ..sample }
}

async fn remote_machines(run: &Run, document: &Document, environment: &Environment, controller: &Host, sampling: Sampling) -> BTreeMap<Name, MachineSample> {
    let access = async {
        let operator = Operator::connecting(run, document, Some(environment), controller);
        let state = operator.state().await?;
        Ok::<_, DeploymentError>((operator, state))
    };
    let access = Box::pin(sampling.within("read machine access inputs", access)).await.map_err(Arc::new);
    let access = access.as_ref().map(|(operator, state)| (operator, operator.connections(environment), state));
    let sampled = each(environment.hosts(), sampling.parallel, async |machine| {
        let attempt = Subject::new(machine_service(&document.backend, environment.id.name(), Some(machine.id.name())), []);
        let reached = async {
            let (operator, connections, state) = access.as_ref().map_err(|error| Arc::clone(error))?;
            let connection = Box::pin(sampling.within("reach machine", connections.client(machine, state))).await.map_err(Arc::new)?;
            let docker = async { Ok::<_, DeploymentError>(Docker::connect(zirbana_docker::Host::from(&connection))?) };
            let sampler = Sampler { machine: Machine::from(connection.clone()), project: &operator.project, identity: attempt.identity.clone(), sampling };
            let (sources, unread) = Box::pin(Sources::recorded(&sampler, operator, state, Some(&machine.id), None)).await;
            let sample = Box::pin(sampler.sample(attempt.observed, docker, &sources)).await;
            Ok::<_, Arc<DeploymentError>>(MachineSample { readings: chain!(sample.readings, unread).collect(), ..sample })
        };
        let sample = Box::pin(reached).await.unwrap_or_else(|error| MachineSample { host: attempt.failed("host", error), readings: Vec::new() });
        (machine.id.name().clone(), sample)
    });
    sampled.await.into_iter().collect()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::daemons::Daemons;
pub(crate) use self::sources::Sources;
