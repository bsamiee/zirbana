use core::fmt;
use std::collections::BTreeMap;
use std::io;

use bollard::models::{ContainerSummary, ExecConfig};
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use serde::{Serialize, Serializer};
use serde_with::{DisplayFromStr, serde_as, skip_serializing_none};
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::statistics::ContainerUsage;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{POOLER, POOLER_PORT};
use zirbana_postgres::pgbouncer::{self, PoolerSample};
use zirbana_postgres::statistics::ServerSample as PostgresSample;
use zirbana_valkey::statistics::ServerSample as ValkeySample;

use super::Sampling;
use crate::containers::with_loopback;
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::record::{InstanceRecord, Record};
use crate::report::outcomes::ErrorReport;
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
pub(super) struct ContainerSamples {
    #[serde_as(as = "DisplayFromStr")]
    pub(super) project: Project,
    pub(super) containers: BTreeMap<String, ContainerSample>,
    pub(super) failures: Vec<SampleFailure>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize)]
pub(super) struct ContainerSample {
    #[serialize_always]
    pub(super) name: Option<String>,
    #[serde(serialize_with = "hostname")]
    pub(super) application: Option<ProcessReference>,
    postgres: Option<Box<PostgresSample>>,
    redis: Option<Box<ValkeySample>>,
    pooler: Option<Box<PoolerSample>>,
    #[serde(flatten)]
    status: ContainerUsage,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub(super) struct SampleFailure {
    pub(super) subject: String,
    #[serde_as(serialize_as = "ErrorReport")]
    pub(super) error: DeploymentError,
}

impl ContainerSamples {
    pub(super) async fn observe(docker: &Docker, project: &Project, record: Option<&Record>, sampling: &Sampling) -> Result<Self, DeploymentError> {
        let held = sampling.within("list project containers", docker.project_containers(project)).await?;
        let pools = record
            .into_iter()
            .flat_map(|record| &record.instances)
            .filter(|(_, instance)| instance.postgres.is_some() || instance.ports.contains_key(&POOLER_PORT))
            .filter_map(|(name, instance)| Some((unit(project, name, Some(POOLER)).ok()?, InstanceRecord { name, instance })))
            .collect::<BTreeMap<_, _>>();
        let sampled = stream::iter(held.into_iter().filter(|container| project.runs_currently(container)))
            .map(|container| read(docker, container, &pools, sampling))
            .buffered(sampling.parallel.get())
            .collect::<Vec<_>>()
            .await;
        let (containers, failures): (Vec<_>, Vec<_>) = sampled.into_iter().unzip();
        Ok(Self { project: project.clone(), containers: containers.into_iter().flatten().collect(), failures: failures.into_iter().flatten().collect() })
    }

    pub(super) fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|sample| sample.status.container.is_err() || sample.status.sample.is_err()) }
}

impl ContainerSample {
    pub(super) fn metrics(&self) -> impl Iterator<Item = Metric> {
        let Self { status, postgres, redis, pooler, .. } = self;
        let services = postgres.iter().flat_map(|server| server.metrics()).chain(redis.iter().flat_map(|server| server.metrics())).chain(pooler.iter().flat_map(|server| server.metrics()));
        status.metrics().chain(services)
    }
}

impl fmt::Display for ContainerSamples {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Project {} · {} containers", self.project, self.containers.len())?;
        self.containers.iter().try_for_each(|(id, sample)| {
            match sample.name.as_deref() {
                Some(name) => writeln!(out, "{name} ({id})"),
                None => writeln!(out, "{id}"),
            }?;
            sample.postgres.iter().try_for_each(|server| write!(out, "{server}"))?;
            sample.redis.iter().try_for_each(|server| write!(out, "{server}"))?;
            sample.pooler.iter().try_for_each(|server| write!(out, "{server}"))?;
            write!(out, "{}", sample.status)
        })?;
        self.failures.iter().try_for_each(|SampleFailure { subject, error }| writeln!(out, "  {subject}: {}", std::error::Report::new(error)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read(docker: &Docker, container: ContainerSummary, pools: &BTreeMap<String, InstanceRecord<'_>>, sampling: &Sampling) -> (Option<(String, ContainerSample)>, Vec<SampleFailure>) {
    let names = container.names.iter().flatten().map(|raw| raw.trim_start_matches('/')).collect::<Vec<_>>();
    let pool = names.iter().find_map(|name| pools.get(*name).map(|stored| (*name, *stored)));
    let name = pool.map(|(name, _)| name).or_else(|| names.first().copied()).map(str::to_owned);
    let Some(id) = container.id.as_ref().filter(|id| !id.is_empty()) else {
        let subject = name.unwrap_or_else(|| "an unnamed container".to_owned());
        let error = DockerError::Missing { subject: format!("ID of {subject}") }.into();
        return (None, vec![SampleFailure { subject, error }]);
    };
    let failure = |subject: &str, error: DeploymentError| SampleFailure { subject: format!("{subject} {id}"), error };
    let _slot = match sampling.slot().await {
        Ok(slot) => slot,
        Err(error) => return (None, vec![failure("container", error)]),
    };
    let running = container.state == Some(bollard::models::ContainerSummaryStateEnum::RUNNING);
    let labels = container.labels.as_ref();
    let application = labelled(labels, WorkloadLabel::Application).map(ProcessReference::from_hostname).transpose().map_err(|invalid| failure("application label of", PlanError::from(invalid).into()));
    let selected =
        [ServiceEngine::Postgres, ServiceEngine::Redis, ServiceEngine::Valkey].into_iter().find(|&candidate| running && labelled(labels, WorkloadLabel::ServiceEngine) == Some(candidate.into()));
    let server = OptionFuture::from(selected.map(async |engine| {
        let sampled = async {
            match engine {
                ServiceEngine::Postgres => postgres(docker, id).await.map(Either::Left),
                _ => valkey(docker, id, engine).await.map(Either::Right),
            }
        };
        sampling.within("sample the service", sampled).await.map_err(|error| failure(&engine.to_string(), error))
    }));
    let pooler = OptionFuture::from(
        pool.filter(|_| running).map(async |(_, stored)| sampling.within("sample PgBouncer", pool_sample(docker, stored)).await.map(Box::new).map_err(|error| failure("PgBouncer", error))),
    );
    let (status, server, pooler) = tokio::join!(docker.statistics(id, None, sampling.deadline()), server, pooler);
    let (server, pooler) = (server.transpose(), pooler.transpose());
    let mut failures = Vec::new();
    let mut answered = |failed| failures.push(failed);
    let application = application.unwrap_or_else(|failed| {
        answered(failed);
        None
    });
    let (postgres, redis) = match server {
        Ok(server) => server.map_or((None, None), |server| server.either(|postgres| (Some(Box::new(postgres)), None), |valkey| (None, Some(Box::new(valkey))))),
        Err(failed) => {
            answered(failed);
            (None, None)
        }
    };
    let pooler = pooler.unwrap_or_else(|failed| {
        answered(failed);
        None
    });
    (Some((id.clone(), ContainerSample { name, application, postgres, redis, pooler, status })), failures)
}

async fn postgres(docker: &Docker, id: &str) -> Result<PostgresSample, DriverError> {
    let command = ["psql", "-XqAt", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1"];
    let options = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
    let output = docker.capture(id, options, Some(PostgresSample::QUERY.as_bytes()), Limits { .. }).await?;
    Ok(PostgresSample::from_json(&output.success(id, command.iter().join(" "))?).map_err(io::Error::other)?)
}

async fn valkey(docker: &Docker, id: &str, engine: ServiceEngine) -> Result<ValkeySample, DriverError> {
    let command = [format!("{engine}-cli"), "-e".to_owned(), "--raw".to_owned(), "INFO".to_owned(), "ALL".to_owned()];
    let output = docker.output(id, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
    Ok(ValkeySample::from_info(core::str::from_utf8(&output).map_err(io::Error::other)?, Timestamp::now()))
}

async fn pool_sample(docker: &Docker, stored: InstanceRecord<'_>) -> Result<PoolerSample, DriverError> {
    let password = stored.secret(Generated::Password)?;
    with_loopback(docker, stored.port(POOLER_PORT)?, async |port| Ok(pgbouncer::with_session(port, password, async |connection| PoolerSample::observe(connection).await).await?)).await
}

#[expect(clippy::ref_option, reason = "serde hands each field to its serializer by reference")]
fn hostname<S: Serializer>(application: &Option<ProcessReference>, serializer: S) -> Result<S::Ok, S::Error> {
    match application {
        Some(process) => serializer.collect_str(&process.hostname()),
        None => serializer.serialize_none(),
    }
}
