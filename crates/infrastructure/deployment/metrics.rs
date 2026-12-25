use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::metrics::v1::ResourceMetrics;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, DEPLOYMENT_ENVIRONMENT_NAME, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::Serialize;
use serde_with::serde_as;
use tokio::sync::{AcquireError, Semaphore, SemaphorePermit};
use tokio::time::{Instant, timeout_at};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::network::Endpoint;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_machine::{Machine, facts};
use zirbana_telemetry::Batch;
use zirbana_telemetry::prometheus::{FamilyError, Scrape, ScrapeError, scrape};
use zirbana_telemetry::signals::resource_metrics;

use self::containers::{ContainerSamples, SampleFailure};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::observation::APPLICATION;
use crate::operator::Operator;
use crate::plan::Target;
use crate::report::{ErrorReport, Outcome};
use crate::state::Snapshot;

// --- [MODULES] -------------------------------------------------------------------------

mod containers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Collection {
    namespace: Name,
    environment: Name,
    machines: BTreeMap<Name, MachineSample>,
    prometheus: Vec<EndpointSample>,
}

#[serde_as]
#[derive(Debug, Serialize)]
struct MachineSample {
    #[serde_as(serialize_as = "Outcome")]
    containers: Result<ContainerSamples, Arc<DeploymentError>>,
    #[serde_as(serialize_as = "Option<Outcome>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<Result<HostSample, DeploymentError>>,
}

#[derive(Debug, Serialize, derive_more::Display)]
#[display("{facts}")]
struct HostSample {
    observed: Timestamp,
    #[serde(flatten)]
    facts: Box<facts::Host>,
}

impl HostSample {
    async fn observe(machine: &Machine) -> Result<Self, DeploymentError> {
        let facts = Box::new(facts::Host::observe(machine).await?);
        Ok(Self { observed: Timestamp::now(), facts })
    }
}

#[serde_as]
#[derive(Debug, Serialize)]
struct EndpointSample {
    service: Name,
    endpoint: Endpoint,
    #[serde_as(serialize_as = "Outcome")]
    outcome: Result<Batch, Arc<ScrapeError>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    refused: Vec<FamilyError>,
}

impl Collection {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        let machine = |sample: &MachineSample| sample.containers.as_ref().map_or(true, ContainerSamples::has_failures) || matches!(sample.host, Some(Err(_)));
        self.machines.values().any(machine) || self.prometheus.iter().any(|sample| sample.outcome.is_err() || !sample.refused.is_empty())
    }

    pub(crate) fn subject(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    #[must_use]
    pub fn batch(&self) -> Batch {
        let machines = self.machines.iter().flat_map(|(name, sample)| {
            let machine = (name.as_ref() != LOCAL).then(|| name.as_ref());
            let containers = sample.containers.iter().flat_map(move |samples| self.container_metrics(machine, samples));
            containers.chain(sample.host.iter().flatten().filter_map(move |host| self.resource(machine, [], host.facts.metrics(host.observed))))
        });
        let scraped = self.prometheus.iter().filter_map(|sample| match &sample.outcome {
            Ok(Batch::Metrics(request)) => Some(request.resource_metrics.clone()),
            _ => None,
        });
        Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: machines.chain(scraped.flatten()).collect() })
    }

    fn container_metrics(&self, machine: Option<&str>, samples: &ContainerSamples) -> impl Iterator<Item = ResourceMetrics> {
        let project = samples.project.to_string();
        samples.containers.iter().filter_map(move |(id, container)| {
            let application = container.application.as_ref();
            let service = application.map(|process| process.app.name().to_string()).or_else(|| container.name.clone()).unwrap_or_else(|| project.clone());
            let attributes = [
                Some(KeyValue::new(CONTAINER_ID, id.clone())),
                Some(KeyValue::new("zirbana.project", project.clone())),
                container.name.as_ref().map(|name| KeyValue::new(CONTAINER_NAME, name.clone())),
                application.map(|process| KeyValue::new(APPLICATION, process.hostname().to_string())),
                Some(KeyValue::new(SERVICE_INSTANCE_ID, id.clone())),
                Some(KeyValue::new(SERVICE_NAME, service)),
            ];
            self.resource(machine, attributes.into_iter().flatten(), container.metrics())
        })
    }

    fn resource(
        &self,
        machine: Option<&str>,
        attributes: impl IntoIterator<Item = KeyValue>,
        metrics: impl Iterator<Item = opentelemetry_proto::tonic::metrics::v1::Metric>,
    ) -> Option<ResourceMetrics> {
        let metrics = metrics.collect::<Vec<_>>();
        let shared = [KeyValue::new(SERVICE_NAMESPACE, self.namespace.to_string()), KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, self.environment.to_string())];
        let host = machine.map(|name| KeyValue::new(HOST_NAME, name.to_owned()));
        (!metrics.is_empty()).then(|| resource_metrics(shared.into_iter().chain(host).chain(attributes), metrics))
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
            })
        })?;
        self.prometheus.iter().try_for_each(|EndpointSample { service, endpoint, outcome, refused }| {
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
    slots: Semaphore,
    until: Option<Instant>,
}

impl Sampling {
    fn deadline(&self) -> Instant {
        let ordinary = Instant::now() + Duration::from(Ready::within());
        self.until.map_or(ordinary, |until| until.min(ordinary))
    }

    async fn within<T, E>(&self, operation: &'static str, work: impl Future<Output = Result<T, E>>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        Ok(timeout_at(self.deadline(), work).await.map_err(|_| elapsed(operation))??)
    }

    async fn slot(&self) -> Result<SemaphorePermit<'_>, DeploymentError> {
        let waiting = OptionFuture::from(self.until.map(|until| timeout_at(until, self.slots.acquire()))).await.transpose();
        let waited = waiting.map_err(|_| elapsed("acquire a container sampling slot"))?;
        let slot = match waited {
            Some(slot) => slot,
            None => self.slots.acquire().await,
        };
        slot.map_err(|closed: AcquireError| std::io::Error::other(closed).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn elapsed(operation: &str) -> DeploymentError { DeploymentError::Reported(format!("metrics deadline elapsed while attempting to {operation}")) }

pub async fn collect(run: &Run, document: &Document, target: &Target, host: &Host) -> Result<Collection, DeploymentError> {
    let unlimited = run.unlimited();
    let sampling = Sampling { parallel: run.parallel, slots: Semaphore::new(run.parallel.get()), until: run.deadline() };
    let namespace = document.backend.clone();
    unlimited
        .bounded(async || match target.environment(document)? {
            Some(environment) => {
                let (machines, prometheus) = tokio::join!(remote_machines(&unlimited, document, environment, host, &sampling), endpoints(document, environment, &sampling));
                Ok(Collection { namespace, environment: environment.id.name().clone(), machines, prometheus })
            }
            None => {
                let environment = literal!(Name, LOCAL);
                let machines = BTreeMap::from([(environment.clone(), Box::pin(local_machine(&unlimited, document, host, &sampling)).await?)]);
                Ok(Collection { namespace, environment, machines, prometheus: Vec::new() })
            }
        })
        .await
}

async fn local_machine(run: &Run, document: &Document, host: &Host, sampling: &Sampling) -> Result<MachineSample, DeploymentError> {
    let operator = Operator::open(run, document, None, host, Scope::Access).await?;
    let absent = Snapshot::default();
    let (docker, state, observed) =
        tokio::join!(sampling.within("reach local Docker", operator.docker(None, &absent)), sampling.within("read local service placements", operator.state()), HostSample::observe(&Machine::Local));
    let mut containers = ContainerSamples::observe(&docker?, &operator.project, state.as_ref().ok().map(|state| &state.contents.record), sampling).await?;
    containers.failures.extend(state.err().map(|error| SampleFailure { subject: "service placements".to_owned(), error }));
    Ok(MachineSample { containers: Ok(containers), host: Some(observed) })
}

async fn remote_machines(run: &Run, document: &Document, environment: &Environment, controller: &Host, sampling: &Sampling) -> BTreeMap<Name, MachineSample> {
    let access = async {
        let operator = Operator::open(run, document, Some(environment), controller, Scope::Access).await?;
        let state = operator.state().await?;
        Ok::<_, DeploymentError>((operator, state))
    };
    let access = Box::pin(sampling.within("read machine access inputs", access)).await.map_err(Arc::new);
    let access = access.as_ref().map(|(operator, state)| (operator, operator.connections(environment), state));
    let sampled = stream::iter(&environment.machines).map(async |machine| {
        let name = machine.id.name();
        let reached = async {
            let (operator, connections, state) = access.as_ref().map_err(|error| Arc::clone(error))?;
            let connection = Box::pin(sampling.within("reach machine", connections.client(machine, state))).await.map_err(Arc::new)?;
            Ok((connection, &operator.project, &state.contents.record))
        };
        let sample = match Box::pin(reached).await {
            Err(error) => MachineSample { containers: Err(error), host: None },
            Ok((connection, project, record)) => {
                let containers = async {
                    let docker = zirbana_docker::Docker::connect(zirbana_docker::Host::from(&connection))?;
                    ContainerSamples::observe(&docker, project, Some(record), sampling).await
                };
                let sampled = connection.clone().into();
                let host = async { sampling.within("sample machine host", HostSample::observe(&sampled)).await };
                let (containers, host) = tokio::join!(containers, host);
                MachineSample { containers: containers.map_err(Arc::new), host: Some(host) }
            }
        };
        (name.clone(), sample)
    });
    sampled.buffer_unordered(sampling.parallel.get()).collect().await
}

async fn endpoints(document: &Document, environment: &Environment, sampling: &Sampling) -> Vec<EndpointSample> {
    const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
    if environment.prometheus.is_empty() {
        return Vec::new();
    }
    let client = reqwest::Client::builder().build().map_err(|source| Arc::new(ScrapeError::from(source)));
    let scraping = stream::iter(&environment.prometheus).map(async |target| {
        let scraped = async {
            let attributes = Attributes::from([
                KeyValue::new(SERVICE_NAMESPACE, document.backend.to_string()),
                KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.id.name().to_string()),
                KeyValue::new(SERVICE_NAME, target.service.to_string()),
            ])
            .0;
            let resource = Resource { attributes, ..Resource::default() };
            let timeout = Duration::from(target.timeout.or(document.timeout).unwrap_or_else(Ready::within));
            let remaining = sampling.until.map_or(timeout, |until| timeout.min(until.saturating_duration_since(Instant::now())));
            let limit = target.maximum.map_or(LIMIT, |size| size.0);
            scrape(client.as_ref().map_err(Arc::clone)?, target.endpoint.as_ref(), remaining, limit, resource).await.map_err(Arc::new)
        };
        let (outcome, refused) = scraped.await.map_or_else(|error| (Err(error), Vec::new()), |Scrape { batch, refused }| (Ok(batch), refused));
        EndpointSample { service: target.service.clone(), endpoint: target.endpoint.clone(), outcome, refused }
    });
    scraping.buffered(sampling.parallel.get()).collect().await
}
