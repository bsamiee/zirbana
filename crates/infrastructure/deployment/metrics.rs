use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use futures::{StreamExt, stream};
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

pub(crate) use self::sources::HostSources;

// --- [TYPES] ---------------------------------------------------------------------------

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
    host: Option<Result<HostSample, DeploymentError>>,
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
        identity: &ServiceIdentity,
        sources: &Sources,
        home: (Option<&Path>, Option<&str>),
        sampling: &Sampling,
    ) -> Self {
        let attempted = Timestamp::now();
        let runtime = async {
            let docker = docker.await?;
            Ok::<_, DeploymentError>(tokio::join!(ContainerSamples::observe(&docker, project, &sources.record, sampling), sources.runtime(&docker, project, identity, sampling)))
        };
        let (runtime, host, mut readings) =
            tokio::join!(Box::pin(runtime), sampling.within("sample machine host", HostSample::observe(machine)), sources.host(machine, home, project, identity, sampling));
        let containers = runtime.and_then(|(containers, observed)| {
            readings.extend(observed);
            containers
        });
        Self { containers: containers.map_err(Arc::new), host: Some(host), readings, attempted }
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

    fn failures(&self) -> impl Iterator<Item = String> {
        let host = &self.facts;
        let activity = &host.activity;
        let readings = [
            host.cpus.0.as_ref().err(),
            host.memory.0.as_ref().err(),
            host.load.0.as_ref().err(),
            activity.uptime_seconds.0.as_ref().err(),
            activity.cpu_seconds.0.as_ref().err(),
            activity.disks.0.as_ref().err(),
            activity.interfaces.0.as_ref().err(),
            activity.filesystems.0.as_ref().err(),
        ];
        readings.into_iter().chain(host.pressure.values().map(|value| value.0.as_ref().err())).flatten().map(|error| Report::new(error).to_string())
    }
}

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
    refused: Vec<FamilyError>,
}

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
    failure: Option<String>,
}

impl Reading {
    fn new(identity: ServiceIdentity, source: &'static str, observed: Timestamp, attributes: impl IntoIterator<Item = KeyValue>, outcome: Result<Vec<Metric>, String>) -> Self {
        let (metrics, failure) = outcome.map_or_else(|error| (Vec::new(), Some(error)), |metrics| (metrics, None));
        Self { identity, source, observed, attributes: attributes.into_iter().collect(), metrics, failure }
    }

    fn attempt(&self) -> ResourceMetrics {
        let metric = Series { time: self.observed, start: None, name: "collection.success", unit: "1", instrument: Instrument::Gauge };
        let recorded = self.identity.attributes().chain(self.attributes.iter().cloned()).chain([KeyValue::new("collection.source", self.source)]);
        resource_metrics(recorded, metrics([metric.point(number(self.failure.is_none().into()), [])]))
    }

    fn failed(&self) -> Option<ResourceLogs> {
        let record = log_record(self.observed, SeverityNumber::Error, "collection.failed", self.failure.clone()?, [KeyValue::new("collection.source", self.source)]);
        let record = opentelemetry_proto::tonic::logs::v1::LogRecord { observed_time_unix_nano: unix_nanos(self.observed), ..record };
        Some(resource_logs(self.identity.attributes().chain(self.attributes.iter().cloned()), vec![record]))
    }

    fn values(&self) -> Option<ResourceMetrics> { resource(&self.identity, self.attributes.iter().cloned(), self.metrics.iter().cloned()) }
}

impl EndpointSample {
    fn reading(&self) -> Reading {
        let failure = self.outcome.as_ref().err().map(|error| Report::new(error).to_string());
        let failure = failure.or_else(|| (!self.refused.is_empty()).then(|| self.refused.iter().map(|error| Report::new(error).to_string()).collect::<Vec<_>>().join("\n")));
        Reading::new(self.identity.clone(), "prometheus", self.observed, [KeyValue::new("collection.target", self.target.clone())], failure.map_or_else(|| Ok(Vec::new()), Err))
    }

    async fn retain(&mut self, store: &TelemetryStore, received: Timestamp, destinations: &[&str]) -> Result<(), DeploymentError> {
        let mut reading = self.reading();
        let mut metrics = match &self.outcome {
            Ok(Batch::Metrics(batch)) => batch.clone(),
            _ => ExportMetricsServiceRequest::default(),
        };
        metrics.resource_metrics.push(reading.attempt());
        let retained = store.record(&Batch::Metrics(metrics), received, None, destinations).await;
        let attempt = match retained {
            Ok(_) => Ok(()),
            Err(error) => {
                reading.failure = Some(Report::new(&error).to_string());
                tracing::warn!(target = %self.target, error = %Report::new(&error), "Could not retain Prometheus sample");
                self.outcome = Err(Arc::new(error.into()));
                let rejected = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![reading.attempt()] });
                store.record(&rejected, received, None, destinations).await.map(drop)
            }
        };
        let logs = match reading.failed() {
            Some(logs) => store.record(&Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![logs] }), received, None, destinations).await.map(drop),
            None => Ok(()),
        };
        DeploymentError::all(attempt.err().into_iter().chain(logs.err()).map(DeploymentError::from))
    }
}

impl Collection {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        let machine = |sample: &MachineSample| {
            sample.containers.as_ref().map_or(true, ContainerSamples::has_failures)
                || !matches!(&sample.host, Some(Ok(host)) if host.failures().next().is_none())
                || sample.readings.iter().any(|sample| sample.failure.is_some())
        };
        self.machines.values().any(machine) || self.prometheus.iter().any(|sample| sample.outcome.is_err() || !sample.refused.is_empty())
    }

    pub(crate) fn subject(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    pub(crate) async fn retain(&mut self, store: &TelemetryStore, received: Timestamp, destinations: &[&str]) -> Result<(), DeploymentError> {
        let machines = self.machines.iter().map(|(name, sample)| (machine_service(&self.namespace, &self.environment, (name.as_ref() != LOCAL).then_some(name)), sample));
        retain(store, destinations, received, batches(machines), &mut self.prometheus).await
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
                let details = sample.attributes.iter().map(|attribute| format!("{}={}", attribute.key, attribute.value.as_str())).collect::<Vec<_>>().join(" ");
                match &sample.failure {
                    Some(error) => writeln!(out, "  {service} {details}: {error}"),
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
        Ok(timeout_at(self.deadline(), work).await.map_err(|_| DeploymentError::Reported(format!("metrics deadline elapsed while attempting to {operation}")))??)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn container_metrics(machine: ServiceIdentity, samples: &ContainerSamples) -> impl Iterator<Item = ResourceMetrics> {
    samples.containers.iter().filter_map(move |(id, container)| resource(&container.identity(&machine), container.attributes(&samples.project, id), container.metrics()))
}

fn resource(service: &ServiceIdentity, attributes: impl IntoIterator<Item = KeyValue>, metrics: impl Iterator<Item = Metric>) -> Option<ResourceMetrics> {
    let metrics = metrics.collect::<Vec<_>>();
    (!metrics.is_empty()).then(|| resource_metrics(service.attributes().chain(attributes), metrics))
}

fn reading_attributes<S: Serializer>(attributes: &[KeyValue], serializer: S) -> Result<S::Ok, S::Error> { Attributes::from(attributes.iter().cloned()).0.serialize(serializer) }

pub(crate) fn machine_service(namespace: &Name, environment: &Name, host: Option<&Name>) -> ServiceIdentity {
    ServiceIdentity { namespace: Some(namespace.to_string()), environment: Some(environment.to_string()), host: host.map(ToString::to_string), ..ServiceIdentity::default() }
}

fn batches<'sample>(machines: impl IntoIterator<Item = (ServiceIdentity, &'sample MachineSample)>) -> [Batch; 2] {
    let (mut all, mut failures) = (Vec::new(), Vec::new());
    let mut read = |sample: &Reading| {
        all.extend(sample.values());
        all.push(sample.attempt());
        failures.extend(sample.failed());
    };
    let mut captured = Vec::new();
    machines.into_iter().for_each(|(machine, sample)| {
        captured.extend(sample.host.iter().flatten().filter_map(|held| resource(&machine, [], held.facts.metrics(held.observed))));
        captured.extend(sample.containers.iter().flat_map(|held| container_metrics(machine.clone(), held)));
        let at = sample.attempted;
        let host = sample.host.as_ref().map(|host| {
            host.as_ref().map_err(|error| Report::new(error).to_string()).and_then(|host| {
                let errors = host.failures().collect::<Vec<_>>();
                errors.is_empty().then(Vec::new).ok_or_else(|| errors.join("\n"))
            })
        });
        let docker = sample.containers.as_ref().map(|_| Vec::new()).map_err(|error| Report::new(error).to_string());
        read(&Reading::new(machine.clone(), "host", at, [], host.unwrap_or_else(|| docker.clone())));
        read(&Reading::new(machine.clone(), "docker", at, [], docker));
        sample.containers.iter().flat_map(|held| held.attempts(&machine)).for_each(|attempt| read(&attempt));
        sample.readings.iter().for_each(&mut read);
    });
    all.extend(captured);
    [Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: all }), Batch::Logs(ExportLogsServiceRequest { resource_logs: failures })]
}

async fn retain(store: &TelemetryStore, destinations: &[&str], received: Timestamp, batches: [Batch; 2], scrapes: &mut [EndpointSample]) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for batch in batches {
        failures.extend(store.record(&batch, received, None, destinations).await.err().map(DeploymentError::from));
    }
    for scrape in scrapes {
        failures.extend(scrape.retain(store, received, destinations).await.err());
    }
    DeploymentError::all(failures)
}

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
                None => (BTreeMap::from([(literal!(Name, LOCAL), Box::pin(local_machine(&unlimited, document, host, &sampling)).await?)]), Vec::new()),
            };
            let environment = named.map_or_else(|| literal!(Name, LOCAL), |named| named.id.name().clone());
            Ok(Collection { namespace: document.backend.clone(), environment, machines, prometheus })
        })
        .await
}

async fn local_machine(run: &Run, document: &Document, host: &Host, sampling: &Sampling) -> Result<MachineSample, DeploymentError> {
    let operator = Operator::connecting(run, document, None, host);
    let state = sampling.within("read local service placements", operator.known_state()).await?;
    let docker = sampling.within("reach local Docker", operator.docker(None, &state));
    let identity = machine_service(&document.backend, &operator.name(), None);
    let sources = Sources::manual(&operator, None, &state, None, sampling).await;
    Ok(Box::pin(MachineSample::observe(&Machine::Local, docker, &operator.project, &identity, &sources, (Some(&host.home), None), sampling)).await)
}

async fn remote_machines(run: &Run, document: &Document, environment: &Environment, controller: &Host, sampling: &Sampling) -> BTreeMap<Name, MachineSample> {
    let access = async {
        let operator = Operator::connecting(run, document, Some(environment), controller);
        let state = operator.state().await?;
        Ok::<_, DeploymentError>((operator, state))
    };
    let access = Box::pin(sampling.within("read machine access inputs", access)).await.map_err(Arc::new);
    let access = access.as_ref().map(|(operator, state)| (operator, operator.connections(environment), state));
    let sampled = stream::iter(environment.machines.iter().filter(|machine| machine.reach() != Reach::Priced)).map(async |machine| {
        let reached = async {
            let (operator, connections, state) = access.as_ref().map_err(|error| Arc::clone(error))?;
            let connection = Box::pin(sampling.within("reach machine", connections.client(machine, state))).await.map_err(Arc::new)?;
            let docker = async { Ok::<_, DeploymentError>(Docker::connect(zirbana_docker::Host::from(&connection))?) };
            let identity = machine_service(&document.backend, environment.id.name(), Some(machine.id.name()));
            let reached = Machine::from(connection.clone());
            let sources = Sources::manual(operator, Some(environment), state, Some(&machine.id), sampling).await;
            Ok(Box::pin(MachineSample::observe(&reached, docker, &operator.project, &identity, &sources, (None, None), sampling)).await)
        };
        let attempted = Timestamp::now();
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
                if let Batch::Metrics(metrics) = &mut read.batch {
                    for resource in metrics.resource_metrics.iter_mut().filter_map(|held| held.resource.as_mut()) {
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
                    }
                }
                (Ok(read.batch), read.refused)
            },
        );
        EndpointSample { observed, identity, target: target.identity(), endpoint: target.endpoint.clone().into(), outcome, refused }
    });
    scraping.buffered(sampling.parallel.get()).collect().await
}
