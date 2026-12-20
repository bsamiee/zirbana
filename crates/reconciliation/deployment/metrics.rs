use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Either;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::metrics::v1::{ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, DEPLOYMENT_ENVIRONMENT_NAME, HOST_NAME, SERVICE_INSTANCE_ID, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::{Serialize, Serializer};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::LOCAL;
use zirbana_document::literal;
use zirbana_document::names::Name;
use zirbana_metrics::docker::Observation;
use zirbana_metrics::otlp::Batch;
use zirbana_metrics::records::scope;

use crate::observation::telemetry::APPLICATION;

mod snapshot;
use snapshot::Snapshot;
use zirbana_plan::folder::EngineHome;

use crate::error::DeploymentError;
use crate::host::{Host, Run, processors};
use crate::plan::Target;
use crate::{inventory, remote};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct MetricsReport {
    #[serde(skip)]
    namespace: Name,
    #[serde(skip)]
    environment: Name,
    samples: Samples,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Samples {
    Local(Snapshot),
    Named(BTreeMap<Name, MachineSample>),
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum MachineSample {
    Sampled(Snapshot),
    Failed {
        #[serde(serialize_with = "serialize_error")]
        error: Arc<DeploymentError>,
    },
}

fn serialize_error<S: Serializer>(error: &Arc<DeploymentError>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error.as_ref())) }

impl MetricsReport {
    #[must_use]
    pub fn has_failures(&self) -> bool { self.snapshots().any(|(_, sample)| sample.map_or_else(|_| true, Snapshot::has_failures)) }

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
                        let measurements = match &container.status {
                            Observation::Sampled { metrics } => Some(metrics.metrics()),
                            Observation::Unavailable { .. } | Observation::Failed { .. } => None,
                        };
                        let metrics: Vec<_> = measurements.into_iter().flatten().chain(container.postgres.iter().flat_map(|server| server.metrics())).collect();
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
                            ResourceMetrics {
                                resource: Some(Resource { attributes, ..Resource::default() }),
                                scope_metrics: vec![ScopeMetrics { scope: Some(scope()), metrics, ..ScopeMetrics::default() }],
                                ..ResourceMetrics::default()
                            }
                        })
                    })
                })
                .collect(),
        })
    }

    fn snapshots(&self) -> impl Iterator<Item = (Option<&Name>, Result<&Snapshot, &DeploymentError>)> {
        match &self.samples {
            Samples::Local(snapshot) => Either::Left(core::iter::once((None, Ok(snapshot)))),
            Samples::Named(machines) => Either::Right(machines.iter().map(|(name, sample)| {
                let outcome = match sample {
                    MachineSample::Sampled(snapshot) => Ok(snapshot),
                    MachineSample::Failed { error } => Err(error.as_ref()),
                };
                (Some(name), outcome)
            })),
        }
    }
}

impl fmt::Display for MetricsReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.snapshots().try_for_each(|(machine, sample)| {
            machine.map(|name| writeln!(formatter, "Machine {name}")).transpose()?;
            match sample {
                Ok(snapshot) => write!(formatter, "{snapshot}"),
                Err(error) => writeln!(formatter, "  Metrics failed: {}", Report::new(error)),
            }
        })
    }
}

// --- [SAMPLING] ------------------------------------------------------------------------

pub async fn collect(run: &mut Run, document: &Document, target: &Target, host: &Host) -> Result<MetricsReport, DeploymentError> {
    run.bounded(async || {
        let bound = processors()?;
        let (environment, samples) = match target.environment(document)? {
            Some(environment) => (environment.id.name().clone(), Samples::Named(named(document, environment, host, bound).await)),
            None => {
                let environment = literal!(Name, LOCAL);
                let project = zirbana_docker::project::project(&document.backend, &environment);
                let docker = zirbana_docker::endpoint::local(SYSTEM, EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
                (environment, Samples::Local(Snapshot::observe(&docker, &project, bound).await?))
            }
        };
        Ok(MetricsReport { namespace: document.backend.clone(), environment, samples })
    })
    .await
}

async fn named(document: &Document, environment: &Environment, host: &Host, bound: NonZero<usize>) -> BTreeMap<Name, MachineSample> {
    let (held, native) = inventory::access_inputs(document, environment, host).await;
    let accounts = zirbana_vendors::account::Accounts::new(&held.names, native);
    let (mut connections, access_fault) = match remote::access(document, environment, host, &held, &accounts, &environment.machines, bound).await {
        Ok((connections, _)) => (connections, None),
        Err(error) => (BTreeMap::new(), Some(Arc::new(error))),
    };
    let project = zirbana_docker::project::project(&document.backend, environment.id.name());
    stream::iter(&environment.machines)
        .map(|machine| {
            let name = machine.id.name();
            let reached = connections.remove(name);
            let blocked = access_fault.as_ref().filter(|_| machine.uses_ssh());
            let project = &project;
            async move {
                let sampled = async {
                    let connection = reached
                        .unwrap_or_else(|| Err(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport for Docker metrics", machine.capacity) }))?
                        .connected(name)?;
                    Ok::<_, DeploymentError>(Snapshot::observe(&zirbana_docker::endpoint::dialed(&connection)?, project, bound).await?)
                };
                let sample = match blocked {
                    Some(error) => MachineSample::Failed { error: Arc::clone(error) },
                    None => sampled.await.map_or_else(|error| MachineSample::Failed { error: Arc::new(error) }, MachineSample::Sampled),
                };
                (name.clone(), sample)
            }
        })
        .buffer_unordered(bound.get())
        .collect()
        .await
}

#[derive(Debug, thiserror::Error)]
pub enum MetricsError {
    #[error("list containers for project {project}: {source}")]
    List { project: zirbana_docker::project::Project, source: bollard::errors::Error },
    #[error(transparent)]
    Command(#[from] zirbana_docker::error::DockerError),
    #[error("decode PostgreSQL observations: {0}")]
    Database(#[from] serde_json::Error),
    #[error(transparent)]
    Export(#[from] zirbana_metrics::error::ExportError),
    #[error("OTLP receiver rejected {points} measurements: {message}")]
    Rejected { points: u64, message: String },
}
