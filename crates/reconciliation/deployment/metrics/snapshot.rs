use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use futures::future::{self, OptionFuture};
use futures::{StreamExt, stream};
use serde::{Serialize, Serializer};
use thiserror::Error;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Label, Project, labelled};
use zirbana_document::catalog::Member;
use zirbana_document::error::Refusal;
use zirbana_document::identity::ProcessReference;
use zirbana_metrics::docker::{Observation, observe};
use zirbana_metrics::postgres::Postgres;

use super::MetricsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(super) struct Snapshot {
    #[serde(serialize_with = "diagnostic")]
    pub(super) project: Project,
    pub(super) containers: BTreeMap<String, ContainerObservation>,
    failures: Vec<SampleFailure>,
}

#[derive(Debug, Serialize)]
pub(super) struct ContainerObservation {
    pub(super) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "application")]
    pub(super) application: Option<ProcessReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) postgres: Option<Box<Postgres>>,
    #[serde(flatten)]
    pub(super) status: Observation,
}

#[derive(Debug, Serialize, Error)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum SampleFailure {
    #[error("Docker omitted the container ID for {name}")]
    ContainerId { name: String },
    #[error("Docker start time for {container}: {error}")]
    ContainerStart {
        container: String,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Box<zirbana_metrics::error::MetricsError>,
    },
    #[error("PostgreSQL {container}: {error}")]
    Postgres {
        container: String,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Box<MetricsError>,
    },
    #[error("Docker application label for {container}: {error}")]
    Application {
        container: String,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Refusal,
    },
}

impl Snapshot {
    #[must_use]
    pub(super) fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|observation| matches!(observation.status, Observation::Failed { .. })) }
}

impl fmt::Display for Snapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "Project {} · {} containers", self.project, self.containers.len())?;
        self.containers.iter().try_for_each(|(id, observation)| {
            match observation.name.as_deref() {
                Some(name) => writeln!(formatter, "{name} ({id})"),
                None => writeln!(formatter, "{id}"),
            }?;
            observation.postgres.as_ref().map(|server| write!(formatter, "{server}")).transpose()?;
            match &observation.status {
                Observation::Sampled { metrics } => write!(formatter, "{metrics}"),
                Observation::Unavailable { state } => writeln!(formatter, "  Metrics unavailable ({state})"),
                Observation::Failed { error } => writeln!(formatter, "  Metrics failed: {}", Report::new(error.as_ref())),
            }
        })?;
        self.failures.iter().try_for_each(|error| writeln!(formatter, "  {}", Report::new(error)))
    }
}

fn application<S: Serializer>(application: &Option<ProcessReference>, serializer: S) -> Result<S::Ok, S::Error> {
    match application {
        Some(process) => serializer.collect_str(&process.hostname()),
        None => serializer.serialize_none(),
    }
}

fn diagnostic<S: Serializer>(error: &impl fmt::Display, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(error) }

impl Snapshot {
    pub(super) async fn observe(docker: &Docker, project: &Project, parallel: NonZero<usize>) -> Result<Self, MetricsError> {
        let held = docker.project_containers(project).await.map_err(|source| MetricsError::List { project: project.clone(), source })?;
        let (containers, failures) = stream::iter(held.into_iter().filter(|container| project.current_container(container)))
            .map(|container| read(docker, container))
            .buffered(parallel.get())
            .fold((BTreeMap::new(), Vec::new()), async |(mut containers, mut failures), outcome| {
                match outcome {
                    Ok((id, observation, independent)) => {
                        failures.extend(independent.into_iter().flatten());
                        containers.insert(id, observation);
                    }
                    Err(error) => failures.push(error),
                }
                (containers, failures)
            })
            .await;
        Ok(Self { project: project.clone(), containers, failures })
    }
}

async fn read(docker: &Docker, container: ContainerSummary) -> Result<(String, ContainerObservation, [Option<SampleFailure>; 3]), SampleFailure> {
    let name = container.names.and_then(|names| names.into_iter().next()).map(|name| name.trim_start_matches('/').to_owned());
    let id = container.id.ok_or_else(|| SampleFailure::ContainerId { name: name.clone().unwrap_or_else(|| "an unnamed container".to_owned()) })?;
    let (application, invalid_application) = match labelled(container.labels.as_ref(), Label::Application).map(ProcessReference::from_hostname).transpose() {
        Ok(application) => (application, None),
        Err(error) => (None, Some(SampleFailure::Application { container: id.clone(), error })),
    };
    let database = container.state == Some(ContainerSummaryStateEnum::RUNNING) && labelled(container.labels.as_ref(), Label::Member) == Some(Member::Postgres.into());
    let server = OptionFuture::from(database.then(|| postgres(docker, &id)));
    let network = container.host_config.and_then(|config| config.network_mode);
    let sample = observe(docker, &id, container.state, network.as_deref());
    let ((status, metadata), server) = future::join(sample, server).await;
    let (postgres, postgres_error) = match server.transpose() {
        Ok(observed) => (observed.map(Box::new), None),
        Err(error) => (None, Some(SampleFailure::Postgres { container: id.clone(), error: Box::new(error) })),
    };
    let metadata = metadata.map(|error| SampleFailure::ContainerStart { container: id.clone(), error: Box::new(error) });
    Ok((id, ContainerObservation { name, application, postgres, status }, [metadata, postgres_error, invalid_application]))
}

async fn postgres(docker: &Docker, id: &str) -> Result<Postgres, MetricsError> {
    let command = ["psql", "-XqAt", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c", Postgres::QUERY];
    let options = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
    serde_json::from_slice(&docker.output(id, options).await?).map_err(MetricsError::from)
}
