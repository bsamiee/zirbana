use core::fmt;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use bollard::models::{ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, HealthStatusEnum};
use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Either;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME};
use serde::{Serialize, Serializer};
use serde_with::{DisplayFromStr, serde_as, skip_serializing_none};
use zirbana::reference::{Kind, ProcessReference};
use zirbana_docker::{Docker, Label, Project, containers::names, statistics::ContainerUsage};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{POOLER, POOLER_PORT};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::statistics::{self, DatabaseSizes};
use zirbana_telemetry::ServiceIdentity;
use zirbana_valkey::container::Engine;

use super::{Reading, Sampling, databases};
use crate::DeploymentError;
use crate::observation::{APPLICATION, workload};
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::record::{InstanceRecord, Record};
use crate::{report::ErrorReport, services::ServiceTarget};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ContainerSamples {
    #[serde_as(as = "DisplayFromStr")]
    #[schemars(with = "String")]
    pub(super) project: Project,
    pub(super) containers: BTreeMap<String, ContainerSample>,
    failures: Vec<SampleFailure>,
    unstarted: Vec<String>,
    #[schemars(with = "String")]
    observed: Timestamp,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ContainerSample {
    #[serialize_always]
    name: Option<String>,
    instance: Option<String>,
    #[serde(serialize_with = "hostname")]
    #[schemars(with = "Option<String>")]
    application: Option<ProcessReference>,
    release: Option<String>,
    #[serde(skip)]
    engine: Option<ServiceEngine>,
    #[schemars(with = "String")]
    observed: Timestamp,
    #[serde(flatten)]
    server: Option<ServerSample>,
    sizes: Option<DatabaseSizes>,
    pooler: Option<Box<PoolerSample>>,
    #[serde(flatten)]
    status: ContainerUsage,
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ServerSample {
    Postgres(Box<statistics::ServerSample>),
    Redis(Box<zirbana_valkey::ServerSample>),
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct SampleFailure {
    subject: String,
    source: &'static str,
    #[schemars(with = "String")]
    observed: Timestamp,
    #[serde_as(serialize_as = "ErrorReport")]
    #[schemars(with = "String")]
    error: Arc<DeploymentError>,
}

impl ContainerSamples {
    pub(super) async fn observe(docker: &Docker, project: &Project, record: &Record, sampling: &Sampling) -> Result<Self, DeploymentError> {
        let held = sampling.within("list project containers", docker.project_containers(project)).await?;
        let observed = Timestamp::now();
        let running = held.into_iter().filter(|container| project.runs_currently(container)).filter_map(|mut container| Some((container.id.take()?, container))).collect::<Vec<_>>();
        let unstarted = record
            .instances
            .keys()
            .filter(|name| {
                let expected = project.container_name(name);
                running.iter().all(|(_, container)| !names(container).any(|unit| unit == expected))
            })
            .map(|name| format!("{}:{name}", Kind::Container))
            .collect();
        let pools = record
            .instances
            .iter()
            .filter(|(_, instance)| instance.postgres.is_some() || instance.ports.contains_key(&POOLER_PORT))
            .filter_map(|(name, instance)| Some((unit(project, name, Some(POOLER)).ok()?, ServiceTarget { docker, project, stored: InstanceRecord { name, instance }, bound: sampling.parallel })))
            .collect::<BTreeMap<_, _>>();
        let sampled = stream::iter(running).map(|(id, container)| read(docker, id, container, &pools, sampling)).buffered(sampling.parallel.get());
        let (containers, failures): (_, Vec<_>) = sampled.unzip().await;
        Ok(Self { project: project.clone(), containers, failures: failures.into_iter().flatten().collect(), unstarted, observed })
    }

    pub(super) fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|sample| sample.status.container.is_err() || sample.status.sample.is_err()) }

    pub(super) fn attempts(&self, machine: &ServiceIdentity) -> impl Iterator<Item = Reading> {
        let services = self.containers.iter().flat_map(move |(id, sample)| {
            let service = sample.identity(machine);
            let observed = sample.observed;
            let attempt = |source, result: Result<(), Arc<DeploymentError>>| Reading::new(service.clone(), source, observed, sample.attributes(&self.project, id), result.map(|()| Vec::new()));
            let report = |error| Arc::new(DeploymentError::Reported(Report::new(error).to_string()));
            let inspect = attempt("container", sample.status.container.as_ref().map(|_| ()).map_err(report));
            let usage = sample.status.sample.as_ref().map(|_| ()).map_err(report);
            let usage = (!matches!(sample.status.sample, Ok(None))).then(|| attempt("container-usage", usage));
            let server = sample.server.as_ref().and(sample.engine).map(<&str>::from);
            let sampled = server.into_iter().chain(sample.sizes.as_ref().map(|_| "postgres-sizes")).chain(sample.pooler.as_ref().map(|_| "pgbouncer"));
            let attempts = sampled.map(|source| attempt(source, Ok(()))).collect::<Vec<_>>();
            let online = (sample.engine == Some(ServiceEngine::Postgres)).then(|| sample.online()).flatten().map(|active| postgres_status(service, observed, active));
            core::iter::once(inspect).chain(usage).chain(attempts).chain(online)
        });
        let failures = self.failures.iter().map(|sample| {
            let held = self.containers.get(&sample.subject);
            let identity = held.map_or_else(|| machine.clone(), |container| container.identity(machine));
            let attributes = held.into_iter().flat_map(|container| container.attributes(&self.project, &sample.subject));
            Reading::new(identity, sample.source, sample.observed, attributes, Err(Arc::clone(&sample.error)))
        });
        let unstarted = self.unstarted.iter().map(|name| postgres_status(workload(machine, None, Some(name), None, None), self.observed, false));
        services.chain(failures).chain(unstarted)
    }
}

impl ContainerSample {
    pub(super) fn identity(&self, machine: &ServiceIdentity) -> ServiceIdentity {
        workload(machine, self.application.as_ref(), self.instance.as_deref(), self.name.as_deref(), self.release.as_deref())
    }

    pub(super) fn attributes(&self, project: &Project, id: &str) -> impl Iterator<Item = KeyValue> {
        [
            Some(KeyValue::new(CONTAINER_ID, id.to_owned())),
            Some(KeyValue::new("zirbana.project", project.to_string())),
            self.name.as_ref().map(|name| KeyValue::new(CONTAINER_NAME, name.clone())),
            self.application.as_ref().map(|process| KeyValue::new(APPLICATION, process.hostname().to_string())),
        ]
        .into_iter()
        .flatten()
    }

    fn online(&self) -> Option<bool> {
        match (&self.server, &self.status.container) {
            (Some(ServerSample::Postgres(_)), _) => Some(true),
            _ if self.sizes.is_some() => Some(true),
            (_, Ok(status)) if status.status != ContainerStateStatusEnum::RUNNING || status.health == Some(HealthStatusEnum::UNHEALTHY) => Some(false),
            (_, Ok(status)) if status.health == Some(HealthStatusEnum::HEALTHY) => Some(true),
            _ => None,
        }
    }

    pub(super) fn metrics(&self) -> impl Iterator<Item = Metric> {
        let Self { status, server, sizes, pooler, .. } = self;
        let server = server.iter().flat_map(|server| match server {
            ServerSample::Postgres(server) => Either::Left(server.metrics()),
            ServerSample::Redis(server) => Either::Right(server.metrics()),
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
        self.failures.iter().try_for_each(|SampleFailure { subject, source, error, .. }| writeln!(out, "  {source} {subject}: {}", Report::new(error)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read(docker: &Docker, id: String, container: ContainerSummary, pools: &BTreeMap<String, ServiceTarget<'_>>, sampling: &Sampling) -> ((String, ContainerSample), Vec<SampleFailure>) {
    let pool = names(&container).find_map(|name| pools.get(name).map(|target| (name, *target)));
    let name = pool.map(|(name, _)| name).or_else(|| names(&container).next()).map(str::to_owned);
    let observed = Timestamp::now();
    let failure = |source, error: DeploymentError| SampleFailure { subject: id.clone(), source, observed, error: Arc::new(error) };
    let is_running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
    let labels = container.labels.as_ref();
    let instance = labelled(labels, Label::Name).map(str::to_owned);
    let application = labelled(labels, WorkloadLabel::Application).and_then(|label| ProcessReference::from_hostname(label).ok());
    let release = labelled(labels, WorkloadLabel::Release).map(str::to_owned);
    let label = labelled(labels, WorkloadLabel::ServiceEngine);
    let engine = [ServiceEngine::Postgres, ServiceEngine::Redis, ServiceEngine::Valkey].into_iter().find(|&engine| label == Some(engine.into()));
    let running = engine.filter(|_| is_running);
    let server = OptionFuture::from(running.map(async |database| {
        let sampled = async {
            Ok::<_, DeploymentError>(match database {
                ServiceEngine::Postgres => ServerSample::Postgres(Box::new(zirbana_postgres::docker::sample(docker, &id).await?)),
                ServiceEngine::Valkey => ServerSample::Redis(Box::new(Engine::Valkey.sample(docker, &id).await?)),
                _ => ServerSample::Redis(Box::new(Engine::Redis.sample(docker, &id).await?)),
            })
        };
        sampling.within("sample the service", sampled).await.map_err(|error| failure(database.into(), error))
    }));
    let sizes = OptionFuture::from(running.filter(|&database| database == ServiceEngine::Postgres).map(async |_| {
        let sampled = async { Ok::<_, DeploymentError>(zirbana_postgres::docker::sample(docker, &id).await?) };
        sampling.within("measure the databases", sampled).await.map_err(|error| failure("postgres-sizes", error))
    }));
    let pooler = OptionFuture::from(pool.filter(|_| is_running).map(async |(_, target)| {
        let sampled = async { Ok::<_, DeploymentError>(target.postgres()?.endpoints.with_pooler(async |connection| PoolerSample::observe(connection).await).await?.map(Box::new)) };
        sampling.within("sample PgBouncer", sampled).await.map_err(|error| failure("pgbouncer", error))
    }));
    let (status, server, sizes, pooler) = tokio::join!(docker.statistics(&id, None, sampling.deadline()), server, sizes, pooler);
    let ((server, unserved), (sizes, unmeasured), (pooler, unpooled)) = (separate(server), separate(sizes), separate(pooler));
    let sample = ContainerSample { name, instance, application, release, engine, observed, server, sizes, pooler: pooler.flatten(), status };
    ((id, sample), unserved.into_iter().chain(unmeasured).chain(unpooled).collect())
}

fn postgres_status(identity: ServiceIdentity, at: Timestamp, active: bool) -> Reading { Reading::new(identity, "postgres-state", at, [], Ok(databases::up(at, active).collect())) }

fn separate<T, E>(outcome: Option<Result<T, E>>) -> (Option<T>, Option<E>) { outcome.map_or((None, None), |outcome| outcome.map_or_else(|error| (None, Some(error)), |value| (Some(value), None))) }

#[expect(clippy::ref_option, reason = "serde hands each field to its serializer by reference")]
fn hostname<S: Serializer>(application: &Option<ProcessReference>, serializer: S) -> Result<S::Ok, S::Error> {
    application.as_ref().map(|process| process.hostname().to_string()).serialize(serializer)
}
