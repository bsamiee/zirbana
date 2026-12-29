use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::chain;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{DB_NAMESPACE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::Docker;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_machine::Machine;
use zirbana_managed_databases::servers::Route;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{DatabaseEndpoint, unbracketed};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::connection::{Connection, Tls};
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_postgres::statistics::{DatabaseSample, Sample};
use zirbana_ssh::forwarding::Target;
use zirbana_telemetry::ServiceIdentity;

use super::{Reading, Sampler, Sampling, Sources, Subject};
use crate::DeploymentError;
use crate::continuity::Database;
use crate::observation::monitoring;
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::services::ServiceTarget;
use crate::services::hosted::{Opened, configuration, endpoint, tls};
use crate::services::postgres::queues::{relays, session};
use crate::state::Snapshot;
use crate::state::record::{Credentials, Instance, Login, Record};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Hosted {
    host: Host<String>,
    port: NonZero<u16>,
    tls: Tls,
    pub(super) readers: Vec<Login>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(super) fn local(record: &Record, selected: impl Fn(&Name) -> bool) -> (Record, BTreeSet<Database>) {
    let is_postgres = |instance: &Instance| {
        instance.postgres.is_some() || instance.ports.contains_key(&POOLER_PORT) || instance.ownership.as_ref().is_some_and(|ownership| ownership.engine == ServiceEngine::Postgres)
    };
    let servers = record.instances.iter().filter(|(name, instance)| selected(name) && is_postgres(instance));
    let queues = relays::historical(servers.clone().map(|(name, _)| name), record).map(|(stored, name)| Database { instance: stored.name.clone(), name }).collect();
    (Record { instances: servers.map(|(name, instance)| (name.clone(), administered(instance))).collect() }, queues)
}

pub(super) fn administered(instance: &Instance) -> Instance {
    let password = instance.secrets.get_key_value(&Generated::Password).map(|(secret, password)| (*secret, password.clone()));
    let credentials = Credentials { administrator: instance.credentials.administrator.clone(), ..Credentials::default() };
    Instance { secrets: password.into_iter().collect(), ports: instance.ports.clone(), credentials, system_identifier: instance.system_identifier, ..Instance::default() }
}

pub(super) fn readers(instance: &Instance) -> Vec<Login> {
    let databases = instance.shares.keys().map(|name| (name, engine_role(name, EngineRole::Reader))).filter(|(_, reader)| instance.shares.contains_key(reader));
    let logins = databases.filter_map(|(name, reader)| {
        let (user, password) = instance.login(&reader)?;
        let object = instance.credentials.logins.get(&reader).map_or(name, |login| &login.object);
        Some(Login { user: user.to_owned(), object: object.clone(), password: password.clone() })
    });
    logins.collect()
}

impl Sampling {
    pub(super) async fn locate(
        &self,
        operator: &Operator<'_>,
        state: &Snapshot,
        serving: &BTreeMap<&Name, &DatabaseEndpoint>,
        collector: &Id<{ Kind::Machine }>,
        declared: impl IntoIterator<Item = Address>,
    ) -> BTreeMap<Name, Result<Hosted, String>> {
        let Some(environment) = operator.environment else { return BTreeMap::new() };
        let is_hosted = |address: &&Address| matches!(address.segments(), [Segment::Instance(_), Segment::Runtime]) && !matches!(configuration(state, address), Ok(None));
        let runtimes = state.records.keys().filter(is_hosted).cloned().chain(declared).collect::<BTreeSet<_>>();
        let assigned = runtimes.into_iter().filter_map(|address| {
            let unrecorded = || DeploymentError::Reported(format!("{address} has no recorded database server"));
            let recorded = configuration(state, &address).and_then(|recorded| recorded.ok_or_else(unrecorded));
            let assignee = recorded.as_ref().map_or_else(|_| monitoring::machines(environment).next(), |database| database.collector(environment));
            let name = match &recorded {
                Ok(database) => database.name().clone(),
                Err(_) => address.root().try_as_instance_ref()?.clone(),
            };
            (assignee == Some(collector)).then(|| (name, address, recorded.map(drop)))
        });
        let located = each(assigned, self.parallel, async |(name, address, recorded)| {
            let locating = async {
                recorded?;
                let readers = state.services.instances.get(&name).map_or_default(readers);
                (!readers.is_empty()).ok_or_else(|| DeploymentError::Reported(format!("no database readers of {address} are recorded")))?;
                match serving.get(&name) {
                    Some(DatabaseEndpoint { host, port, tls, .. }) => Ok::<_, DeploymentError>(Hosted { host: host.clone(), port: *port, tls: tls.clone(), readers }),
                    None => {
                        let opened = Opened::of(operator.supplier_accounts().await?, state, &address, state.held(&address)?).await?;
                        let opened = opened.ok_or_else(|| DeploymentError::Reported(format!("{address} has no recorded database server")))?;
                        let access = opened.account.connection(&opened.server, Route::Public, None).await?;
                        let (host, port) = endpoint(&address, &access.endpoint)?;
                        Ok(Hosted { host, port, tls: tls(access.trust), readers })
                    }
                }
            };
            let server = self.within("locate the hosted PostgreSQL server", locating).await;
            (name, server.map_err(|error| Report::new(error).to_string()))
        });
        located.await.into_iter().collect()
    }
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
                let target = ServiceTarget { docker, project: self.project, stored: servers.stored(instance)?, bound: self.sampling.parallel };
                session(&target.postgres()?, name, None, async |connection| schema.statistics(connection).await).await
            };
            let sampled = self.sampling.within("sample queues", work).await;
            self.database(instance, name, None).reading("queue", sampled.map(|statistics| statistics.metrics().collect::<Vec<_>>()))
        });
        sampling.await
    }

    pub(super) async fn hosted(&self, servers: &BTreeMap<Name, Result<Hosted, String>>) -> Vec<Reading> {
        let databases = servers.iter().flat_map(|(instance, server)| match server {
            Ok(hosted) => hosted.readers.iter().map(|reader| (instance, Ok((hosted, reader)))).collect(),
            Err(reason) => vec![(instance, Err(reason))],
        });
        let sampled = each(databases, self.sampling.parallel, async |(instance, server)| match server {
            Ok((hosted, reader)) => self.hosted_database(instance, hosted, reader).await,
            Err(reason) => {
                let identity = ServiceIdentity { name: Some(instance.to_string()), ..self.identity.clone() };
                vec![Subject::new(identity, []).failed("hosted-postgres", DeploymentError::Reported(reason.clone()))]
            }
        });
        sampled.await.into_iter().flatten().collect()
    }

    async fn hosted_database(&self, instance: &Name, Hosted { host, port, tls, .. }: &Hosted, Login { user, object, password }: &Login) -> Vec<Reading> {
        let subject = self.database(instance, object, Some(unbracketed(host)));
        let forwarding = async {
            let Machine::Ssh(connection) = &self.machine else { return Ok(None) };
            connection.forward_local(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Target::Tcp { host: unbracketed(host).into(), port: port.get() }).await.map(Some)
        };
        let tunnel = match self.sampling.within("reach hosted PostgreSQL through SSH", forwarding).await {
            Ok(tunnel) => tunnel,
            Err(error) => return vec![subject.failed("hosted-postgres", error)],
        };
        let reader = Connection { host, address: tunnel.as_ref().map(|forward| *forward.address()), port: *port, tls, user, password, database: object };
        let session = async { Ok::<_, DeploymentError>(reader.with_session(async |connection| Ok(DatabaseSample::observe(connection).await)).await) };
        let (online, sampled) = match self.sampling.within("sample hosted PostgreSQL", session).await {
            Ok(Ok(sampled)) => (Some(true), sampled.map_err(DeploymentError::from)),
            Ok(Err(unreached)) => (Some(false), Err(unreached.into())),
            Err(elapsed) => (None, Err(elapsed)),
        };
        let closed = OptionFuture::from(tunnel.map(|forward| self.sampling.within("close the PostgreSQL tunnel", forward.close()))).await;
        let measured = DeploymentError::cleaned(sampled, closed.unwrap_or(Ok(()))).map(|sample| sample.metrics().collect::<Vec<_>>());
        chain!(online.map(|is_online| subject.online(is_online)), [subject.reading("hosted-postgres", measured)]).collect()
    }
}
