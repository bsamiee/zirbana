use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{DB_NAMESPACE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use url::Host;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::ProjectClient;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::unbracketed;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::connection::{Connection, Tls};
use zirbana_postgres::statistics::{DatabaseSample, Sample};
use zirbana_telemetry::ServiceIdentity;

use super::containers::system;
use super::{Reading, Sampler, Source, Subject};
use crate::host::each;
use crate::operator::Operator;
use crate::services::ServiceTarget;
use crate::services::postgres::queues::{exchange::messaging, session};
use crate::state::Snapshot;
use crate::state::record::{Credentials, Engine, Instance, Location, Login, Member, MemberRecord, Record};
use crate::state::work::continuity::Database;
use crate::state::work::servers::{HostedServer, PublicEndpoint};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Hosted {
    host: Host<String>,
    port: NonZero<u16>,
    tls: Tls,
    pub(super) readers: Vec<Login>,
    pub(super) relays: Vec<Login>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(super) fn local(state: &Snapshot, machine: Option<&Name>) -> (Record, BTreeSet<Database>) {
    let record = &state.services;
    let servers = record.instances.keys().filter_map(|name| record.member(name, machine).ok()).filter(|server| matches!(server.instance.engine(), Some(Engine::Postgres(_))));
    let is_written_here = |database: &Database| record.member(&database.instance, machine).is_ok() && state.writer(&database.instance).is_ok_and(|writer| writer.machine.map(Id::name) == machine);
    let queues = messaging(record).filter(is_written_here).collect();
    (Record { instances: servers.map(|server| (server.name.clone().into(), administered(server))).collect() }, queues)
}

pub(super) fn administered(server: MemberRecord<'_>) -> Instance {
    let instance = server.instance;
    let password = instance.secrets.get_key_value(&Generated::Password).map(|(secret, password)| (*secret, password.clone()));
    let credentials = Credentials { administrator: instance.credentials.administrator.clone(), ..Credentials::default() };
    let members = BTreeMap::from([(Location::from(server.machine), Member { ports: server.member.ports.clone(), ..Member::default() })]);
    Instance { secrets: password.into_iter().collect(), credentials, ownership: instance.ownership.clone(), members, ..Instance::default() }
}

pub(super) fn logins(instance: &Instance, role: EngineRole) -> Vec<Login> {
    let databases = instance.shares.keys().map(|name| (name, engine_role(name, role))).filter(|(_, principal)| instance.shares.contains_key(principal));
    let logins = databases.filter_map(|(name, principal)| {
        let (user, password) = instance.login(&principal)?;
        let object = instance.credentials.logins.get(&principal).map_or(name, |login| &login.object);
        Some(Login { user: user.to_owned(), object: object.clone(), password: password.clone() })
    });
    logins.collect()
}

impl Operator<'_> {
    pub(super) fn hosted_servers(&self, state: &Snapshot, collector: &Id<{ Kind::Machine }>, declared: impl IntoIterator<Item = Address>) -> BTreeMap<Name, Result<Hosted, String>> {
        let is_hosted = |address: &&Address| state.hosted_server(address).is_some();
        let runtimes = state.records.keys().filter(is_hosted).cloned().chain(declared).collect::<BTreeSet<_>>();
        let assigned = runtimes.into_iter().filter_map(|address| {
            let recorded = state.hosted_server(&address);
            let assignee = recorded.map_or_else(|| self.environment.hosts().next().map(|machine| &machine.id), |database| database.collector(self.environment));
            let name = recorded.map(HostedServer::name).or_else(|| address.root().try_as_instance_ref())?.clone();
            (assignee == Some(collector)).then_some((name, address))
        });
        let located = assigned.map(|(name, address)| {
            let [readers, relays] = [EngineRole::Reader, EngineRole::Mover].map(|role| state.services.instances.get(&name).map_or_default(|instance| logins(instance, role)));
            let endpoint = state.outputs::<HostedServer>(&address).and_then(|serving| serving.details.endpoint.clone());
            let server = match endpoint {
                _ if readers.is_empty() => Err(format!("no database readers of {address} are recorded")),
                None => Err(format!("no public endpoint of {address} is recorded. `apply` records it")),
                Some(PublicEndpoint { host, port, tls }) => Ok(Hosted { host, port, tls, readers, relays }),
            };
            (name, server)
        });
        located.collect()
    }
}

// --- [SAMPLES]

impl Sampler<'_> {
    fn database(&self, instance: &Name, name: &str, server: Option<String>) -> Subject {
        let identity = ServiceIdentity { name: Some(instance.to_string()), instance: Some(name.to_owned()), ..self.identity.clone() };
        Subject::new(identity, chain!(system(&Engine::Postgres(None)), [KeyValue::new(DB_NAMESPACE, name.to_owned())], server.map(|address| KeyValue::new(SERVER_ADDRESS, address))))
    }

    pub(super) async fn queues(&self, docker: &ProjectClient, servers: &Record, queues: &BTreeSet<Database>) -> Vec<Reading> {
        let sampling = each(queues, self.parallel, async |Database { instance, name }| {
            let subject = self.database(instance, name, None);
            let work = async {
                let target = ServiceTarget { docker, stored: servers.only(instance)? };
                session(&*target.postgres()?, name, statistics).await
            };
            subject.reading(Source::Queue, self.within(Source::Queue, work).await)
        });
        sampling.await
    }

    pub(super) async fn hosted(&self, servers: &BTreeMap<Name, Result<Hosted, String>>) -> Vec<Reading> {
        let unread = servers.iter().filter_map(|(instance, server)| {
            let identity = ServiceIdentity { name: Some(instance.to_string()), ..self.identity.clone() };
            Some(Subject::new(identity, []).failed(Source::HostedPostgres, DeploymentError::reported(FailureClass::Unavailable, server.as_ref().err()?)))
        });
        let logins = |of: fn(&Hosted) -> &[Login]| {
            let reached = servers.iter().filter_map(|(instance, server)| Some((instance, server.as_ref().ok()?)));
            reached.flat_map(move |(instance, hosted)| of(hosted).iter().map(move |login| (instance, hosted, login)))
        };
        let (databases, queues) = tokio::join!(
            each(logins(|hosted| &hosted.readers), self.parallel, async |login| {
                self.hosted_database(login, Source::HostedPostgres, async |connection| Ok(DatabaseSample::observe(connection).await?.metrics().collect())).await
            }),
            each(logins(|hosted| &hosted.relays), self.parallel, async |login| self.hosted_database(login, Source::Queue, async |connection| Ok(statistics(connection).await?)).await),
        );
        chain!(unread, databases.into_iter().flatten(), queues.into_iter().flatten()).collect()
    }

    async fn hosted_database(
        &self,
        (instance, Hosted { host, port, tls, .. }, Login { user, object, password }): (&Name, &Hosted, &Login),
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
        let login = Connection { host, address: tunnel.as_ref().map(|forward| forward.address), port: *port, tls, user, password, database: object };
        let session = async { Ok::<_, DeploymentError>(login.with_session(async |connection| Ok(observe(connection).await)).await) };
        let (online, measured) = match self.within(source, session).await {
            Ok(Ok(measured)) => (Some(true), measured),
            Ok(Err(unreached)) => (Some(false), Err(unreached.into())),
            Err(elapsed) => (None, Err(elapsed)),
        };
        let online = online.filter(|_| source == Source::HostedPostgres);
        chain!(online.map(|is_online| subject.online(is_online)), [subject.reading(source, measured)]).collect()
    }
}

async fn statistics(connection: &mut PgConnection) -> Result<Vec<Metric>, JobsError> { Ok(Schema::default().statistics(connection).await?.metrics().collect()) }
