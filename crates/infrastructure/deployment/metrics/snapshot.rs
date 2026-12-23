use core::fmt;
use core::ops::Deref;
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
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::statistics::{Observation, observe};
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::Member;
use zirbana_placement::catalog::postgres::{POOLER, POOLER_PORT};
use zirbana_postgres::pgbouncer;
use zirbana_postgres::pgbouncer::statistics::PoolerSample;
use zirbana_state::record::{Instance, Record};

use super::{CollectionError, Sampling};
use crate::DeploymentError;
use crate::ownership::{WorkloadLabel, labelled, unit};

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
    pub(super) postgres: Option<Box<zirbana_postgres::statistics::ServerSample>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) redis: Option<Box<zirbana_valkey::statistics::ServerSample>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pooler: Option<Box<PoolerSample>>,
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
        #[serde(serialize_with = "reported")]
        error: Arc<DeploymentError>,
    },
    #[error("sample container {container}")]
    Deadline {
        container: String,
        #[source]
        #[serde(serialize_with = "reported")]
        error: Box<CollectionError>,
    },
    #[error("sample {member} {container}")]
    Service {
        container: String,
        member: Member,
        #[source]
        #[serde(serialize_with = "reported")]
        error: Box<CollectionError>,
    },
    #[error("sample PgBouncer {container}")]
    Pooler {
        container: String,
        #[source]
        #[serde(serialize_with = "reported")]
        error: Box<CollectionError>,
    },
    #[error("Docker application label for {container}")]
    Application {
        container: String,
        #[source]
        #[serde(serialize_with = "reported")]
        error: Box<InvalidValue>,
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

fn application<'process, S: Serializer>(application: impl Into<Option<&'process ProcessReference>>, serializer: S) -> Result<S::Ok, S::Error> {
    match application.into() {
        Some(process) => serializer.collect_str(&process.hostname()),
        None => serializer.serialize_none(),
    }
}

fn diagnostic<S: Serializer>(error: &impl fmt::Display, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(error) }

fn reported<T: Deref<Target: core::error::Error>, S: Serializer>(error: &T, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(&**error)) }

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
        let pools = record
            .into_iter()
            .flat_map(|record| &record.instances)
            .filter(|(_, instance)| instance.postgres.is_some() || instance.ports.contains_key(&POOLER_PORT))
            .filter_map(|(name, instance)| Some((unit(project, name, Some(POOLER)).ok()?, (name, instance))))
            .collect::<BTreeMap<_, _>>();
        let (containers, failures) = stream::iter(held.into_iter().filter(|container| project.runs_currently(container)))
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
    let running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
    let (name, proxy) = container.names.as_deref().map_or((None, None), |names| {
        let matched = names.iter().map(|raw| raw.trim_start_matches('/')).find_map(|trimmed| pools.get(trimmed).copied().map(|entry| (trimmed, entry)));
        match matched {
            Some((trimmed, entry)) => (Some(trimmed.to_owned()), running.then_some(entry)),
            None => (names.first().map(|raw| raw.trim_start_matches('/').to_owned()), None),
        }
    });
    let id = container.id.filter(|id| !id.is_empty()).ok_or_else(|| SampleFailure::ContainerId { name: name.clone().unwrap_or_else(|| "an unnamed container".to_owned()) })?;
    let _slot = match sampling.until {
        Some(until) => timeout_at(until, sampling.containers.acquire())
            .await
            .map_err(|source| SampleFailure::Deadline { container: id.clone(), error: Box::new(CollectionError::Deadline { operation: "acquire container sampling slot", source }) })?,
        None => sampling.containers.acquire().await,
    };
    let deadline = sampling.deadline();
    let (application, invalid_application) = match labelled(container.labels.as_ref(), WorkloadLabel::Application).map(ProcessReference::from_hostname).transpose() {
        Ok(application) => (application, None),
        Err(error) => (None, Some(SampleFailure::Application { container: id.clone(), error: Box::new(error) })),
    };
    let service = [Member::Postgres, Member::Redis, Member::Valkey].into_iter().find(|&member| running && labelled(container.labels.as_ref(), WorkloadLabel::Member) == Some(member.into()));
    let server = OptionFuture::from(service.map(async |member| {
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
        proxy.map(async |(pool, instance)| timeout_at(deadline, observe_pooler(docker, pool, instance)).await.map_err(|source| CollectionError::Deadline { operation: "sample PgBouncer", source })?),
    );
    let (status, server, pooler) = future::join3(observe(docker.api(), &id, deadline), server, pooler).await;
    let (postgres, redis, service_error) = match server {
        Some(Ok(Either::Left(postgres))) => (Some(Box::new(postgres)), None, None),
        Some(Ok(Either::Right(redis))) => (None, Some(Box::new(redis)), None),
        Some(Err(error)) => (None, None, Some(error)),
        None => (None, None, None),
    };
    let (pooler, pooler_error) = match pooler {
        Some(Ok(sample)) => (Some(Box::new(sample)), None),
        Some(Err(error)) => (None, Some(SampleFailure::Pooler { container: id.clone(), error: Box::new(error) })),
        None => (None, None),
    };
    Ok((id, ContainerObservation { name, application, postgres, redis, pooler, status }, [service_error, pooler_error, invalid_application]))
}

async fn postgres(docker: &Docker, id: &str) -> Result<zirbana_postgres::statistics::ServerSample, CollectionError> {
    let command = ["psql", "-XqAt", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1"];
    let options = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
    let output = docker.capture(id, options, Some(zirbana_postgres::statistics::ServerSample::QUERY.as_bytes()), Limits { .. }).await?;
    Ok(zirbana_postgres::statistics::ServerSample::from_json(&output.success(id, command.join(" "))?)?)
}

async fn observe_pooler(docker: &Docker, name: &Name, instance: &Instance) -> Result<PoolerSample, CollectionError> {
    let port = crate::shares::postgres_port(instance, name, POOLER_PORT)?;
    crate::shares::with_pooler(docker, port, crate::shares::postgres_admin(instance, name)?, async |port, password| {
        Ok(pgbouncer::with_session(port, password, async |connection| PoolerSample::observe(connection).await).await?)
    })
    .await
}

async fn redis(docker: &Docker, id: &str, member: Member) -> Result<zirbana_valkey::statistics::ServerSample, CollectionError> {
    let command = [format!("{member}-cli"), "-e".to_owned(), "--raw".to_owned(), "INFO".to_owned(), "ALL".to_owned()];
    let options = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
    let output = docker.output(id, options).await?;
    Ok(zirbana_valkey::statistics::ServerSample::from_info(core::str::from_utf8(&output)?, Timestamp::now()))
}
