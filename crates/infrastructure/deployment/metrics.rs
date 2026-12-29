use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{ResourceLogs, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{SERVICE_INSTANCE_ID, SERVICE_NAME};
use reqwest::{Client, Url};
use serde::{Serialize, Serializer};
use serde_with::serde_as;
use tokio::time::{Instant, timeout_at};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::machine::Reach;
use zirbana::names::{Endpoint, Name};
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::{Docker, Project};
use zirbana_machine::{Machine, facts};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::prometheus::{FamilyError, scrape};
use zirbana_telemetry::signals::{log_record, resource_logs, resource_metrics, unix_nanos};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use self::containers::ContainerSamples;
use self::sources::Sources;
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Target;
use crate::report::{ErrorReport, Outcome};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod containers;
mod databases;
mod routes;
mod sources;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Collection {
    namespace: Name,
    environment: Name,
    machines: BTreeMap<Name, MachineSample>,
    prometheus: Vec<EndpointSample>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct MachineSample {
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<ContainerSamples>")]
    containers: Result<ContainerSamples, Arc<DeploymentError>>,
    #[serde_as(serialize_as = "Option<Outcome>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<zirbana_machine::facts::Reading<HostSample>>")]
    host: Option<Result<HostSample, Arc<DeploymentError>>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    readings: Vec<Reading>,
    #[schemars(with = "String")]
    attempted: Timestamp,
}

impl MachineSample {
    async fn observe(
        machine: &Machine,
        docker: impl Future<Output = Result<Docker, DeploymentError>>,
        project: &Project,
        (identity, attempted): (&ServiceIdentity, Timestamp),
        sources: &Sources,
        home: (Option<&Path>, Option<&str>),
        sampling: &Sampling,
    ) -> Self {
        let runtime = async {
            let docker = docker.await?;
            Ok::<_, DeploymentError>(tokio::join!(ContainerSamples::observe(&docker, project, &sources.record, sampling), sources.runtime(&docker, project, identity, sampling)))
        };
        let (runtime, host, services) = tokio::join!(Box::pin(runtime), sampling.within("sample machine host", HostSample::observe(machine)), sources.host(machine, home, project, identity, sampling));
        let (containers, observed) = runtime.unwrap_or_else(|error| (Err(error), Vec::new()));
        let readings = core::iter::chain(services, observed).collect();
        Self { containers: containers.map_err(Arc::new), host: Some(host.map_err(Arc::new)), readings, attempted }
    }

    fn has_failures(&self) -> bool {
        self.containers.as_ref().map_or(true, ContainerSamples::has_failures)
            || !matches!(&self.host, Some(Ok(host)) if host.failures().next().is_none())
            || self.readings.iter().any(|sample| sample.failure.is_some())
    }

    fn batch(&self, machine: &ServiceIdentity) -> SampleBatch {
        let docker = self.containers.as_ref().err().cloned();
        let host = match &self.host {
            Some(Ok(host)) => failures(host.failures()),
            Some(Err(error)) => Some(Arc::clone(error)),
            None => docker.clone(),
        };
        let [attempt, docker] =
            [("host", host), ("docker", docker)].map(|(source, failure)| Reading { identity: machine.clone(), source, observed: self.attempted, attributes: Vec::new(), metrics: Vec::new(), failure });
        let attempts = core::iter::once(docker).chain(self.containers.iter().flat_map(|held| held.attempts(machine)));
        let mut metrics = Vec::new();
        let mut logs = Vec::new();
        let mut read = |sample: &Reading| {
            metrics.extend(sample.values());
            metrics.push(sample.status());
            logs.extend(sample.failed());
        };
        attempts.for_each(|sample| read(&sample));
        self.readings.iter().for_each(read);
        metrics.extend(self.host.iter().flatten().filter_map(|held| resource(machine, [], held.facts.metrics(held.observed))));
        metrics.extend(self.containers.iter().flat_map(|held| container_metrics(machine, held)));
        SampleBatch { attempt, metrics, logs }
    }
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{facts}")]
struct HostSample {
    #[schemars(with = "String")]
    observed: Timestamp,
    #[serde(flatten)]
    facts: Box<facts::Host>,
}

impl HostSample {
    async fn observe(machine: &Machine) -> Result<Self, DeploymentError> {
        let facts = Box::new(facts::Host::observe(machine).await?);
        Ok(Self { observed: Timestamp::now(), facts })
    }

    fn failures(&self) -> impl Iterator<Item = &Arc<zirbana_machine::MachineError>> {
        let host = &self.facts;
        let activity = &host.activity;
        let readings = [
            host.distribution.0.as_ref().err(),
            host.boot_id.0.as_ref().err(),
            host.cpus.0.as_ref().err(),
            host.memory.0.as_ref().err(),
            host.load.0.as_ref().err(),
            activity.uptime_seconds.0.as_ref().err(),
            activity.cpu_seconds.0.as_ref().err(),
            activity.disks.0.as_ref().err(),
            activity.interfaces.0.as_ref().err(),
            activity.filesystems.0.as_ref().err(),
        ];
        readings.into_iter().chain(host.pressure.values().map(|value| value.0.as_ref().err())).flatten()
    }
}

// --- [READINGS]

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct EndpointSample {
    #[schemars(with = "String")]
    observed: Timestamp,
    identity: ServiceIdentity,
    target: String,
    endpoint: Withheld<Endpoint>,
    #[serde_as(serialize_as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Batch>")]
    outcome: Result<Batch, Arc<DeploymentError>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    refused: Vec<Arc<FamilyError>>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct Reading {
    #[serde(flatten)]
    identity: ServiceIdentity,
    source: &'static str,
    #[schemars(with = "String")]
    observed: Timestamp,
    #[serde(serialize_with = "reading_attributes", skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<serde_json::Value>")]
    attributes: Vec<KeyValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<serde_json::Value>")]
    metrics: Vec<Metric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde_as(serialize_as = "Option<ErrorReport>")]
    #[schemars(with = "Option<String>")]
    failure: Option<Arc<DeploymentError>>,
}

impl Reading {
    fn new(identity: ServiceIdentity, source: &'static str, observed: Timestamp, attributes: impl IntoIterator<Item = KeyValue>, outcome: Result<Vec<Metric>, Arc<DeploymentError>>) -> Self {
        let (metrics, failure) = outcome.map_or_else(|error| (Vec::new(), Some(error)), |metrics| (metrics, None));
        Self { identity, source, observed, attributes: attributes.into_iter().collect(), metrics, failure }
    }

    fn status(&self) -> ResourceMetrics {
        let metric = Series { time: self.observed, start: None, name: "collection.success", unit: "1", instrument: Instrument::Gauge };
        let recorded = self.identity.attributes().chain(self.attributes.iter().cloned()).chain([KeyValue::new("collection.source", self.source)]);
        resource_metrics(recorded, metrics([metric.point(number(self.failure.is_none().into()), [])]))
    }

    fn failed(&self) -> Option<ResourceLogs> {
        let message = Report::new(self.failure.as_ref()?).to_string();
        let record = log_record(self.observed, SeverityNumber::Error, "collection.failed", message, [KeyValue::new("collection.source", self.source)]);
        let record = opentelemetry_proto::tonic::logs::v1::LogRecord { observed_time_unix_nano: unix_nanos(self.observed), ..record };
        Some(resource_logs(self.identity.attributes().chain(self.attributes.iter().cloned()), vec![record]))
    }

    fn values(&self) -> Option<ResourceMetrics> { resource(&self.identity, self.attributes.iter().cloned(), self.metrics.iter().cloned()) }
}

impl EndpointSample {
    fn batch(&self) -> SampleBatch {
        let failure = self.outcome.as_ref().err().cloned().or_else(|| failures(&self.refused));
        let attempt = Reading::new(self.identity.clone(), "prometheus", self.observed, [KeyValue::new("collection.target", self.target.clone())], failure.map_or_else(|| Ok(Vec::new()), Err));
        let metrics = match &self.outcome {
            Ok(Batch::Metrics(batch)) => batch.resource_metrics.clone(),
            _ => Vec::new(),
        };
        SampleBatch { attempt, metrics, logs: Vec::new() }
    }
}

// --- [RETENTION]

struct SampleBatch {
    attempt: Reading,
    metrics: Vec<ResourceMetrics>,
    logs: Vec<ResourceLogs>,
}

impl SampleBatch {
    async fn retain(self, store: &TelemetryStore, received: Timestamp, destinations: &[&str]) -> Result<(), DeploymentError> {
        let Self { attempt, mut metrics, mut logs } = self;
        let save = async |batch: Batch| store.record(&batch, received, None, destinations).await.map(drop).map_err(DeploymentError::from);
        let batch = |resource_metrics| Batch::Metrics(ExportMetricsServiceRequest { resource_metrics });
        metrics.push(attempt.status());
        logs.extend(attempt.failed());
        let retained = match save(batch(metrics)).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let ServiceIdentity { host, name, instance, .. } = &attempt.identity;
                let message = format!("retain {} sample for {}", attempt.source, [host, name, instance].into_iter().flatten().format("/"));
                let failure = Arc::new(error.during(message));
                let rejected = Reading { failure: Some(Arc::clone(&failure)), ..attempt };
                logs.extend(rejected.failed());
                DeploymentError::cleaned::<()>(Err(failure.into()), save(batch(vec![rejected.status()])).await)
            }
        };
        let evidence = save(Batch::Logs(ExportLogsServiceRequest { resource_logs: logs })).await;
        crate::errors::both(retained, evidence).map(drop)
    }
}

// --- [COLLECTION]

impl Collection {
    #[must_use]
    pub fn has_failures(&self) -> bool { self.machines.values().any(MachineSample::has_failures) || self.prometheus.iter().any(|sample| sample.outcome.is_err() || !sample.refused.is_empty()) }

    pub(crate) fn subject(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    pub(crate) async fn retain(&self, store: &TelemetryStore, received: Timestamp, destinations: &[&str]) -> Result<(), DeploymentError> {
        let machines = self.machines.iter().map(|(name, sample)| sample.batch(&machine_service(&self.namespace, &self.environment, Some(name))));
        retain(store, destinations, received, machines, &self.prometheus).await
    }
}

impl fmt::Display for Collection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(name, sample)| {
            writeln!(out, "Machine {name}")?;
            match &sample.containers {
                Ok(samples) => write!(out, "{samples}"),
                Err(error) => writeln!(out, "  Metrics failed: {}", Report::new(error)),
            }?;
            sample.host.iter().try_for_each(|host| match host {
                Ok(host) => writeln!(out, "{host}"),
                Err(error) => writeln!(out, "host metrics failed: {}", Report::new(error)),
            })?;
            sample.readings.iter().try_for_each(|sample| {
                let service = sample.identity.name.as_deref().unwrap_or(sample.source);
                let details = sample.attributes.iter().format_with(" ", |attribute, write| write(&format_args!("{}={}", attribute.key, attribute.value.as_str())));
                match &sample.failure {
                    Some(error) => writeln!(out, "  {service} {details}: {}", Report::new(error)),
                    None => writeln!(out, "  {service} {details}: {} metrics at {}", sample.metrics.len(), sample.observed),
                }
            })
        })?;
        self.prometheus.iter().try_for_each(|EndpointSample { identity, endpoint, outcome, refused, .. }| {
            let service = identity.name.as_deref().unwrap_or_default();
            match outcome {
                Ok(_) => writeln!(out, "Prometheus {service} at {endpoint}"),
                Err(error) => writeln!(out, "Prometheus {service} at {endpoint} failed: {}", Report::new(error)),
            }?;
            refused.iter().try_for_each(|error| writeln!(out, "  {}", Report::new(error)))
        })
    }
}

// --- [DEADLINES]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RETENTION]

fn failures<'errors, E: core::error::Error + Send + Sync + 'static>(errors: impl IntoIterator<Item = &'errors Arc<E>>) -> Option<Arc<DeploymentError>> {
    DeploymentError::all(errors.into_iter().map(|error| DeploymentError::foreign(FailureClass::Unavailable, Arc::clone(error)))).err().map(Arc::new)
}

fn container_metrics(machine: &ServiceIdentity, samples: &ContainerSamples) -> impl Iterator<Item = ResourceMetrics> {
    samples.containers.iter().filter_map(move |(id, container)| resource(&container.identity(machine), container.attributes(&samples.project, id), container.metrics()))
}

fn resource(service: &ServiceIdentity, attributes: impl IntoIterator<Item = KeyValue>, metrics: impl Iterator<Item = Metric>) -> Option<ResourceMetrics> {
    let metrics = metrics.collect::<Vec<_>>();
    (!metrics.is_empty()).then(|| resource_metrics(service.attributes().chain(attributes), metrics))
}

fn reading_attributes<S: Serializer>(attributes: &[KeyValue], serializer: S) -> Result<S::Ok, S::Error> { Attributes::from(attributes.iter().cloned()).0.serialize(serializer) }

pub(crate) fn machine_service(namespace: &Name, environment: &Name, host: Option<&Name>) -> ServiceIdentity {
    ServiceIdentity { namespace: Some(namespace.to_string()), environment: Some(environment.to_string()), host: host.map(ToString::to_string), ..ServiceIdentity::default() }
}

async fn retain(store: &TelemetryStore, destinations: &[&str], received: Timestamp, machines: impl IntoIterator<Item = SampleBatch>, scrapes: &[EndpointSample]) -> Result<(), DeploymentError> {
    let batches = machines.into_iter().chain(scrapes.iter().map(EndpointSample::batch));
    let failed = stream::iter(batches).filter_map(async |batch| batch.retain(store, received, destinations).await.err());
    DeploymentError::all(failed.collect::<Vec<_>>().await)
}

// --- [SAMPLING]

pub async fn collect(run: &Run, document: &Document, target: &Target, host: &Host) -> Result<Collection, DeploymentError> {
    let unlimited = run.unlimited();
    let sampling = Sampling { parallel: run.parallel, until: run.deadline() };
    unlimited
        .bounded(async || {
            let named = target.environment(document)?;
            let (machines, prometheus) = match named {
                Some(named) => {
                    let observer = machine_service(&document.backend, named.id.name(), None);
                    tokio::join!(remote_machines(&unlimited, document, named, host, &sampling), endpoints(&observer, &named.prometheus, document.timeout.map(Into::into), &sampling),)
                }
                None => (BTreeMap::from([(literal!(Name, LOCAL), Box::pin(local_machine(&unlimited, document, host, &sampling)).await)]), Vec::new()),
            };
            let environment = named.map_or_else(|| literal!(Name, LOCAL), |named| named.id.name().clone());
            Ok(Collection { namespace: document.backend.clone(), environment, machines, prometheus })
        })
        .await
}

async fn local_machine(run: &Run, document: &Document, host: &Host, sampling: &Sampling) -> MachineSample {
    let operator = Operator::connecting(run, document, None, host);
    let name = operator.name();
    let identity = machine_service(&document.backend, &name, Some(&name));
    let attempted = Timestamp::now();
    let (state, failure) = match sampling.within("read local service placements", operator.state()).await {
        Ok(state) => (state, None),
        Err(error) => (crate::state::Snapshot::default(), Some(error)),
    };
    let docker = sampling.within("reach local Docker", operator.docker(None, &state));
    let (sources, routes) = Sources::manual(&operator, &state, None, sampling).await;
    let mut sample = Box::pin(MachineSample::observe(&Machine::Local, docker, &operator.project, (&identity, attempted), &sources, (Some(&host.home), None), sampling)).await;
    sample.readings.extend(failure.into_iter().chain(routes).map(|error| Reading::new(identity.clone(), "placements", attempted, [], Err(Arc::new(error)))));
    sample
}

async fn remote_machines(run: &Run, document: &Document, environment: &Environment, controller: &Host, sampling: &Sampling) -> BTreeMap<Name, MachineSample> {
    let access = async {
        let operator = Operator::connecting(run, document, Some(environment), controller);
        let state = operator.state().await?;
        Ok::<_, DeploymentError>((operator, state))
    };
    let started = Timestamp::now();
    let access = Box::pin(sampling.within("read machine access inputs", access)).await.map_err(Arc::new);
    let access = access.as_ref().map(|(operator, state)| (operator, operator.connections(environment), state));
    let sampled = stream::iter(environment.machines.iter().filter(|machine| machine.reach() != Reach::Priced)).map(async |machine| {
        let attempted = access.as_ref().map_or(started, |_| Timestamp::now());
        let reached = async {
            let (operator, connections, state) = access.as_ref().map_err(|error| Arc::clone(error))?;
            let connection = Box::pin(sampling.within("reach machine", connections.client(machine, state))).await.map_err(Arc::new)?;
            let docker = async { Ok::<_, DeploymentError>(Docker::connect(zirbana_docker::Host::from(&connection))?) };
            let identity = machine_service(&document.backend, environment.id.name(), Some(machine.id.name()));
            let reached = Machine::from(connection.clone());
            let (sources, failure) = Sources::manual(operator, state, Some(&machine.id), sampling).await;
            let mut sample = Box::pin(MachineSample::observe(&reached, docker, &operator.project, (&identity, attempted), &sources, (None, None), sampling)).await;
            sample.readings.extend(failure.map(|error| Reading::new(identity, "route", attempted, [], Err(Arc::new(error)))));
            Ok(sample)
        };
        (machine.id.name().clone(), Box::pin(reached).await.unwrap_or_else(|error| MachineSample { containers: Err(error), host: None, readings: Vec::new(), attempted }))
    });
    sampled.buffer_unordered(sampling.parallel.get()).collect().await
}

async fn endpoints(machine: &ServiceIdentity, targets: &[zirbana::telemetry::Scrape], within: Option<Duration>, sampling: &Sampling) -> Vec<EndpointSample> {
    const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
    static LOCAL_CLIENT: OnceLock<Client> = OnceLock::new();
    static CLIENT: OnceLock<Client> = OnceLock::new();
    let scraping = stream::iter(targets).map(async |target| {
        let endpoint: &Url = target.endpoint.as_ref();
        let identity = ServiceIdentity { name: Some(target.service.to_string()), instance: Some(target.target().to_owned()), ..machine.clone() };
        let observed = Timestamp::now();
        let response = async {
            let timeout = target.timeout.map(Into::into).or(within).unwrap_or_else(|| Ready::within().into());
            let remaining = sampling.until.map_or(timeout, |until| timeout.min(until.saturating_duration_since(Instant::now())));
            let limit = target.maximum.map_or(LIMIT, |size| size.0);
            let client = || Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")));
            let client = match endpoint.host_str() {
                Some("localhost" | "127.0.0.1" | "[::1]") => LOCAL_CLIENT.get_or_try_init(|| client().no_proxy().build()),
                _ => CLIENT.get_or_try_init(|| client().build()),
            }?;
            let resource = Resource { attributes: Attributes::from(identity.attributes()).0, ..Resource::default() };
            scrape(client, endpoint, remaining, limit, resource).await
        };
        let (outcome, refused) = response.await.map_or_else(
            |error| (Err(Arc::new(DeploymentError::foreign(FailureClass::Unavailable, error))), Vec::new()),
            |mut read| {
                let attributes = Attributes::from(identity.attributes().chain([KeyValue::new("collection.source", "prometheus"), KeyValue::new("collection.target", target.identity())])).0;
                let resources = match &mut read.batch {
                    Batch::Metrics(metrics) => metrics.resource_metrics.as_mut_slice(),
                    Batch::Logs(_) | Batch::Traces(_) => &mut [],
                };
                resources.iter_mut().filter_map(|held| held.resource.as_mut()).for_each(|resource| {
                    resource.attributes.retain_mut(|held| {
                        let Some(known) = attributes.iter().find(|known| known.key == held.key) else { return true };
                        let key = match held.key.as_str() {
                            SERVICE_NAME => "prometheus.job",
                            SERVICE_INSTANCE_ID => "prometheus.instance",
                            _ => return false,
                        };
                        key.clone_into(&mut held.key);
                        held.value != known.value
                    });
                    resource.attributes.extend_from_slice(&attributes);
                });
                (Ok(read.batch), read.refused.into_iter().map(Arc::new).collect())
            },
        );
        EndpointSample { observed, identity, target: target.identity(), endpoint: target.endpoint.clone().into(), outcome, refused }
    });
    scraping.buffered(sampling.parallel.get()).collect().await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::sources::HostSources;
