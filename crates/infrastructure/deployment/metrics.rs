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
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, DEPLOYMENT_ENVIRONMENT_NAME, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::Serialize;
use serde_with::serde_as;
use tokio::sync::{AcquireError, Semaphore, SemaphorePermit};
use tokio::time::error::Elapsed;
use tokio::time::{Instant, timeout_at};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_machine::{Machine, facts};
use zirbana_telemetry::Batch;
use zirbana_telemetry::signals::resource_metrics;

use self::containers::{ContainerSamples, SampleFailure};
use self::endpoints::EndpointSample;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::machines::connections::Connections;
use crate::observation::telemetry::APPLICATION;
use crate::plan::Target;
use crate::report::outcomes::Outcome;
use crate::{DeploymentError, DriverError, inventory, remote};

// --- [MODULES] -------------------------------------------------------------------------

mod containers;
mod endpoints;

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

#[derive(Debug, Serialize)]
struct HostSample {
    observed: Timestamp,
    #[serde(flatten)]
    facts: Box<facts::Host>,
}

impl From<facts::Host> for HostSample {
    fn from(facts: facts::Host) -> Self { Self { observed: Timestamp::now(), facts: Box::new(facts) } }
}

impl Collection {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        let machine = |sample: &MachineSample| sample.containers.as_ref().map_or(true, ContainerSamples::has_failures) || matches!(sample.host, Some(Err(_)));
        self.machines.values().any(machine) || self.prometheus.iter().any(|sample| sample.outcome.is_err())
    }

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
        self.prometheus.iter().try_for_each(|EndpointSample { service, endpoint, outcome }| match outcome {
            Ok(_) => writeln!(out, "Prometheus {service} at {endpoint}"),
            Err(error) => writeln!(out, "Prometheus {service} at {endpoint} failed: {}", Report::new(error)),
        })
    }
}

impl fmt::Display for HostSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.facts.cpus.0 {
            Ok(count) => write!(out, "{count} CPUs"),
            Err(error) => write!(out, "CPUs unknown ({})", Report::new(error)),
        }?;
        match &self.facts.memory.0 {
            Ok(memory) => write!(out, " · {} memory", bytesize::ByteSize(memory.total.get())),
            Err(error) => write!(out, " · memory unknown ({})", Report::new(error)),
        }?;
        match &self.facts.activity.filesystems.0 {
            Ok(held) => {
                let used = |filesystem: &&facts::FilesystemUsage| filesystem.used_bytes.saturating_mul(100) / filesystem.capacity_bytes.max(1);
                held.iter().max_by_key(used).map_or(Ok(()), |fullest| write!(out, " · {} {}% full", fullest.mount.display(), used(&fullest)))
            }
            Err(error) => write!(out, " · filesystems unknown ({})", Report::new(error)),
        }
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
        Ok(timeout_at(self.deadline(), work).await.map_err(|source| CollectionError::Deadline { operation, source })??)
    }

    async fn slot(&self) -> Result<SemaphorePermit<'_>, DeploymentError> {
        let waiting = OptionFuture::from(self.until.map(|until| timeout_at(until, self.slots.acquire()))).await.transpose();
        let waited = waiting.map_err(|source| CollectionError::Deadline { operation: "acquire a container sampling slot", source })?;
        let slot = match waited {
            Some(slot) => slot,
            None => self.slots.acquire().await,
        };
        slot.map_err(|closed: AcquireError| std::io::Error::other(closed).into())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CollectionError {
    #[error("metrics deadline elapsed while attempting to {operation}")]
    Deadline {
        operation: &'static str,
        #[source]
        source: Elapsed,
    },
    #[error(transparent)]
    Export(#[from] zirbana_telemetry::export::DeliveryError),
    #[error("OTLP receiver rejected {points} measurements: {message}")]
    Rejected { points: u64, message: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn collect(run: &mut Run, document: &Document, target: &Target, host: &Host) -> Result<Collection, DeploymentError> {
    let parallel = processors()?;
    let sampling = Sampling { parallel, slots: Semaphore::new(parallel.get()), until: run.deadline().map(Instant::from_std) };
    let namespace = document.backend.clone();
    run.interruptible(async || match target.environment(document)? {
        Some(environment) => {
            let (machines, prometheus) = tokio::join!(remote_machines(document, environment, host, &sampling), endpoints::sample(document, environment, &sampling));
            Ok(Collection { namespace, environment: environment.id.name().clone(), machines, prometheus })
        }
        None => {
            let environment = literal!(Name, LOCAL);
            let machines = BTreeMap::from([(environment.clone(), local_machine(document, host, &sampling).await?)]);
            Ok(Collection { namespace, environment, machines, prometheus: Vec::new() })
        }
    })
    .await
}

async fn local_machine(document: &Document, host: &Host, sampling: &Sampling) -> Result<MachineSample, DeploymentError> {
    let project = crate::ownership::checkout(&document.backend, &host.root);
    let store = host.records(&project);
    let (docker, stored, observed) = tokio::join!(
        sampling.within("reach local Docker", crate::development::guest::connect(EngineHome::User(&host.home))),
        sampling.within("read local service placements", zirbana_state::file::read(&store, &document.backend)),
        facts::Host::observe(&Machine::Local),
    );
    let docker = docker?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
    let mut containers = ContainerSamples::observe(&docker, &project, stored.as_ref().ok(), sampling).await?;
    containers.failures.extend(stored.err().map(|error| SampleFailure { subject: "service placements".to_owned(), error }));
    Ok(MachineSample { containers: Ok(containers), host: Some(observed.map_err(DeploymentError::from).map(HostSample::from)) })
}

async fn remote_machines(document: &Document, environment: &Environment, controller: &Host, sampling: &Sampling) -> BTreeMap<Name, MachineSample> {
    let access = async {
        let (held, native) = inventory::access_inputs(document, environment, controller).await;
        let storage = remote::environment_store(document, controller, &held).await?;
        let state = storage.read(environment.id.name()).await?;
        let accounts = crate::accounts::Accounts::new(&held.names, native);
        Ok::<_, DeploymentError>((held.names, accounts, state))
    };
    let access = Box::pin(sampling.within("read machine access inputs", access)).await.map_err(Arc::new);
    let project = crate::ownership::project(&document.backend, environment.id.name());
    let connections = access.as_ref().map(|(names, accounts, state)| (Connections::new(&controller.home, &project, environment, accounts, names), state));
    let sampled = stream::iter(&environment.machines).map(async |machine| {
        let name = machine.id.name();
        let reached = async {
            if !machine.uses_ssh() {
                return Err(Arc::new(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport for Docker metrics", machine.capacity) }));
            }
            let (connections, state) = connections.as_ref().map_err(|error| Arc::clone(error))?;
            let reachable = Box::pin(sampling.within("reach machine", remote::server::observe(connections, machine, state))).await.map_err(Arc::new)?;
            Ok((reachable.connected(name).map_err(Arc::new)?, &state.contents.record))
        };
        let sample = match Box::pin(reached).await {
            Err(error) => MachineSample { containers: Err(error), host: None },
            Ok((connection, record)) => {
                let containers = async {
                    let docker = zirbana_docker::Docker::connect(zirbana_docker::Host::from(&connection))?;
                    ContainerSamples::observe(&docker, &project, Some(record), sampling).await
                };
                let sampled = connection.clone().into();
                let host = async { sampling.within("sample machine host", async { facts::Host::observe(&sampled).await.map_err(DriverError::from) }).await.map(HostSample::from) };
                let (containers, host) = tokio::join!(containers, host);
                MachineSample { containers: containers.map_err(Arc::new), host: Some(host) }
            }
        };
        (name.clone(), sample)
    });
    sampled.buffer_unordered(sampling.parallel.get()).collect().await
}
