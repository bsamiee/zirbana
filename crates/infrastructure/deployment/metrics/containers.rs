use core::fmt;
use std::collections::BTreeMap;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use opentelemetry_proto::tonic::metrics::v1::Metric;
use serde::{Serialize, Serializer};
use serde_with::{DisplayFromStr, serde_as, skip_serializing_none};
use zirbana::reference::ProcessReference;
use zirbana_docker::containers::names;
use zirbana_docker::statistics::ContainerUsage;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{POOLER, POOLER_PORT};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample as PostgresSample};
use zirbana_valkey::ServerSample as ValkeySample;
use zirbana_valkey::container::Engine;

use super::Sampling;
use crate::DeploymentError;
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::record::{InstanceRecord, Record};
use crate::report::ErrorReport;
use crate::services::ServiceTarget;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
pub(super) struct ContainerSamples {
    #[serde_as(as = "DisplayFromStr")]
    pub(super) project: Project,
    pub(super) containers: BTreeMap<String, ContainerSample>,
    failures: Vec<SampleFailure>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize)]
pub(super) struct ContainerSample {
    #[serialize_always]
    pub(super) name: Option<String>,
    #[serde(serialize_with = "hostname")]
    pub(super) application: Option<ProcessReference>,
    #[serde(flatten)]
    server: Option<ServerSample>,
    sizes: Option<DatabaseSizes>,
    pooler: Option<Box<PoolerSample>>,
    #[serde(flatten)]
    status: ContainerUsage,
}

#[derive(Debug, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
enum ServerSample {
    Postgres(Box<PostgresSample>),
    Redis(Box<ValkeySample>),
}

#[serde_as]
#[derive(Debug, Serialize)]
struct SampleFailure {
    subject: String,
    #[serde_as(serialize_as = "ErrorReport")]
    error: DeploymentError,
}

impl ContainerSamples {
    pub(super) async fn observe(docker: &Docker, project: &Project, record: &Record, sampling: &Sampling) -> Result<Self, DeploymentError> {
        let held = sampling.within("list project containers", docker.project_containers(project)).await?;
        let pools = record
            .instances
            .iter()
            .filter(|(_, instance)| instance.postgres.is_some() || instance.ports.contains_key(&POOLER_PORT))
            .filter_map(|(name, instance)| {
                Some((unit(project, name, Some(POOLER)).ok()?, ServiceTarget { docker, project, stored: InstanceRecord { name, instance }, bound: sampling.parallel }))
            })
            .collect::<BTreeMap<_, _>>();
        let running = held.into_iter().filter(|container| project.runs_currently(container)).filter_map(|container| Some((container.id.clone()?, container)));
        let sampled = stream::iter(running).map(|(id, container)| read(docker, id, container, &pools, sampling)).buffered(sampling.parallel.get());
        let (containers, failures): (_, Vec<_>) = sampled.unzip().await;
        Ok(Self { project: project.clone(), containers, failures: failures.into_iter().flatten().collect() })
    }

    pub(super) fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|sample| sample.status.container.is_err() || sample.status.sample.is_err()) }
}

impl ContainerSample {
    pub(super) fn metrics(&self) -> impl Iterator<Item = Metric> {
        let Self { status, server, sizes, pooler, .. } = self;
        let server = server.iter().flat_map(|server| match server {
            ServerSample::Postgres(server) => server.metrics().collect::<Vec<_>>(),
            ServerSample::Redis(server) => server.metrics().collect(),
        });
        status.metrics().chain(server).chain(sizes.iter().flat_map(DatabaseSizes::metrics)).chain(pooler.iter().flat_map(|pooler| pooler.metrics()))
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
            sample.server.iter().try_for_each(|server| write!(out, "{server}"))?;
            sample.sizes.iter().try_for_each(|sizes| write!(out, "{sizes}"))?;
            sample.pooler.iter().try_for_each(|server| write!(out, "{server}"))?;
            write!(out, "{}", sample.status)
        })?;
        self.failures.iter().try_for_each(|SampleFailure { subject, error }| writeln!(out, "  {subject}: {}", std::error::Report::new(error)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read(docker: &Docker, id: String, container: ContainerSummary, pools: &BTreeMap<String, ServiceTarget<'_>>, sampling: &Sampling) -> ((String, ContainerSample), Vec<SampleFailure>) {
    let names = names(&container).collect::<Vec<_>>();
    let pool = names.iter().find_map(|name| pools.get(*name).map(|target| (*name, *target)));
    let name = pool.map(|(name, _)| name).or_else(|| names.first().copied()).map(str::to_owned);
    let failure = |subject: &str, error: DeploymentError| SampleFailure { subject: format!("{subject} {id}"), error };
    let is_running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
    let labels = container.labels.as_ref();
    let application = labelled(labels, WorkloadLabel::Application).and_then(|label| ProcessReference::from_hostname(label).ok());
    let run_engine =
        [ServiceEngine::Postgres, ServiceEngine::Redis, ServiceEngine::Valkey].into_iter().find(|&engine| is_running && labelled(labels, WorkloadLabel::ServiceEngine) == Some(engine.into()));
    let server = OptionFuture::from(run_engine.map(async |engine| {
        let sampled = async {
            Ok::<_, DeploymentError>(match engine {
                ServiceEngine::Postgres => ServerSample::Postgres(Box::new(zirbana_postgres::docker::sample(docker, &id).await?)),
                ServiceEngine::Valkey => ServerSample::Redis(Box::new(Engine::Valkey.sample(docker, &id).await?)),
                _ => ServerSample::Redis(Box::new(Engine::Redis.sample(docker, &id).await?)),
            })
        };
        sampling.within("sample the service", sampled).await.map_err(|error| failure(&engine.to_string(), error))
    }));
    let sizes = OptionFuture::from(run_engine.filter(|&engine| engine == ServiceEngine::Postgres).map(async |_| {
        let sampled = async { Ok::<_, DeploymentError>(zirbana_postgres::docker::sample(docker, &id).await?) };
        sampling.within("measure the databases", sampled).await.map_err(|error| failure("databases of", error))
    }));
    let pooler = OptionFuture::from(pool.filter(|_| is_running).map(async |(_, target)| {
        let sampled = async { Ok::<_, DeploymentError>(target.postgres()?.endpoints.with_pooler(async |connection| PoolerSample::observe(connection).await).await?.map(Box::new)) };
        sampling.within("sample PgBouncer", sampled).await.map_err(|error| failure("PgBouncer", error))
    }));
    let (status, server, sizes, pooler) = tokio::join!(docker.statistics(&id, None, sampling.deadline()), server, sizes, pooler);
    let ((server, unserved), (sizes, unmeasured), (pooler, unpooled)) = (separate(server), separate(sizes), separate(pooler));
    let sample = ContainerSample { name, application, server, sizes, pooler: pooler.flatten(), status };
    ((id, sample), unserved.into_iter().chain(unmeasured).chain(unpooled).collect())
}

fn separate<T, E>(outcome: Option<Result<T, E>>) -> (Option<T>, Option<E>) { outcome.map_or((None, None), |outcome| outcome.map_or_else(|error| (None, Some(error)), |value| (Some(value), None))) }

#[expect(clippy::ref_option, reason = "serde hands each field to its serializer by reference")]
fn hostname<S: Serializer>(application: &Option<ProcessReference>, serializer: S) -> Result<S::Ok, S::Error> {
    application.as_ref().map(|process| process.hostname().to_string()).serialize(serializer)
}
