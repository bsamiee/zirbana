use std::collections::BTreeSet;

use bollard::models::{ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, HealthStatusEnum};
use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, DB_SYSTEM_NAME};
use zirbana_docker::{DockerError, Label, ProjectClient, containers::names};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::sample;
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::replication::RecoveryPoint;
use zirbana_postgres::statistics::{DatabaseSizes, ServerSample};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::Instrument;
use zirbana_terminal::process::{CommandError, ExitStatus};
use zirbana_valkey::container::Container;

use super::{Reading, Sampler, Source, Subject, failures};
use crate::DeploymentError;
use crate::host::each;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled, service_engine};
use crate::observation::{container_name, workload};
use crate::state::record::Record;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subject {
    pub(super) fn online(&self, is_online: bool) -> Reading { self.measured(Source::PostgresState, self.metrics([Instrument::Gauge.integer("postgres.up", "1", u64::from(is_online))])) }
}

impl Sampler<'_> {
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
            Some(self.server(workload(&self.identity, Some(&component), Some(&name), None), None, Some(ServiceEngine::Postgres)).online(false))
        });
        let sampled = each(&listed, self.parallel, async |container| self.container(docker, container).await).await;
        chain!([listing], absent, sampled.into_iter().flatten()).collect()
    }

    async fn container(&self, docker: &ProjectClient, container: &ContainerSummary) -> Vec<Reading> {
        let (id, labels) = (container.id.as_deref().unwrap_or_default(), container.labels.as_ref());
        let (component, engine) = (Component::read(labels), service_engine(labels));
        let name = container_name(component.as_ref(), labelled(labels, Label::Name), names(container).next());
        let identity = workload(&self.identity, component.as_ref(), name, labelled(labels, WorkloadLabel::Release));
        let subject = self.server(identity, Some(id), engine);
        let serving = async {
            match engine {
                _ if container.state != Some(ContainerSummaryStateEnum::RUNNING) => Vec::new(),
                Some(ServiceEngine::Postgres) => {
                    let activity = self.read(&subject, Source::Postgres, sample::<ServerSample>(docker, id));
                    let sizes = self.read(&subject, Source::PostgresSizes, async { Ok::<_, PostgresError>(sample::<DatabaseSizes>(docker, id).await?.metrics()) });
                    let archived = self.read(&subject, Source::PostgresArchive, async { Ok::<_, PostgresError>(sample::<RecoveryPoint>(docker, id).await?.metrics()) });
                    Vec::from(<[_; 3]>::from(tokio::join!(activity, sizes, archived)))
                }
                Some(ServiceEngine::KeyValue(engine)) => {
                    let server = Container { docker, name: id, engine };
                    vec![self.read(&subject, Source::KeyValue, server.statistics()).await]
                }
                Some(ServiceEngine::ObjectStorage(_) | ServiceEngine::Traefik | ServiceEngine::Zitadel) | None => {
                    let pools = self.within(Source::Pgbouncer, pools(docker, component.as_ref())).await.transpose();
                    pools.map(|pools| subject.reading(Source::Pgbouncer, pools)).into_iter().collect()
                }
            }
        };
        let (usage, served) = tokio::join!(docker.statistics(id, None, self.deadline()), Box::pin(serving));
        let online = (engine == Some(ServiceEngine::Postgres)).then(|| match &usage.container.0 {
            _ if served.iter().any(|reading| reading.failure.is_none()) => Some(true),
            _ if served.iter().filter_map(|reading| reading.failure.as_ref()).any(is_refused) => Some(false),
            Ok(state) if state.status != ContainerStateStatusEnum::RUNNING || state.health == Some(HealthStatusEnum::UNHEALTHY) => Some(false),
            Ok(state) => (state.health == Some(HealthStatusEnum::HEALTHY)).then_some(true),
            Err(_) => None,
        });
        let unread = failures([usage.container.failure(), usage.sample.failure()].into_iter().flatten());
        let used = Reading { failure: unread, ..subject.measured(Source::Container, usage) };
        chain!([used], online.flatten().map(|is_online| subject.online(is_online)), served).collect()
    }

    fn server(&self, identity: ServiceIdentity, id: Option<&str>, engine: Option<ServiceEngine>) -> Subject {
        let container = id.map(|id| KeyValue::new(CONTAINER_ID, id.to_owned()));
        Subject::new(identity, chain!(container, [KeyValue::new("zirbana.project", self.project.to_string())], engine.and_then(system)))
    }
}

pub(super) fn system(engine: ServiceEngine) -> Option<KeyValue> {
    let system = match engine {
        ServiceEngine::Postgres => "postgresql".to_owned(),
        ServiceEngine::KeyValue(engine) => engine.to_string(),
        ServiceEngine::ObjectStorage(_) | ServiceEngine::Traefik | ServiceEngine::Zitadel => return None,
    };
    Some(KeyValue::new(DB_SYSTEM_NAME, system))
}

async fn pools(docker: &ProjectClient, component: Option<&Component>) -> Result<Option<PoolerSample>, PostgresError> {
    let Some(Component::Service { instance, role: ServiceRole::Pooler }) = component else { return Ok(None) };
    let container = zirbana_postgres::docker::Container { docker, name: instance.as_ref(), .. };
    let sampling = container.console().await?.map(async |(port, password)| container.pooler(port, &password).sample().await);
    OptionFuture::from(sampling).await.transpose()
}

fn is_refused(error: &DeploymentError) -> bool {
    const BAD_CONNECTION: u32 = 2;
    let Some(PostgresError::Docker(failure)) = error.only() else { return false };
    matches!(**failure, DockerError::Exited { source: CommandError { status: ExitStatus::Exited(BAD_CONNECTION), .. }, .. })
}
