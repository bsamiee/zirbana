use std::collections::BTreeSet;

use bollard::models::{ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, HealthStatusEnum};
use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DB_SYSTEM_NAME};
use zirbana_docker::{DockerError, Label, ProjectClient, containers::names};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::sample;
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::replication::RecoveryPoint;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::{Instrument, number};
use zirbana_terminal::process::{CommandError, ExitStatus};
use zirbana_valkey::container::Container;

use super::{Reading, Sample, Sampler, Source, Subject, failures};
use crate::DeploymentError;
use crate::host::each;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled, service_engine};
use crate::observation::{container_name, workload};
use crate::services::ServiceTarget;
use crate::services::routers::Routing;
use crate::state::record::{Engine, Record};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subject {
    pub(super) fn online(&self, is_online: bool) -> Reading { self.measured(Source::PostgresState, self.metrics([("postgres.up", "1", Instrument::Gauge, Some(number(is_online.into())))])) }
}

impl Sampler<'_> {
    fn server(&self, identity: ServiceIdentity, id: Option<&str>, engine: Option<&Engine>) -> Subject {
        let container = id.map(|id| KeyValue::new(CONTAINER_ID, id.to_owned()));
        Subject::new(identity, chain!(container, [KeyValue::new("zirbana.project", self.project.to_string())], engine.and_then(system)))
    }

    pub(super) async fn containers(&self, docker: &ProjectClient, servers: &Record) -> Vec<Reading> {
        let listed = match self.within(Source::Docker, docker.summaries()).await {
            Ok(containers) => containers.into_iter().filter(|container| self.project.runs_currently(container)).collect::<Vec<_>>(),
            Err(error) => return vec![self.subject([]).failed(Source::Docker, error)],
        };
        let listing = self.subject([]).measured(Source::Docker, listed.len());
        let present = listed.iter().flat_map(names).collect::<BTreeSet<_>>();
        let absent = servers.instances.keys().filter_map(|instance| {
            let name = Some(ServiceRole::Server.container_name(self.project, instance)).filter(|name| !present.contains(name.as_str()))?;
            let component = Component::Service { instance: instance.0.clone(), role: ServiceRole::Server };
            Some(self.server(workload(&self.identity, Some(&component), Some(&name), None), None, Some(&Engine::Postgres(None))).online(false))
        });
        let sampled = each(&listed, self.parallel, async |container| self.container(docker, servers, container).await).await;
        chain!([listing], absent, sampled.into_iter().flatten()).collect()
    }

    async fn container(&self, docker: &ProjectClient, servers: &Record, container: &ContainerSummary) -> Vec<Reading> {
        let (id, labels) = (container.id.as_deref().unwrap_or_default(), container.labels.as_ref());
        let (component, engine) = (Component::read(labels), service_engine(labels).and_then(Engine::of));
        let name = container_name(component.as_ref(), labelled(labels, Label::Name), names(container).next());
        let identity = workload(&self.identity, component.as_ref(), name, labelled(labels, WorkloadLabel::Release));
        let subject = self.server(identity, Some(id), engine.as_ref());
        let serving = async {
            match &engine {
                _ if container.state != Some(ContainerSummaryStateEnum::RUNNING) => Vec::new(),
                Some(Engine::Postgres(_)) => {
                    let archived = async { Ok::<_, PostgresError>(sample::<RecoveryPoint>(docker, id).await?.metrics().collect::<Vec<_>>()) };
                    let (activity, sizes, archived) = tokio::join!(
                        self.attempt(Source::Postgres, sample::<ServerSample>(docker, id)),
                        self.attempt(Source::PostgresSizes, sample::<DatabaseSizes>(docker, id)),
                        self.attempt(Source::PostgresArchive, archived),
                    );
                    vec![activity, sizes, archived]
                }
                Some(Engine::KeyValue(engine)) => {
                    let server = Container { docker, name: id, engine: *engine };
                    vec![self.attempt(Source::KeyValue, server.statistics()).await]
                }
                Some(Engine::ObjectStorage(_) | Engine::ReverseProxy) | None => {
                    let pools = self.within(Source::Pgbouncer, self.pools(docker, servers, component.as_ref())).await.transpose();
                    pools.map(|pools| (Source::Pgbouncer, pools.map(Sample::from))).into_iter().collect()
                }
            }
        };
        let (usage, served) = tokio::join!(docker.statistics(id, None, self.deadline()), Box::pin(serving));
        let online = matches!(engine, Some(Engine::Postgres(_))).then(|| match &usage.container {
            _ if served.iter().any(|(_, answer)| answer.is_ok()) => Some(true),
            _ if served.iter().any(|(_, answer)| answer.as_ref().is_err_and(is_refused)) => Some(false),
            Ok(state) if state.status != ContainerStateStatusEnum::RUNNING || state.health == Some(HealthStatusEnum::UNHEALTHY) => Some(false),
            Ok(state) => (state.health == Some(HealthStatusEnum::HEALTHY)).then_some(true),
            Err(_) => None,
        });
        let unread = failures([usage.container.as_ref().err(), usage.sample.as_ref().err()].into_iter().flatten());
        let used = Reading { failure: unread, ..subject.measured(Source::Container, usage) };
        chain!([used], online.flatten().map(|is_online| subject.online(is_online)), served.into_iter().map(|(source, answer)| subject.reading(source, answer))).collect()
    }

    async fn pools(&self, docker: &ProjectClient, servers: &Record, component: Option<&Component>) -> Result<Option<PoolerSample>, DeploymentError> {
        match component {
            Some(Component::Service { instance, role: ServiceRole::Pooler }) => {
                let target = ServiceTarget { docker, stored: servers.only(instance)? };
                Ok(OptionFuture::from(target.postgres()?.pooler().map(async |pooler| pooler.sample().await)).await.transpose()?)
            }
            Some(Component::Service { instance, role: ServiceRole::Router }) => {
                let routing = Routing::read(&self.machine, self.project, instance).await?;
                OptionFuture::from(routing.as_ref().map(|routing| routing.sample(docker))).await.transpose()
            }
            Some(Component::Service { role: ServiceRole::Server, .. } | Component::Process { .. } | Component::Container(_) | Component::Ingress | Component::Tunnel(_)) | None => Ok(None),
        }
    }
}

pub(super) fn system(engine: &Engine) -> Option<KeyValue> {
    let system = match engine {
        Engine::Postgres(_) => "postgresql".to_owned(),
        Engine::KeyValue(engine) => engine.to_string(),
        Engine::ObjectStorage(_) | Engine::ReverseProxy => return None,
    };
    Some(KeyValue::new(DB_SYSTEM_NAME, system))
}

fn is_refused(error: &DeploymentError) -> bool {
    const BAD_CONNECTION: u32 = 2;
    let DeploymentError::Postgres(PostgresError::Docker(failure)) = error else { return false };
    matches!(**failure, DockerError::Exited { source: CommandError { status: ExitStatus::Exited(BAD_CONNECTION), .. }, .. })
}
