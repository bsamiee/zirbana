use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Either;
use jiff::Timestamp;
use oci_spec::image::Os;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, DEPLOYMENT_ENVIRONMENT_NAME, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::LOCAL;
use zirbana_document::literal;
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_document::network::Endpoint;
use zirbana_metrics::error::ScrapeFailure;
use zirbana_metrics::otlp::Batch;
use zirbana_metrics::prometheus::scrape;
use zirbana_metrics::records::resource_metrics;

use crate::observation::telemetry::APPLICATION;

mod snapshot;
use snapshot::Snapshot;
use zirbana_document::host::paths::{Directory, EngineHome, Location};

use crate::DeploymentError;
use crate::host::{Host, Run, processors};
use crate::plan::Target;
use crate::{inventory, remote};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Collection {
    namespace: Name,
    environment: Name,
    samples: Samples,
    scraped: Vec<Scraped>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Samples {
    Local(MachineSample),
    Named(BTreeMap<Name, MachineSample>),
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ContainerSample {
    Sampled(Snapshot),
    Failed {
        #[serde(serialize_with = "serialize_error")]
        error: Arc<DeploymentError>,
    },
}

#[derive(Debug, Serialize)]
struct MachineSample {
    #[serde(flatten)]
    containers: ContainerSample,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<HostSample>,
}

struct Sampling {
    parallel: NonZero<usize>,
    containers: Semaphore,
    until: Option<Instant>,
}

impl Sampling {
    fn deadline(&self) -> Instant {
        let ordinary = Instant::now() + Duration::from(Ready::within());
        self.until.map_or(ordinary, |until| until.min(ordinary))
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum HostSample {
    Observed {
        observed: Timestamp,
        #[serde(flatten)]
        host: Box<zirbana_machine::host::Host>,
    },
    Failed {
        #[serde(serialize_with = "serialize_error")]
        error: Arc<DeploymentError>,
    },
}

#[derive(Debug, Serialize)]
struct Scraped {
    service: Name,
    endpoint: Endpoint,
    #[serde(flatten)]
    outcome: ScrapeOutcome,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ScrapeOutcome {
    Sampled {
        batch: Batch,
    },
    Failed {
        #[serde(serialize_with = "serialize_error")]
        error: Arc<ScrapeFailure>,
    },
}

impl Serialize for Collection {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.scraped.is_empty() {
            return self.samples.serialize(serializer);
        }
        let mut report = serializer.serialize_struct("Collection", 2)?;
        report.serialize_field("machines", &self.samples)?;
        report.serialize_field("prometheus", &self.scraped)?;
        report.end()
    }
}

fn serialize_error<E: Error, S: Serializer>(error: &Arc<E>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error.as_ref())) }

impl Collection {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.snapshots().any(|(_, sample)| sample.map_or(true, Snapshot::has_failures))
            || self.hosts().any(|(_, sample)| matches!(sample, HostSample::Failed { .. }))
            || self.scraped.iter().any(|sample| matches!(sample.outcome, ScrapeOutcome::Failed { .. }))
    }

    #[must_use]
    pub fn batch(&self) -> Batch {
        let (namespace, environment) = (self.namespace.as_ref(), self.environment.as_ref());
        Batch::Metrics(ExportMetricsServiceRequest {
            resource_metrics: self
                .snapshots()
                .filter_map(|(machine, outcome)| outcome.ok().map(|snapshot| (snapshot, machine.map(Name::as_ref))))
                .flat_map(|(snapshot, host)| {
                    let project = snapshot.project.to_string();
                    snapshot.containers.iter().filter_map(move |(id, container)| {
                        let metrics: Vec<_> = container
                            .status
                            .metrics()
                            .chain(container.postgres.iter().flat_map(|server| server.metrics()))
                            .chain(container.redis.iter().flat_map(|server| server.metrics()))
                            .chain(container.pooler.iter().flat_map(|server| server.metrics()))
                            .collect();
                        (!metrics.is_empty()).then(|| {
                            let application = container.application.as_ref();
                            let attributes = Attributes::from(
                                [
                                    Some(KeyValue::new(SERVICE_NAMESPACE, namespace.to_owned())),
                                    Some(KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.to_owned())),
                                    Some(KeyValue::new(CONTAINER_ID, id.clone())),
                                    Some(KeyValue::new("zirbana.project", project.clone())),
                                    host.map(|name| KeyValue::new(HOST_NAME, name.to_owned())),
                                    container.name.as_ref().map(|name| KeyValue::new(CONTAINER_NAME, name.clone())),
                                    application.map(|process| KeyValue::new(APPLICATION, process.hostname().to_string())),
                                    Some(KeyValue::new(SERVICE_INSTANCE_ID, id.clone())),
                                    Some(KeyValue::new(SERVICE_NAME, application.map(|process| process.app.name().to_string()).or_else(|| container.name.clone()).unwrap_or_else(|| project.clone()))),
                                ]
                                .into_iter()
                                .flatten(),
                            )
                            .0;
                            resource_metrics(Resource { attributes, ..Resource::default() }, metrics)
                        })
                    })
                })
                .chain(self.hosts().filter_map(|(name, host)| match host {
                    HostSample::Observed { observed, host } => {
                        let metrics = measured(*observed, host).metrics().collect::<Vec<_>>();
                        (!metrics.is_empty()).then(|| {
                            let attributes = Attributes::from(
                                [
                                    Some(KeyValue::new(SERVICE_NAMESPACE, namespace.to_owned())),
                                    Some(KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.to_owned())),
                                    name.map(|name| KeyValue::new(HOST_NAME, name.to_string())),
                                ]
                                .into_iter()
                                .flatten(),
                            )
                            .0;
                            resource_metrics(Resource { attributes, ..Resource::default() }, metrics)
                        })
                    }
                    HostSample::Failed { .. } => None,
                }))
                .chain(
                    self.scraped
                        .iter()
                        .flat_map(|sample| match &sample.outcome {
                            ScrapeOutcome::Sampled { batch: Batch::Metrics(request) } => request.resource_metrics.as_slice(),
                            _ => &[],
                        })
                        .cloned(),
                )
                .collect(),
        })
    }

    fn snapshots(&self) -> impl Iterator<Item = (Option<&Name>, Result<&Snapshot, &DeploymentError>)> {
        self.machines().map(|(name, sample)| {
            let outcome = match &sample.containers {
                ContainerSample::Sampled(snapshot) => Ok(snapshot),
                ContainerSample::Failed { error } => Err(error.as_ref()),
            };
            (name, outcome)
        })
    }

    fn hosts(&self) -> impl Iterator<Item = (Option<&Name>, &HostSample)> { self.machines().filter_map(|(name, sample)| Some((name, sample.host.as_ref()?))) }

    fn machines(&self) -> impl Iterator<Item = (Option<&Name>, &MachineSample)> {
        match &self.samples {
            Samples::Local(sample) => Either::Left(core::iter::once((None, sample))),
            Samples::Named(machines) => Either::Right(machines.iter().map(|(name, sample)| (Some(name), sample))),
        }
    }
}

impl fmt::Display for Collection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.snapshots().try_for_each(|(machine, sample)| {
            machine.map(|name| writeln!(formatter, "Machine {name}")).transpose()?;
            match sample {
                Ok(snapshot) => write!(formatter, "{snapshot}"),
                Err(error) => writeln!(formatter, "  Metrics failed: {}", Report::new(error)),
            }
        })?;
        self.hosts().try_for_each(|(name, sample)| {
            name.iter().try_for_each(|name| write!(formatter, "{name} · "))?;
            match sample {
                HostSample::Observed { host, .. } => {
                    match &host.cpus.0 {
                        Ok(count) => write!(formatter, "{count} CPUs"),
                        Err(error) => write!(formatter, "CPUs unknown ({})", Report::new(error)),
                    }?;
                    match &host.memory.0 {
                        Ok(memory) => writeln!(formatter, " · {} memory", bytesize::ByteSize(memory.total.get())),
                        Err(error) => writeln!(formatter, " · memory unknown ({})", Report::new(error)),
                    }
                }
                HostSample::Failed { error } => writeln!(formatter, "host metrics failed: {}", Report::new(error.as_ref())),
            }
        })?;
        self.scraped.iter().try_for_each(|sample| match &sample.outcome {
            ScrapeOutcome::Sampled { .. } => writeln!(formatter, "Prometheus {} at {}", sample.service, sample.endpoint),
            ScrapeOutcome::Failed { error } => writeln!(formatter, "Prometheus {} at {} failed: {}", sample.service, sample.endpoint, Report::new(error.as_ref())),
        })
    }
}

// --- [SAMPLING] ------------------------------------------------------------------------

pub async fn collect(run: &mut Run, document: &Document, target: &Target, host: &Host) -> Result<Collection, DeploymentError> {
    let parallel = processors()?;
    let sampling = Sampling { parallel, containers: Semaphore::new(parallel.get()), until: run.deadline().map(Instant::from_std) };
    run.interruptible(async || {
        let (environment, samples, scraped) = match target.environment(document)? {
            Some(environment) => {
                let (machines, scraped) = tokio::join!(named(document, environment, host, &sampling), prometheus(document, environment, &sampling));
                (environment.id.name().clone(), Samples::Named(machines), scraped)
            }
            None => {
                let environment = literal!(Name, LOCAL);
                let project = zirbana_docker::project::project(&document.backend, &environment);
                let home = EngineHome::User(&host.home);
                let store = home.path(Location::Directory(Directory::Store));
                let deadline = sampling.deadline();
                let (docker, stored) =
                    tokio::join!(timeout_at(deadline, zirbana_docker::endpoint::local(SYSTEM, home)), timeout_at(deadline, zirbana_state::file::read(&store, &document.backend)),);
                let docker =
                    docker.map_err(|source| CollectionError::Deadline { operation: "reach local Docker", source })??.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
                let stored = stored
                    .map_err(|source| DeploymentError::Metrics(CollectionError::Deadline { operation: "read local service placements", source }))
                    .and_then(|record| record.map_err(DeploymentError::from))
                    .map_err(Arc::new);
                let containers = ContainerSample::Sampled(Snapshot::observe(&docker, &project, stored.as_ref().map_err(Arc::clone), &sampling).await?);
                (environment, Samples::Local(MachineSample { containers, host: Some(zirbana_machine::host::Host::local().into()) }), Vec::new())
            }
        };
        Ok(Collection { namespace: document.backend.clone(), environment, samples, scraped })
    })
    .await
}

async fn prometheus(document: &Document, environment: &Environment, sampling: &Sampling) -> Vec<Scraped> {
    const SCRAPE_LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
    if environment.prometheus.is_empty() {
        return Vec::new();
    }
    let client = reqwest::Client::builder().build().map_err(|source| Arc::new(ScrapeFailure::from(source)));
    stream::iter(&environment.prometheus)
        .map(async |target| {
            let sampled = match &client {
                Ok(client) => {
                    let attributes = Attributes::from([
                        KeyValue::new(SERVICE_NAMESPACE, document.backend.to_string()),
                        KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.id.name().to_string()),
                        KeyValue::new(SERVICE_NAME, target.service.to_string()),
                    ])
                    .0;
                    let resource = Resource { attributes, ..Resource::default() };
                    let timeout = Duration::from(target.timeout.or(document.timeout).unwrap_or_else(Ready::within));
                    let now = Instant::now();
                    let deadline = sampling.until.into_iter().chain(now.checked_add(timeout)).min().unwrap_or_else(|| now + Duration::from(Ready::within()));
                    let limit = target.maximum.map_or(SCRAPE_LIMIT, |size| size.0);
                    match deadline.checked_duration_since(now).filter(|remaining| !remaining.is_zero()) {
                        Some(remaining) => timeout_at(deadline, scrape(client, target.endpoint.as_ref(), remaining, limit, resource)).await,
                        None => timeout_at(deadline, core::future::pending()).await,
                    }
                    .map_err(ScrapeFailure::Deadline)
                    .and_then(core::convert::identity)
                    .map_err(Arc::new)
                }
                Err(error) => Err(Arc::clone(error)),
            };
            let outcome = sampled.map_or_else(|error| ScrapeOutcome::Failed { error }, |batch| ScrapeOutcome::Sampled { batch });
            Scraped { service: target.service.clone(), endpoint: target.endpoint.clone(), outcome }
        })
        .buffered(sampling.parallel.get())
        .collect()
        .await
}

async fn named(document: &Document, environment: &Environment, controller: &Host, sampling: &Sampling) -> BTreeMap<Name, MachineSample> {
    let (ssh, unsupported): (Vec<_>, Vec<_>) = environment.machines.iter().partition(|machine| machine.uses_ssh());
    let mut samples = unsupported
        .into_iter()
        .map(|machine| {
            let name = machine.id.name().clone();
            let error = Arc::new(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport for Docker metrics", machine.capacity) });
            (name, MachineSample { containers: ContainerSample::Failed { error }, host: None })
        })
        .collect();
    if ssh.is_empty() {
        return samples;
    }
    let access = timeout_at(sampling.deadline(), async {
        let (held, native) = inventory::access_inputs(document, environment, controller).await;
        let storage = remote::environment_store(document, controller, &held).await?;
        let state = storage.read(environment.id.name()).await?;
        let accounts = zirbana_vendors::account::Accounts::new(&held.names, native);
        Ok::<_, DeploymentError>((held.names, accounts, state))
    })
    .await
    .map_err(|source| CollectionError::Deadline { operation: "read machine access inputs", source }.into())
    .and_then(core::convert::identity)
    .map_err(Arc::new);
    let project = zirbana_docker::project::project(&document.backend, environment.id.name());
    samples.extend(
        stream::iter(ssh)
            .map(async |machine| {
                let name = machine.id.name();
                let reached = match access.as_ref() {
                    Ok((names, accounts, state)) => timeout_at(sampling.deadline(), remote::server::observe(&project, machine, accounts, names, state))
                        .await
                        .map_err(|source| CollectionError::Deadline { operation: "reach machine", source }.into())
                        .and_then(core::convert::identity)
                        .and_then(|entry| entry.connected(name))
                        .map(|connection| (connection, &state.record))
                        .map_err(Arc::new),
                    Err(error) => Err(Arc::clone(error)),
                };
                let sample = match reached {
                    Err(error) => MachineSample { containers: ContainerSample::Failed { error }, host: None },
                    Ok((connection, record)) => {
                        let snapshot = async { Ok::<_, DeploymentError>(Snapshot::observe(&zirbana_docker::endpoint::dialed(&connection)?, &project, Ok(record), sampling).await?) };
                        let host = async {
                            let observed = timeout_at(sampling.deadline(), zirbana_machine::host::Host::observe(&connection))
                                .await
                                .map_err(|source| CollectionError::Deadline { operation: "sample machine host", source })?;
                            Ok::<_, DeploymentError>(HostSample::from(observed.map_err(crate::DriverError::from)?))
                        };
                        let (containers, host) = tokio::join!(snapshot, host);
                        let containers = containers.map_or_else(|error| ContainerSample::Failed { error: Arc::new(error) }, ContainerSample::Sampled);
                        let host = host.unwrap_or_else(|error| HostSample::Failed { error: Arc::new(error) });
                        MachineSample { containers, host: Some(host) }
                    }
                };
                (name.clone(), sample)
            })
            .buffer_unordered(sampling.parallel.get())
            .collect::<Vec<_>>()
            .await,
    );
    samples
}

impl From<zirbana_machine::host::Host> for HostSample {
    fn from(host: zirbana_machine::host::Host) -> Self { Self::Observed { observed: Timestamp::now(), host: Box::new(host) } }
}

fn measured(observed: Timestamp, host: &zirbana_machine::host::Host) -> zirbana_metrics::host::Host {
    let stall = |reading: zirbana_machine::host::Stall| zirbana_metrics::host::Stall { avg10: reading.avg10, avg60: reading.avg60, avg300: reading.avg300, stalled: reading.total };
    let memory = host.memory.0.as_ref().ok();
    zirbana_metrics::host::Host {
        observed,
        logical_cpus: host.cpus.0.as_ref().ok().map(|count| count.get().into()),
        memory_bytes: memory.map(|memory| memory.total.get()),
        available_memory_bytes: memory.filter(|_| host.operating_system == Os::Linux).and_then(|memory| memory.available),
        pressure: host
            .pressure
            .iter()
            .filter_map(|(resource, pressure)| {
                let pressure = pressure.0.as_ref().ok()?;
                Some(zirbana_metrics::host::Pressure { resource: resource.to_string(), some: stall(pressure.some), full: pressure.full.map(stall) })
            })
            .collect(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CollectionError {
    #[error("metrics deadline elapsed while attempting to {operation}")]
    Deadline {
        operation: &'static str,
        #[source]
        source: tokio::time::error::Elapsed,
    },
    #[error("list containers for project {project}: {source}")]
    List { project: zirbana_docker::project::Project, source: bollard::errors::Error },
    #[error(transparent)]
    Command(#[from] zirbana_docker::DockerError),
    #[error("decode PostgreSQL observations: {0}")]
    Database(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("decode Redis or Valkey INFO output")]
    Redis(#[from] core::str::Utf8Error),
    #[error(transparent)]
    Driver(#[from] crate::DriverError),
    #[error(transparent)]
    Pooler(#[from] zirbana_shares::error::ShareFailure),
    #[error(transparent)]
    Export(#[from] zirbana_metrics::error::ExportFailure),
    #[error("OTLP receiver rejected {points} measurements: {message}")]
    Rejected { points: u64, message: String },
}
