use std::collections::BTreeSet;
use std::sync::Arc;

use bollard::models::{ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, HealthStatusEnum};
use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::CONTAINER_ID;
use zirbana_docker::{Docker, DockerError, Label, containers::names};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::sample;
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::replication::RecoveryPoint;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample};
use zirbana_telemetry::metrics::number;
use zirbana_terminal::process::{CommandError, ExitStatus};
use zirbana_valkey::container::Container;

use super::{Reading, Sampler, Subject, failures};
use crate::DeploymentError;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled, service_engine};
use crate::observation::{container_name, workload};
use crate::plan::inventory::each;
use crate::services::ServiceTarget;
use crate::services::routers::Routing;
use crate::state::record::{Engine, Record};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subject {
    pub(super) fn online(&self, is_online: bool) -> Reading { self.measured("postgres-state", self.gauge("postgres.up", "1", number(is_online.into()))) }
}

impl Sampler<'_> {
    pub(super) async fn containers(&self, docker: &Docker, servers: &Record) -> Vec<Reading> {
        let listed = self.sampling.within("list project containers", docker.project_containers(self.project)).await;
        let running = listed.map(|containers| containers.into_iter().filter(|container| self.project.runs_currently(container)).collect::<Vec<_>>()).map_err(Arc::new);
        let listing = self.subject([]).reading("docker", running.as_ref().map(Vec::len).map_err(Arc::clone));
        let Ok(containers) = running else { return vec![listing] };
        let present = containers.iter().flat_map(names).collect::<BTreeSet<_>>();
        let absent = servers.instances.keys().filter_map(|instance| {
            let name = Some(ServiceRole::Server.container_name(self.project, instance)).filter(|name| !present.contains(name.as_str()))?;
            let component = Component::Service { instance: instance.0.clone(), role: ServiceRole::Server };
            Some(Subject::new(workload(&self.identity, Some(&component), Some(&name), None), []).online(false))
        });
        let absent = absent.collect::<Vec<_>>();
        let sampled = each(&containers, self.sampling.parallel, async |container| self.container(docker, servers, container).await).await;
        chain!([listing], absent, sampled.into_iter().flatten()).collect()
    }

    async fn container(&self, docker: &Docker, servers: &Record, container: &ContainerSummary) -> Vec<Reading> {
        let (id, labels) = (container.id.as_deref().unwrap_or_default(), container.labels.as_ref());
        let (component, engine) = (Component::read(labels), service_engine(labels));
        let name = container_name(component.as_ref(), labelled(labels, Label::Name), names(container).next());
        let identity = workload(&self.identity, component.as_ref(), name, labelled(labels, WorkloadLabel::Release));
        let subject = Subject::new(identity, [KeyValue::new(CONTAINER_ID, id.to_owned()), KeyValue::new("zirbana.project", self.project.to_string())]);
        let serving = async {
            match (engine, engine.and_then(Engine::of), &component) {
                _ if container.state != Some(ContainerSummaryStateEnum::RUNNING) => Vec::new(),
                (_, Some(Engine::Postgres(_)), _) => {
                    let activity = self.sampling.within("sample the service", sample::<ServerSample>(docker, id));
                    let sizes = self.sampling.within("measure the databases", sample::<DatabaseSizes>(docker, id));
                    let archived = self.sampling.within("read how far the log is archived", sample::<RecoveryPoint>(docker, id));
                    let (activity, sizes, archived) = tokio::join!(activity, sizes, archived);
                    let archived = archived.map(|point| point.metrics().collect::<Vec<_>>());
                    vec![subject.reading("postgres", activity), subject.reading("postgres-sizes", sizes), subject.reading("postgres-archive", archived)]
                }
                (Some(service), Some(Engine::KeyValue(engine)), _) => {
                    let server = Container { docker, namespace: &self.project.namespace, name: id, engine };
                    vec![subject.reading(service.into(), self.sampling.within("sample the service", server.statistics()).await)]
                }
                (_, _, Some(Component::Service { instance, role: ServiceRole::Pooler })) => {
                    let pooled = async {
                        let target = ServiceTarget { docker, project: self.project, stored: servers.only(instance)?, bound: self.sampling.parallel };
                        Ok::<_, DeploymentError>(target.postgres()?.with_pooler(async |connection| PoolerSample::observe(connection).await).await?)
                    };
                    self.sampling.within("sample PgBouncer", pooled).await.transpose().map(|pools| subject.reading("pgbouncer", pools)).into_iter().collect()
                }
                (_, _, Some(Component::Service { instance, role: ServiceRole::Router })) => {
                    let pooled = async {
                        let routing = Routing::read(&self.machine, self.project, instance).await?;
                        OptionFuture::from(routing.as_ref().map(|routing| routing.sample(docker))).await.transpose()
                    };
                    self.sampling.within("sample PgBouncer", pooled).await.transpose().map(|pools| subject.reading("pgbouncer", pools)).into_iter().collect()
                }
                _ => Vec::new(),
            }
        };
        let (usage, served) = tokio::join!(docker.statistics(id, None, self.sampling.deadline()), Box::pin(serving));
        let online = (engine == Some(ServiceEngine::Postgres)).then(|| match &usage.container {
            _ if served.iter().any(|reading| reading.sample.is_some()) => Some(true),
            _ if served.iter().any(is_refused) => Some(false),
            Ok(state) if state.status != ContainerStateStatusEnum::RUNNING || state.health == Some(HealthStatusEnum::UNHEALTHY) => Some(false),
            Ok(state) => (state.health == Some(HealthStatusEnum::HEALTHY)).then_some(true),
            Err(_) => None,
        });
        let unread = failures([usage.container.as_ref().err(), usage.sample.as_ref().err()].into_iter().flatten());
        let used = Reading { failure: unread, ..subject.measured("container", usage) };
        chain!([used], online.flatten().map(|is_online| subject.online(is_online)), served).collect()
    }
}

fn is_refused(reading: &Reading) -> bool {
    const BAD_CONNECTION: u32 = 2;
    let Some(DeploymentError::Postgres(PostgresError::Docker(failure))) = reading.failure.as_deref() else { return false };
    matches!(**failure, DockerError::Exited { source: CommandError { status: ExitStatus::Exited(BAD_CONNECTION), .. }, .. })
}
