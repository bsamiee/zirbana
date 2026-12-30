use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{DB_NAMESPACE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use url::Host;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Docker;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::unbracketed;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::connection::{Connection, Tls};
use zirbana_postgres::statistics::{DatabaseSample, Sample};
use zirbana_ssh::Endpoint;
use zirbana_telemetry::ServiceIdentity;

use super::{Reading, Sampler, Sources, Subject};
use crate::observation::monitoring;
use crate::plan::inventory::each;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sampled {
    Database,
    Queues,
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

pub(super) fn hosted(environment: &Environment, state: &Snapshot, collector: &Id<{ Kind::Machine }>, declared: impl IntoIterator<Item = Address>) -> BTreeMap<Name, Result<Hosted, String>> {
    let is_hosted = |address: &&Address| state.hosted_server(address).is_some();
    let runtimes = state.records.keys().filter(is_hosted).cloned().chain(declared).collect::<BTreeSet<_>>();
    let assigned = runtimes.into_iter().filter_map(|address| {
        let recorded = state.hosted_server(&address);
        let assignee = recorded.map_or_else(|| monitoring::machines(environment).next(), |database| database.collector(environment));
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

// --- [SAMPLES]

impl Sampler<'_> {
    fn database(&self, instance: &Name, name: &str, server: Option<String>) -> Subject {
        let identity = ServiceIdentity { name: Some(instance.to_string()), instance: Some(name.to_owned()), ..self.identity.clone() };
        Subject::new(identity, chain!([KeyValue::new(DB_NAMESPACE, name.to_owned())], server.map(|address| KeyValue::new(SERVER_ADDRESS, address))))
    }

    pub(super) async fn queues(&self, docker: &Docker, Sources { servers, queues, .. }: &Sources) -> Vec<Reading> {
        let schema = Schema::default();
        let sampling = each(queues, self.sampling.parallel, async |Database { instance, name }| {
            let work = async {
                let target = ServiceTarget { docker, project: self.project, stored: servers.only(instance)?, bound: self.sampling.parallel };
                session(&*target.postgres()?, name, None, async |connection| schema.statistics(connection).await).await
            };
            let sampled = self.sampling.within("sample queues", work).await;
            self.database(instance, name, None).reading("queue", sampled.map(|statistics| statistics.metrics().collect::<Vec<_>>()))
        });
        sampling.await
    }

    pub(super) async fn hosted(&self, servers: &BTreeMap<Name, Result<Hosted, String>>) -> Vec<Reading> {
        let databases = servers.iter().flat_map(|(instance, server)| match server {
            Ok(hosted) => {
                let readers = hosted.readers.iter().map(|reader| (Sampled::Database, reader));
                readers.chain(hosted.relays.iter().map(|relay| (Sampled::Queues, relay))).map(|login| (instance, Ok((hosted, login)))).collect()
            }
            Err(reason) => vec![(instance, Err(reason))],
        });
        let sampled = each(databases, self.sampling.parallel, async |(instance, server)| match server {
            Ok((hosted, login)) => self.hosted_database(instance, hosted, login).await,
            Err(reason) => {
                let identity = ServiceIdentity { name: Some(instance.to_string()), ..self.identity.clone() };
                vec![Subject::new(identity, []).failed("hosted-postgres", DeploymentError::reported(FailureClass::Unavailable, reason))]
            }
        });
        sampled.await.into_iter().flatten().collect()
    }

    async fn hosted_database(&self, instance: &Name, Hosted { host, port, tls, .. }: &Hosted, (sampled, Login { user, object, password }): (Sampled, &Login)) -> Vec<Reading> {
        let subject = self.database(instance, object, Some(unbracketed(host)));
        let source = match sampled {
            Sampled::Database => "hosted-postgres",
            Sampled::Queues => "queue",
        };
        let forwarding = async {
            let Some(connection) = self.machine.client() else { return Ok(None) };
            connection.forward_local(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Endpoint::Tcp { host: unbracketed(host).into(), port: port.get() }).await.map(Some)
        };
        let tunnel = match self.sampling.within("reach hosted PostgreSQL through SSH", forwarding).await {
            Ok(tunnel) => tunnel,
            Err(error) => return vec![subject.failed(source, error)],
        };
        let observe = async |connection: &mut PgConnection| {
            Ok::<_, DeploymentError>(match sampled {
                Sampled::Database => DatabaseSample::observe(connection).await?.metrics().collect::<Vec<_>>(),
                Sampled::Queues => Schema::default().statistics(connection).await?.metrics().collect(),
            })
        };
        let login = Connection { host, address: tunnel.as_ref().map(|forward| *forward.address()), port: *port, tls, user, password, database: object };
        let session = async { Ok::<_, DeploymentError>(login.with_session(async |connection| Ok(observe(connection).await)).await) };
        let (online, measured) = match self.sampling.within("sample hosted PostgreSQL", session).await {
            Ok(Ok(measured)) => (Some(true), measured),
            Ok(Err(unreached)) => (Some(false), Err(unreached.into())),
            Err(elapsed) => (None, Err(elapsed)),
        };
        let closed = OptionFuture::from(tunnel.map(|forward| self.sampling.within("close the PostgreSQL tunnel", forward.close()))).await;
        let measured = DeploymentError::cleaned(measured, closed.unwrap_or(Ok(())));
        let online = online.filter(|_| sampled == Sampled::Database);
        chain!(online.map(|is_online| subject.online(is_online)), [subject.reading(source, measured)]).collect()
    }
}
