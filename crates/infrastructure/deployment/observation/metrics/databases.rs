use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{DB_NAMESPACE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::ProjectClient;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::postgres::EngineRole;
use zirbana_postgres::connection::Connection;
use zirbana_postgres::statistics::{DatabaseSample, Sample};
use zirbana_reachability::paths::unbracketed;
use zirbana_telemetry::ServiceIdentity;

use super::containers::system;
use super::{Reading, Sampler, Source, Subject};
use crate::host::each;
use crate::operator::Context;
use crate::services::ServiceTarget;
use crate::services::postgres::queues::{messaging, session};
use crate::state::Snapshot;
use crate::state::logins::PasswordLogin;
use crate::state::record::Record;
use crate::state::work::continuity::Database;
use crate::state::work::servers::HostedServer;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Databases {
    pub(super) servers: Record,
    queues: BTreeSet<Database>,
    hosted: BTreeMap<Name, Result<Hosted, String>>,
}

impl Databases {
    pub(super) fn new(context: &Context<'_>, state: &Snapshot, on: Option<&Id<{ Kind::Machine }>>, ordered: impl IntoIterator<Item = Address>) -> Self {
        let (record, machine) = (&state.services, on.map(Id::name));
        let servers = record.servers_on(machine).filter(|server| server.instance.engine() == Some(ServiceEngine::Postgres));
        let servers = Record { instances: servers.map(|server| (server.name.clone().into(), server.administered())).collect() };
        let queues = messaging(record).filter(|database| state.writes_on(&database.instance, machine)).collect();

        let is_hosted = |address: &&Address| state.hosted_server(address).is_some();
        let runtimes = state.records.keys().filter(is_hosted).cloned().chain(ordered).collect::<BTreeSet<_>>();
        let assigned = runtimes.into_iter().filter_map(|address| {
            let recorded = state.hosted_server(&address);
            let assignee = recorded.map_or_else(|| context.environment.hosts().next().map(|machine| &machine.id), |database| database.collector(context.environment));
            let name = recorded.map(HostedServer::name).or_else(|| address.root().try_as_instance_ref())?.clone();
            (on.is_some() && assignee == on).then_some((name, address))
        });
        let hosted = assigned.map(|(name, address)| {
            let [readers, relays] = [EngineRole::Reader, EngineRole::Mover].map(|role| state.services.instances.get(&name).map_or_default(|instance| instance.engine_logins(role)));
            let server = match state.hosted_endpoint(&name).cloned() {
                _ if readers.is_empty() => Err(format!("no database readers of {address} are recorded")),
                None => Err(format!("no public endpoint of {address} is recorded. `apply` records it")),
                Some(endpoint) => Ok(Hosted { endpoint, readers, relays }),
            };
            (name, server)
        });
        Self { servers, queues, hosted: hosted.collect() }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Hosted {
    endpoint: DatabaseEndpoint,
    readers: BTreeMap<String, PasswordLogin>,
    relays: BTreeMap<String, PasswordLogin>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    pub(super) async fn queues(&self, docker: &ProjectClient, Databases { servers, queues, .. }: &Databases) -> Vec<Reading> {
        let sampling = each(queues, self.parallel, async |Database { instance, name }| {
            let subject = self.database(instance, name, None);
            let work = async {
                let target = ServiceTarget { docker, stored: servers.only(instance)? };
                session(&*target.postgres()?, name, async |connection, _| statistics(connection).await).await
            };
            self.read(&subject, Source::Queue, work).await
        });
        sampling.await
    }

    pub(super) async fn hosted(&self, Databases { hosted: servers, .. }: &Databases) -> Vec<Reading> {
        let unread = servers.iter().filter_map(|(instance, server)| {
            let identity = ServiceIdentity { name: Some(instance.to_string()), ..self.identity.clone() };
            Some(Subject::new(identity, []).failed(Source::HostedPostgres, DeploymentError::reported(FailureClass::Unavailable, server.as_ref().err()?.as_str())))
        });
        let reached = servers.iter().filter_map(|(instance, server)| Some((instance, server.as_ref().ok()?)));
        let (databases, queues) = tokio::join!(
            each(reached.clone().flat_map(|(instance, hosted)| hosted.readers.iter().map(move |login| (instance, hosted, login))), self.parallel, async |login| {
                self.hosted_database(login, Source::HostedPostgres, async |connection| Ok(DatabaseSample::observe(connection).await?.metrics())).await
            }),
            each(reached.flat_map(|(instance, hosted)| hosted.relays.iter().map(move |login| (instance, hosted, login))), self.parallel, async |login| {
                self.hosted_database(login, Source::Queue, async |connection| Ok(statistics(connection).await?)).await
            }),
        );
        chain!(unread, databases.into_iter().flatten(), queues.into_iter().flatten()).collect()
    }

    async fn hosted_database(
        &self,
        (instance, Hosted { endpoint: DatabaseEndpoint { host, port, tls, .. }, .. }, (object, PasswordLogin { user, password })): (&Name, &Hosted, (&String, &PasswordLogin)),
        source: Source,
        observe: impl AsyncFn(&mut PgConnection) -> Result<Vec<Metric>, DeploymentError>,
    ) -> Vec<Reading> {
        let subject = self.database(instance, object, Some(unbracketed(host)));
        let forwarding = async {
            let remote = Some(&self.machine).filter(|machine| !machine.is_local());
            OptionFuture::from(remote.map(|machine| machine.forward((unbracketed(host), port.get())))).await.transpose()
        };
        let tunnel = match self.within(source, forwarding).await {
            Ok(tunnel) => tunnel,
            Err(error) => return vec![subject.failed(source, error)],
        };
        let login = Connection { host, address: tunnel.as_ref().map(|forward| forward.address), port: *port, tls, user, password, database: object, .. };
        let session = async { Ok::<_, DeploymentError>(login.with_session(async |connection| Ok(observe(connection).await)).await) };
        let (online, measured) = match self.within(source, session).await {
            Ok(Ok(measured)) => (Some(true), measured),
            Ok(Err(unreached)) => (Some(false), Err(unreached.into())),
            Err(elapsed) => (None, Err(elapsed)),
        };
        let online = online.filter(|_| source == Source::HostedPostgres);
        chain!(online.map(|is_online| subject.online(is_online)), [subject.reading(source, measured)]).collect()
    }

    fn database(&self, instance: &Name, name: &str, server: Option<String>) -> Subject {
        let identity = ServiceIdentity { name: Some(instance.to_string()), instance: Some(name.to_owned()), ..self.identity.clone() };
        Subject::new(identity, chain!(system(ServiceEngine::Postgres), [KeyValue::new(DB_NAMESPACE, name.to_owned())], server.map(|address| KeyValue::new(SERVER_ADDRESS, address))))
    }
}

async fn statistics(connection: &mut PgConnection) -> Result<Vec<Metric>, JobsError> { Ok(Schema::default().statistics(connection).await?.metrics()) }
