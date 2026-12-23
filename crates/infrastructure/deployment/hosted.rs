use core::net::IpAddr;
use core::num::NonZero;
use core::task::Poll;
use std::collections::BTreeMap;

use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgSslMode;
use tokio::time::{Instant, timeout_at};
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana_accounts::Progress;
use zirbana_compute::Lookup;
use zirbana_managed_databases::offers::Offer;
use zirbana_managed_databases::servers::digitalocean::{PoolSpec, Servers};
use zirbana_managed_databases::servers::{Endpoint, Engine, Server, ServerProvider, ServerSpec};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::postgres::{EngineRole, IDLE_IN_TRANSACTION, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::{DatabaseSpec, Endpoints};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget, Revision};

use crate::accounts::Accounts;
use crate::provisioning::{Allocation, Provisioning, Steps, allocation, intent, origin, refused, requested, submission};
use crate::record::{CredentialKind, Deployed, InstanceRecord, draw_credentials};
use crate::services::postgres::{self, DatabaseRequest};
use crate::services::raised;
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct Configuration {
    resource: String,
    pub provider: Postgres,
    major: NonZero<u16>,
}

impl Configuration {
    fn settings<'input>(&'input self, version: &'input str) -> ServerSpec<'input> {
        ServerSpec { name: &self.resource, engine: Engine::Postgres, version: Some(version), size: &self.provider.size, nodes: NonZero::<u32>::MIN, network: None, storage_bytes: None }
    }

    fn client(&self, accounts: &Accounts) -> Result<Servers, DeploymentError> { Ok(accounts.database_servers(&self.resource, &self.provider)?) }
}

struct Cluster<'cluster> {
    name: &'cluster Name,
    configuration: &'cluster Configuration,
    servers: &'cluster Servers,
}

impl Cluster<'_> {
    async fn change(&self, run: &mut Provisioning<'_, '_>, id: &OperationId) -> Result<Option<Server>, DeploymentError> {
        let version = self.configuration.major.to_string();
        let spec = self.configuration.settings(&version);
        let owner = origin(run.state(), &id.target).map(|(_, operation)| operation.request());
        let steps = Steps::of(
            async |lookup| match lookup {
                Some(Lookup::Id(cluster)) => match owner {
                    Some(owner) => Ok(self.servers.read_owned(cluster, owner).await?),
                    None => Ok(self.servers.read(cluster).await?),
                },
                Some(Lookup::Owner(request)) => Ok(self.servers.find(&spec, request).await?),
                None => Ok(None),
            },
            |found, _| found.is_some_and(|server| server.ready && spec.matches_capacity(server) && spec.matches_engine(server)),
            async |found, request| match (id.action, found, owner) {
                (OperationAction::Create, None, _) => Ok(submission(self.servers.create(&spec, request).await?.id, None)),
                (OperationAction::Resize, Some(server), Some(owner)) => {
                    self.servers.update(&server.id, &spec, owner).await?;
                    Ok(submission(server.id.clone(), None))
                }
                _ => Err(refused(&id.target, "has no matching database for this operation")),
            },
            async |_| Ok(Progress::Finished),
        );
        match run.converge(id, Steps { intent: serde_json::to_value(self.configuration)?, ..steps }).await? {
            Poll::Ready(server) => Ok(server),
            Poll::Pending => Ok(None),
        }
    }

    async fn acquire(&self, run: &mut Provisioning<'_, '_>) -> Result<(Server, Uuid), DeploymentError> {
        let target = OperationTarget::ManagedDatabase(self.name.clone());
        let original = origin(run.state(), &target).filter(|(_, entry)| entry.outcome().is_some());
        let action = match original {
            None => OperationAction::Create,
            Some(_) => {
                let held = allocation(run.state(), &target)?.ok_or_else(|| refused(&target, "has no recorded database allocation"))?;
                let server = read(self.servers, &held, &target).await?.ok_or_else(|| refused(&target, "has no matching database cluster"))?;
                let version = self.configuration.major.to_string();
                let spec = self.configuration.settings(&version);
                spec.matches_engine(&server).ok_or_else(|| refused(&target, "has a different name, engine or major from its recorded configuration"))?;
                if server.ready && spec.matches_capacity(&server) && run.state().journal().unsettled_for(&target, OperationAction::Resize).is_none() {
                    return Ok((server, held.owner));
                }
                OperationAction::Resize
            }
        };
        let id = run.operation(&target, action);
        let server = self.change(run, &id).await?.ok_or_else(|| refused(&target, "has not finished provisioning"))?;
        let (_, entry) = origin(run.state(), &target).ok_or_else(|| refused(&target, "has no recorded creation request"))?;
        Ok((server, entry.request()))
    }

    async fn share(
        &self,
        instance: &Instance<InstancePlacement>,
        cluster: &str,
        attempt: Uuid,
        claim: &mut Claim<'_, Deployed>,
        bound: NonZero<usize>,
    ) -> Result<(Host<String>, NonZero<u16>, BTreeMap<String, BTreeMap<String, NamedPool>>), DeploymentError> {
        let (name, servers) = (self.name, self.servers);
        let access = servers.connection(cluster, attempt, false).await?;
        let (host, port) = endpoint(name, &access.endpoint)?;
        let logins = instance.shares.iter().flat_map(|share| [share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)]).collect::<Vec<_>>();
        if !logins.is_empty() {
            claim
                .update(|state| {
                    let record = core::mem::take(&mut state.contents.record);
                    state.contents.record = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        let Some(record) = claim.state().contents.record.instances.get(name) else { return Ok((host, port, BTreeMap::new())) };
        let requests = instance
            .shares
            .iter()
            .filter_map(|share| match &share.kind {
                ShareKind::Database { extensions, settings, limits, .. } => Some(DatabaseRequest::new((&share.owner, &share.native_name), (extensions, settings), *limits, share.replicas)),
                _ => None,
            })
            .update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned()))
            .collect::<Vec<_>>();
        let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
        let recorded = postgres::recorded_roles(&requests, record);
        let spec = zirbana_postgres::ServerSpec { databases: &databases, logins: &[], recorded: &recorded, .. };
        let endpoints = Endpoints {
            host: &access.endpoint.host,
            server: port,
            ssl_mode: PgSslMode::Require,
            administrator: &access.user,
            superuser: false,
            password: &access.password,
            database: access.database.as_deref().ok_or_else(|| refuse(name, "the provider supplied no maintenance database"))?,
            ..
        };
        let server = postgres::server(endpoints, bound);
        let observed = server.observe(&spec, &postgres::passwords(record)).await.map_err(raised)?;
        let planned = spec.plan(&observed, bound).map_err(|refusals| postgres::refused(&refusals, name, &requests))?;
        let applied = server.apply(&planned.changes, &|role| record.share_secret(role, Generated::Password)).await;
        NEVec::try_from_vec(postgres::failures(applied).collect()).map_or(Ok(()), |failures: NEVec<DriverError>| Err(DeploymentError::Driver(failures)))?;
        for database in recorded.keys().filter(|database| !databases.iter().any(|kept| kept.name == *database)) {
            servers.remove_pool(cluster, attempt, database, database).await?;
        }
        let sizes = spec.pooled_connections(&observed, bound);
        let stored = InstanceRecord { name, instance: record };
        let pools = futures::stream::iter(&databases).then(async |&DatabaseSpec { name: database, .. }| {
            let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| refuse(name, "invalid pool size"))?;
            let pool = servers.apply_pool(cluster, attempt, &PoolSpec { database, user: database, size, private: false }).await?;
            let (pool_host, pool_port) = endpoint(name, &pool.endpoint)?;
            Endpoints { host: &pool.endpoint.host, server: pool_port, ..endpoints }.verify_login(database, stored.credential(database, Generated::Password)?, &pool.database).await?;
            Ok::<_, DeploymentError>((database.to_owned(), BTreeMap::from([(database.to_owned(), NamedPool { host: pool_host, port: pool_port, database: pool.database })])))
        });
        Ok((host, port, pools.try_collect().await?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<String> {
    match &instance.placed.hosting {
        Hosting::Machine { .. } => None,
        Hosting::Provider(HostedService::DigitaloceanPostgres(_)) if instance.placed.r#move.is_some() =>
            Some(format!("{} needs a supported data transfer before changing its PostgreSQL placement", instance.name())),
        Hosting::Provider(HostedService::DigitaloceanPostgres(_)) => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if structure.is_none() && queues.is_empty() && streams.is_empty() => None,
            _ => Some(format!("{} cannot apply the schema, queues or streams declared for {} on managed PostgreSQL", instance.name(), share.owner)),
        }),
        Hosting::Provider(offering) => Some(format!("{} requires hosted provisioning for {offering}", instance.name())),
    }
}

pub(crate) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    instances: &[Instance<InstancePlacement>],
    accounts: &Accounts,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(BTreeMap<Name, HostedEndpoint>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let mut endpoints = BTreeMap::new();
    let mut failures = Vec::new();
    for (instance, offering) in instances.iter().filter_map(|instance| match &instance.placed.hosting {
        Hosting::Provider(offering) => Some((instance, offering)),
        Hosting::Machine { .. } => None,
    }) {
        let name = instance.name();
        let apply = async {
            unsupported(instance).map_or(Ok(()), |reason| Err(refuse(name, reason)))?;
            let HostedService::DigitaloceanPostgres(provider) = offering else { return Err(refuse(name, format!("{offering} has no hosted provisioning"))) };
            (instance.shares.is_empty() || !claim.state().contents.volumes.contains_key(name)).ok_or_else(|| refuse(name, "the existing database volume needs a data transfer"))?;
            let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{}/{name}", environment.id.name()).as_bytes())[..12]));
            let major = instance.placed.major.ok_or_else(|| refuse(name, "no supported PostgreSQL major was resolved"))?;
            let configuration = Configuration { resource, provider: provider.clone(), major };
            let servers = configuration.client(accounts)?;
            let managed = Cluster { name, configuration: &configuration, servers: &servers };
            let (cluster, attempt) = managed.acquire(&mut Provisioning { claim, revision, deadline: Some(deadline) }).await?;
            let (host, port, pools) = managed.share(instance, &cluster.id, attempt, claim, bound).await?;
            Ok::<_, DeploymentError>(HostedEndpoint { host, port, pool: Some(PostgresPool::Named(pools)), reader: None, region: Some(cluster.region), tls: Tls::Require })
        };
        match timeout_at(deadline, apply).await.unwrap_or_else(|_| Err(refuse(name, "the hosted database did not converge before the deadline"))) {
            Ok(endpoint) => drop(endpoints.insert(name.clone(), endpoint)),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok((endpoints, failures))
}

pub(crate) fn select_version<Machine>(instance: &mut Instance<InstancePlacement<Machine>>, offers: &BTreeMap<Name, Offer>, state: &Snapshot<Deployed>) -> Result<(), DeploymentError> {
    let Hosting::Provider(HostedService::DigitaloceanPostgres(provider)) = &instance.placed.hosting else { return Ok(()) };
    let name = instance.name();
    let target = OperationTarget::ManagedDatabase(name.clone());
    let prior = configuration(state, &target)?;
    if let Some(prior) = &prior {
        if prior.provider.region != provider.region || prior.provider.credential != provider.credential {
            return Err(refuse(name, "moving a managed database requires a data transfer"));
        }
        if instance.placed.major.is_some_and(|major| major != prior.major) {
            return Err(refuse(name, "changing a managed PostgreSQL major requires an upgrade"));
        }
    }
    let major = instance.placed.major.or_else(|| prior.map(|spec| spec.major)).or_else(|| offers.get(name)?.latest_major());
    instance.placed.major = Some(major.ok_or_else(|| refuse(name, "the provider listed no available PostgreSQL major"))?);
    Ok(())
}

pub(crate) async fn repair(accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::ManagedDatabase(name) = &id.target else { return Ok(false) };
    let Some(configuration) = intent::<Configuration>(claim.state(), id)? else { return Ok(false) };
    let servers = configuration.client(accounts)?;
    let cluster = Cluster { name, configuration: &configuration, servers: &servers };
    let mut run = Provisioning { claim, revision: id.revision, deadline: None };
    Ok(cluster.change(&mut run, id).await?.is_some())
}

pub(crate) fn configuration(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Configuration>, DeploymentError> {
    origin(state, target).map(|(_, entry)| requested(entry)).transpose().map(Option::flatten)
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Server>, DeploymentError> {
    let Some(configuration) = configuration(state, target)? else { return Ok(None) };
    let held = allocation(state, target)?.ok_or_else(|| refused(target, "has no recorded database allocation"))?;
    let servers = configuration.client(accounts)?;
    read(&servers, &held, target).await
}

async fn read(servers: &Servers, held: &Allocation, target: &OperationTarget) -> Result<Option<Server>, DeploymentError> {
    let Lookup::Id(id) = held.lookup() else { return Err(refused(target, "has no recorded cluster ID")) };
    let found = servers.read_owned(id, held.owner).await?;
    held.check(target, found.as_ref())?;
    Ok(found)
}

pub(crate) async fn remove(accounts: &Accounts, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<OperationId, DeploymentError> {
    let configuration = configuration(run.state(), target)?.ok_or_else(|| refused(target, "has no recorded database request"))?;
    let servers = configuration.client(accounts)?;
    let held = allocation(run.state(), target)?.ok_or_else(|| refused(target, "has no recorded database allocation"))?;
    let steps = Steps::of(
        async |_| read(&servers, &held, target).await,
        |found, _| found.is_none(),
        async |live, _| {
            let server = live.ok_or_else(|| refused(target, "has no database to remove"))?;
            servers.delete(&server.id, held.owner).await?;
            Ok(submission(server.id.clone(), None))
        },
        async |_| Ok(Progress::Finished),
    );
    run.retire(target, steps).await
}

fn endpoint(name: &Name, Endpoint { host, port, .. }: &Endpoint) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refuse(name, "the database service provided no TCP port"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(address)) => Host::Ipv4(address),
        Ok(IpAddr::V6(address)) => Host::Ipv6(address),
        Err(_) => Host::parse(host).map_err(|source| refuse(name, source.to_string()))?,
    };
    Ok((host, port))
}

fn refuse(name: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.into() } }
