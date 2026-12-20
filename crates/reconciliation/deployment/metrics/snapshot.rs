use core::fmt;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use futures::future::{self, OptionFuture};
use futures::{StreamExt, stream};
use itertools::Either;
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use thiserror::Error;
use tokio::time::timeout_at;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Label, Project, labelled, unit};
use zirbana_document::catalog::Member;
use zirbana_document::catalog::postgres::POOLER;
use zirbana_document::error::Refusal;
use zirbana_document::identity::ProcessReference;
use zirbana_document::names::Name;
use zirbana_metrics::docker::{Observation, observe};
use zirbana_metrics::postgres::Postgres;
use zirbana_metrics::postgres::pooler::Pools;
use zirbana_metrics::redis::Redis;
use zirbana_state::record::{Instance, Record};

use super::{CollectionError, Sampling};
use crate::DeploymentError;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) redis: Option<Box<Redis>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pooler: Option<Box<Pools>>,
    #[serde(flatten)]
    pub(super) status: Observation,
}

#[derive(Debug, Serialize, Error)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum SampleFailure {
    #[error("Docker omitted the container ID for {name}")]
    ContainerId { name: String },
    #[error("could not read service placements")]
    Placements {
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Arc<DeploymentError>,
    },
    #[error("{member} {container}: {error}")]
    Service {
        container: String,
        member: Member,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Box<CollectionError>,
    },
    #[error("PgBouncer {container}: {error}")]
    Pooler {
        container: String,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Box<CollectionError>,
    },
    #[error("Docker application label for {container}: {error}")]
    Application {
        container: String,
        #[source]
        #[serde(serialize_with = "diagnostic")]
        error: Box<Refusal>,
    },
}

impl Snapshot {
    #[must_use]
    pub(super) fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|observation| observation.status.container.is_err() || observation.status.sample.is_err()) }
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
            observation.redis.as_ref().map(|server| write!(formatter, "{server}")).transpose()?;
            observation.pooler.as_ref().map(|server| write!(formatter, "{server}")).transpose()?;
            write!(formatter, "{}", observation.status)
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
    pub(super) async fn observe(docker: &Docker, project: &Project, record: Result<&Record, Arc<DeploymentError>>, sampling: &Sampling) -> Result<Self, CollectionError> {
        let held = timeout_at(sampling.deadline(), docker.project_containers(project))
            .await
            .map_err(|source| CollectionError::Deadline { operation: "list project containers", source })?
            .map_err(|source| CollectionError::List { project: project.clone(), source })?;
        let (record, placement_error) = match record {
            Ok(record) => (Some(record), None),
            Err(error) => (None, Some(SampleFailure::Placements { error })),
        };
        let pools =
            record.into_iter().flat_map(|record| &record.instances).filter_map(|(name, instance)| Some((unit(project, name, Some(POOLER)).ok()?, (name, instance)))).collect::<BTreeMap<_, _>>();
        let (containers, failures) = stream::iter(held.into_iter().filter(|container| project.current_container(container)))
            .map(|container| read(docker, container, &pools, sampling))
            .buffered(sampling.parallel.get())
            .fold((BTreeMap::new(), placement_error.into_iter().collect::<Vec<_>>()), async |(mut containers, mut failures), outcome| {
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

async fn read(
    docker: &Docker,
    container: ContainerSummary,
    pools: &BTreeMap<String, (&Name, &Instance)>,
    sampling: &Sampling,
) -> Result<(String, ContainerObservation, [Option<SampleFailure>; 3]), SampleFailure> {
    let name = container.names.and_then(|names| names.into_iter().next()).map(|name| name.trim_start_matches('/').to_owned());
    let id = container.id.ok_or_else(|| SampleFailure::ContainerId { name: name.clone().unwrap_or_else(|| "an unnamed container".to_owned()) })?;
    let (application, invalid_application) = match labelled(container.labels.as_ref(), Label::Application).map(ProcessReference::from_hostname).transpose() {
        Ok(application) => (application, None),
        Err(error) => (None, Some(SampleFailure::Application { container: id.clone(), error: Box::new(error) })),
    };
    let _slot = sampling.containers.acquire().await;
    let deadline = sampling.deadline();
    let running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
    let member = [Member::Postgres, Member::Redis, Member::Valkey].into_iter().find(|&member| running && labelled(container.labels.as_ref(), Label::Member) == Some(member.into()));
    let server = OptionFuture::from(member.map(async |member| {
        let outcome = timeout_at(deadline, async {
            match member {
                Member::Postgres => postgres(docker, &id).await.map(Either::Left),
                _ => redis(docker, &id, member).await.map(Either::Right),
            }
        })
        .await
        .map_err(|source| CollectionError::Deadline { operation: "sample service", source })
        .and_then(core::convert::identity);
        outcome.map_err(|error| SampleFailure::Service { container: id.clone(), member, error: Box::new(error) })
    }));
    let pooler = OptionFuture::from(
        name.as_ref()
            .filter(|_| running)
            .and_then(|name| pools.get(name).copied())
            .map(async |(name, instance)| timeout_at(deadline, observe_pooler(docker, name, instance)).await.map_err(|source| CollectionError::Deadline { operation: "sample PgBouncer", source })?),
    );
    let (status, server, pooler) = future::join3(observe(docker, &id, deadline), server, pooler).await;
    let (postgres, redis, service_error) = match server {
        Some(Ok(Either::Left(postgres))) => (Some(Box::new(postgres)), None, None),
        Some(Ok(Either::Right(redis))) => (None, Some(Box::new(redis)), None),
        Some(Err(error)) => (None, None, Some(error)),
        None => (None, None, None),
    };
    let (pooler, pooler_error) = match pooler {
        Some(Ok(pools)) => (Some(Box::new(pools)), None),
        Some(Err(error)) => (None, Some(SampleFailure::Pooler { container: id.clone(), error: Box::new(error) })),
        None => (None, None),
    };
    Ok((id, ContainerObservation { name, application, postgres, redis, pooler, status }, [service_error, pooler_error, invalid_application]))
}

async fn postgres(docker: &Docker, id: &str) -> Result<Postgres, CollectionError> {
    let command = ["psql", "-XqAt", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c", Postgres::QUERY];
    let options = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
    Ok(Postgres::from_json(&docker.output(id, options).await?)?)
}

async fn observe_pooler(docker: &Docker, name: &Name, instance: &Instance) -> Result<Pools, CollectionError> {
    let address = crate::shares::postgres_address(name, instance)?;
    crate::shares::with_pooler(docker, address.pooler, address.password, async |port, password| {
        Ok(zirbana_shares::postgres::pooler::session(port, password, async |connection| Pools::observe(connection).await).await?)
    })
    .await
}

async fn redis(docker: &Docker, id: &str, member: Member) -> Result<Redis, CollectionError> {
    let command = [format!("{member}-cli"), "-e".to_owned(), "--raw".to_owned(), "INFO".to_owned(), "ALL".to_owned()];
    let options = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
    let output = docker.output(id, options).await?;
    Ok(Redis::from_info(core::str::from_utf8(&output)?, Timestamp::now()))
}
