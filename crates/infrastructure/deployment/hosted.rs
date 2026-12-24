use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
use core::task::Poll;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use futures::TryStreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgSslMode;
use url::Host;
use uuid::Uuid;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana::reference::Address;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Lookup, Observation, Recorded, Scope, Supplier};
use zirbana_managed_databases::offers::Offer;
use zirbana_managed_databases::pools::{self, Pool};
use zirbana_managed_databases::servers::{self, Access, Capacity, Endpoint, Engine, Server};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::installation::IDLE_IN_TRANSACTION;
use zirbana_postgres::{DatabaseSpec, Endpoints};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::journal::{OperationAction, OperationId, OperationTarget};
use crate::provisioning::{Allocation, Provisioning, Steps, allocation, dispatched, intent, origin, refused, requested};
use crate::record::{CredentialKind, InstanceRecord, draw_credentials};
use crate::services::postgres::{self, DatabaseRequest};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    resource: String,
    account: String,
    pub provider: Postgres,
    major: NonZero<u16>,
}

impl Configuration {
    fn capacity(&self) -> Capacity { Capacity { size: self.provider.size.clone(), nodes: NonZero::<u32>::MIN, storage_bytes: None } }

    fn runs(&self, server: &Observation<Server>) -> bool { server.observed.runs(Engine::Postgres, Some(&self.major.to_string())) }

    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.holds(&self.capacity())) }

    async fn account(&self, accounts: &Accounts) -> Result<Team, DeploymentError> {
        let team = accounts.database_account(&self.resource, &self.provider)?;
        (team.account().await?.as_ref() == Some(&self.account))
            .then_some(team)
            .ok_or_else(|| DeploymentError::Destination { name: self.resource.clone(), reason: format!("the current account differs from the recorded team {}", self.account) })
    }

    async fn read(&self, servers: &dyn Supplier<Server>, target: &OperationTarget, lookup: Lookup<'_>, owner: Uuid) -> Result<Option<Observation<Server>>, DeploymentError> {
        let found = servers.read(lookup).await?;
        let is_held = found.as_ref().is_none_or(|server| servers.owns(server, Some(owner)) && self.runs(server));
        is_held.then_some(found).ok_or_else(|| refused(target, "differs from its recorded owner or engine version"))
    }

    async fn recorded(&self, servers: &dyn Supplier<Server>, target: &OperationTarget, held: &Allocation) -> Result<Option<Observation<Server>>, DeploymentError> {
        let found = self.read(servers, target, held.lookup(), held.owner).await?;
        held.check(target, found.as_ref())?;
        Ok(found)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    intent: Request,
    action: OperationAction,
    attempt: Option<Attempt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    configuration: Configuration,
    owner: Option<Uuid>,
    observed: Option<Observation<Server>>,
}

impl Request {
    fn matches(&self, other: &Self) -> bool { self.configuration == other.configuration && self.owner == other.owner && self.observes(other.observed.as_ref()) }

    fn observes(&self, current: Option<&Observation<Server>>) -> bool {
        match (self.observed.as_ref(), current) {
            (Some(expected), Some(live)) => is_unchanged(expected, live),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    sequence: NonZero<usize>,
    request: Uuid,
    action: OperationAction,
    intent: Request,
    dispatched: bool,
    pending: bool,
}

impl core::fmt::Display for Change {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Configuration { account, provider, major, .. } = &self.intent.configuration;
        write!(out, "{} PostgreSQL {major} in {} on team {account}", self.action, provider.region)?;
        if let Some(server) = &self.intent.observed {
            write!(out, " from {} ({})", server.observed.capacity.as_ref().map_or("unknown size", |held| &held.size), server.identity.id)?;
        }
        write!(out, " to {}", provider.size)
    }
}

impl Change {
    pub(crate) const fn configuration(&self) -> &Configuration { &self.intent.configuration }

    pub(crate) const fn is_order(&self) -> bool { !matches!(self.action, OperationAction::Retain) }

    pub(crate) async fn observe(
        backend: &Name,
        environment: &Name,
        instance: &Instance<InstancePlacement>,
        provider: &Postgres,
        accounts: &Accounts,
        state: &Snapshot,
    ) -> Result<Self, DeploymentError> {
        let name = instance.name();
        let target = OperationTarget::ManagedDatabase(name.clone());
        let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{environment}/{name}").as_bytes())[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse(name, "no supported PostgreSQL major was resolved"))?;
        let team = accounts.database_account(&resource, provider)?;
        let servers: &dyn Supplier<Server> = &team;
        let account = team.account().await?.ok_or_else(|| refuse(name, "no team ID was returned for the managed database account"))?;
        if configuration(state, &target)?.is_some_and(|prior| prior.account != account) {
            return Err(refuse(name, "changing the managed database account requires a data transfer"));
        }
        let configuration = Configuration { resource, account, provider: provider.clone(), major };
        let recorded = state
            .journal()
            .current(&target)
            .map(|(id, entry)| {
                matches!(id.action, OperationAction::Create | OperationAction::Resize).ok_or_else(|| refused(&target, "has a conflicting operation"))?;
                let request = requested::<Request>(entry)?.ok_or_else(|| refused(&target, "has no recorded database request"))?;
                Ok::<_, DeploymentError>(Attempt {
                    sequence: entry.sequence(),
                    request: entry.request(),
                    action: id.action,
                    intent: request,
                    dispatched: dispatched(entry)?,
                    pending: entry.outcome().is_none(),
                })
            })
            .transpose()?;
        let pending = recorded.as_ref().filter(|attempt| attempt.pending);
        if pending.is_some_and(|attempt| attempt.intent.configuration != configuration) {
            return Err(refused(&target, "has a pending operation with different settings"));
        }
        let held = allocation(state, &target)?;
        let owner = held.as_ref().map(|held| held.owner);
        let observed = match &held {
            Some(held) => configuration.recorded(servers, &target, held).await?,
            None => {
                if servers.discover().try_any(|server| ready(server.name.as_ref() == Some(&configuration.resource))).await? {
                    return Err(refused(&target, "already exists without a recorded owner"));
                }
                None
            }
        };
        if pending.is_some_and(|attempt| !attempt.dispatched && !attempt.intent.observes(observed.as_ref())) {
            return Err(refused(&target, "changed before dispatching its recorded operation"));
        }
        let action = match (pending, &observed, owner) {
            (Some(attempt), _, _) => attempt.action,
            (None, None, None) => OperationAction::Create,
            (None, None, Some(_)) => return Err(refused(&target, "has no matching database cluster")),
            (None, Some(server), _) if !server.ready => return Err(refused(&target, "is not ready for a change")),
            (None, Some(server), _) if configuration.is_sized(server) => OperationAction::Retain,
            (None, Some(_), _) => OperationAction::Resize,
        };
        let change = Self { intent: Request { configuration, owner, observed }, action, attempt: recorded };
        change.require_offer(instance)?;
        Ok(change)
    }

    fn require_offer(&self, instance: &Instance<InstancePlacement>) -> Result<(), DeploymentError> {
        if self.action != OperationAction::Create || self.attempt.as_ref().is_some_and(|attempt| attempt.pending && attempt.dispatched) {
            return Ok(());
        }
        let requested = instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { extensions, .. } => extensions.first().map(|extension| (&share.owner, extension)),
            _ => None,
        });
        match requested {
            Some((owner, extension)) => Err(refuse(
                instance.name(),
                format!(
                    "the DigitalOcean offer does not establish whether PostgreSQL {} supplies `{extension}` for {owner}. Use a server with a known extension catalog before ordering",
                    self.intent.configuration.major,
                ),
            )),
            None => Ok(()),
        }
    }

    pub(crate) fn accepts(&self, current: &Self, resuming: bool) -> bool {
        if self.action == current.action && self.attempt == current.attempt && self.intent.matches(&current.intent) {
            return true;
        }
        if !resuming || self.intent.configuration != current.intent.configuration {
            return false;
        }
        let Some(attempt) = &current.attempt else { return false };
        let follows = self.attempt.as_ref().is_none_or(|previous| attempt.sequence > previous.sequence) && attempt.intent.matches(&self.intent);
        let continued = self.attempt.as_ref().is_some_and(|previous| previous.pending && attempt.request == previous.request && attempt.intent == previous.intent);
        if attempt.action != self.action || !(follows || continued) || !attempt.pending && current.action != OperationAction::Retain {
            return false;
        }
        let owner = self.intent.owner.unwrap_or(attempt.request);
        if current.intent.owner != Some(owner) {
            return false;
        }
        let desired = &self.intent.configuration;
        let waiting_or_ready = |server: &Observation<Server>| desired.runs(server) && (!server.ready || desired.is_sized(server));
        match (&self.intent.observed, &current.intent.observed) {
            (None, None) => self.action == OperationAction::Create && current.action == OperationAction::Create,
            (None, Some(server)) => self.action == OperationAction::Create && attempt.dispatched && waiting_or_ready(server),
            (Some(prior), Some(server)) => is_unchanged(prior, server) || attempt.dispatched && prior.identity == server.identity && waiting_or_ready(server),
            _ => false,
        }
    }

    pub(crate) fn requires_revision(&self, applied: OperationAction) -> bool {
        self.action == applied && matches!(applied, OperationAction::Create | OperationAction::Resize) && self.attempt.as_ref().is_none_or(|attempt| !attempt.pending)
    }
}

struct Cluster<'cluster> {
    name: &'cluster Name,
    configuration: &'cluster Configuration,
    team: &'cluster Team,
}

impl Cluster<'_> {
    async fn change(&self, run: &Provisioning<'_>, id: &OperationId, plan: &Request) -> Result<Option<Observation<Server>>, DeploymentError> {
        let (configuration, servers) = (self.configuration, self.team as &dyn Supplier<Server>);
        let (version, capacity) = (configuration.major.to_string(), configuration.capacity());
        if id.action == OperationAction::Resize && allocation(&run.state(), &id.target)?.is_none_or(|held| Some(held.owner) != plan.owner) {
            return Err(refused(&id.target, "changed owner before dispatching the resize"));
        }
        let settings = serde_json::to_value(plan)?;
        let request = run.prepare(id, settings.clone()).await?;
        let owner = plan.owner.unwrap_or(request);
        let steps = Steps::of(
            async |lookup| match lookup {
                Some(Lookup::Id(cluster)) => configuration.read(servers, &id.target, Lookup::Id(cluster), owner).await,
                Some(Lookup::Owner(_)) => configuration.read(servers, &id.target, Lookup::Owner(owner), owner).await,
                None => Ok(None),
            },
            |found: Option<&Observation<Server>>, _| found.is_some_and(|server| server.ready && configuration.is_sized(server)),
            async |found: Option<&Observation<Server>>, token| match (id.action, found) {
                (OperationAction::Create, None) => {
                    let sources = BTreeSet::new();
                    let wanted = servers::Request {
                        name: &configuration.resource,
                        engine: Engine::Postgres,
                        version: Some(&version),
                        capacity: &capacity,
                        network: None,
                        sources: &sources,
                        administrator: None,
                        restore: None,
                    };
                    Ok(servers.create(wanted, token).await?)
                }
                (OperationAction::Resize, Some(server)) => {
                    let held = Recorded { identity: server.identity.clone(), owner: Some(owner) };
                    Ok(servers.change(&held, &servers::Change::Resize(&capacity), token).await?)
                }
                _ => Err(refused(&id.target, "has no matching database for this operation")),
            },
            async |operation| servers.status(operation).await,
        );
        let precondition = |found: Option<&Observation<Server>>| {
            (plan.observes(found) && found.is_none_or(|server| server.ready)).ok_or_else(|| refused(&id.target, "changed identity, version or capacity before dispatch"))
        };
        match run.converge_checked(id, Steps { intent: settings, ..steps }, Some(precondition)).await? {
            Poll::Ready(server) => Ok(server),
            Poll::Pending => Ok(None),
        }
    }

    async fn acquire(&self, run: &Provisioning<'_>, change: &Change) -> Result<(Observation<Server>, Uuid), DeploymentError> {
        let target = OperationTarget::ManagedDatabase(self.name.clone());
        if change.action == OperationAction::Retain {
            let held = allocation(&run.state(), &target)?.ok_or_else(|| refused(&target, "has no recorded database allocation"))?;
            let live = self.configuration.recorded(self.team, &target, &held).await?;
            let server = live
                .filter(|server| change.intent.observes(Some(server)) && Some(held.owner) == change.intent.owner)
                .ok_or_else(|| refused(&target, "changed owner, identity or capacity before applying"))?;
            return Ok((server, held.owner));
        }
        let id = run.operation(&target, change.action);
        let plan = intent::<Request>(&run.state(), &id)?.unwrap_or_else(|| change.intent.clone());
        (plan.configuration == change.intent.configuration).ok_or_else(|| refused(&target, "has an operation with different settings"))?;
        let server = self.change(run, &id, &plan).await?.ok_or_else(|| refused(&target, "has not finished provisioning"))?;
        let state = run.state();
        let (_, entry) = origin(&state, &target).ok_or_else(|| refused(&target, "has no recorded creation request"))?;
        Ok((server, entry.request()))
    }

    async fn share(
        &self,
        instance: &Instance<InstancePlacement>,
        cluster: &Observation<Server>,
        attempt: Uuid,
        claim: &Claim,
        bound: NonZero<usize>,
    ) -> Result<(HostedEndpoint, BTreeMap<Address, DeploymentError>), DeploymentError> {
        let (name, pools) = (self.name, self.team as &dyn Supplier<Pool>);
        let access = self.team.connection(cluster, false).await?;
        let administrator = access.login.as_ref().ok_or_else(|| refuse(name, "the provider supplied no administrator"))?;
        let (host, port) = endpoint(name, &access.endpoint)?;
        let logins = instance.shares.iter().flat_map(|share| [share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)]).collect::<Vec<_>>();
        claim
            .update(|state| {
                let record = core::mem::take(&mut state.contents.record);
                state.contents.record = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
                Ok::<_, DeploymentError>(())
            })
            .await?;
        let state = claim.state();
        let Some(record) = state.contents.record.instances.get(name) else { return Err(PlanError::unrecorded(name).into()) };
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
            authority: access.authority.as_deref(),
            administrator: &administrator.user,
            superuser: false,
            password: &administrator.password,
            database: access.database.as_deref().ok_or_else(|| refuse(name, "the provider supplied no maintenance database"))?,
            ..
        };
        let server = postgres::server(endpoints, bound);
        let (observed, unread) = server.observe(&spec, &postgres::passwords(record)).await?;
        let (planned, refused) = server.plan(&spec, &observed, unread).await;
        let failed = refused.into_iter().map(|(database, failure)| (postgres::refused(failure, name, postgres::owner(&requests, &database)), database)).map(|(failure, database)| (database, failure));
        let failed = Mutex::new(failed.collect::<BTreeMap<_, _>>());
        let fail =
            |database: &str, result: Result<(), DeploymentError>| drop(result.err().and_then(|failure| failed.lock().unwrap_or_else(PoisonError::into_inner).insert(database.to_owned(), failure)));
        let left = server.apply(&planned, &BTreeSet::new(), &|role| record.share_secret(role, Generated::Password), async |_, _| Ok(()), async |database: &str, result| fail(database, result)).await;
        DeploymentError::all(left)?;
        let held = pools.discover().try_filter(|pool| ready(pool.observed.server == cluster.identity.id)).try_collect::<Vec<_>>().await?;
        let owner = |database: &str| Uuid::new_v5(&attempt, database.as_bytes());
        let kept = |database: &str| {
            let owner = owner(database);
            let pool = held.iter().find(|pool| pool.is_owned_by(owner));
            pool.map(|pool| (pool, Recorded { identity: pool.identity.clone(), owner: Some(owner) }))
        };
        let sizes = spec.pooled_connections(&observed, bound);
        let stored = InstanceRecord { name, instance: record };
        let mut named = BTreeMap::new();
        for &DatabaseSpec { name: database, .. } in &databases {
            if failed.lock().unwrap_or_else(PoisonError::into_inner).contains_key(database) {
                continue;
            }
            let pooled = async {
                let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| refuse(name, "invalid pool size"))?;
                let changed = match kept(database) {
                    Some((_, pool)) => pools.change(&pool, &size, attempt).await,
                    None => pools.create(pools::Request { server: cluster, database, user: database, size }, owner(database)).await,
                }?;
                let pool = OptionFuture::from(changed.id.as_deref().map(|id| pools.read(Lookup::Id(id)))).await.transpose()?.flatten();
                let pool = pool.ok_or_else(|| refuse(name, "the provider holds no such pool"))?;
                let public = pool.observed.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| refuse(name, "the pool has no public endpoint"))?;
                let (pool_host, pool_port) = endpoint(name, public)?;
                Endpoints { host: &public.host, server: pool_port, ..endpoints }.verify_login(database, stored.credential(database, Generated::Password)?, &pool.observed.connection_name).await?;
                Ok::<_, DeploymentError>(NamedPool { host: pool_host, port: pool_port, database: pool.observed.connection_name })
            };
            match pooled.await {
                Ok(pool) => drop(named.insert(database.to_owned(), BTreeMap::from([(database.to_owned(), pool)]))),
                Err(error) => fail(database, Err(error)),
            }
        }
        let failed = failed
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|(database, failure)| (postgres::owner(&requests, &database).cloned().unwrap_or_else(|| instance.address()), failure));
        let endpoint = HostedEndpoint { host, port, pool: Some(PostgresPool::Named(named)), reader: None, region: cluster.location.region.clone(), tls: Tls::Require };
        Ok((endpoint, failed.collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.placed.hosting {
        Hosting::Machine { .. } => None,
        Hosting::Provider(HostedService::DigitaloceanPostgres(_)) => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if structure.is_none() && queues.is_empty() && streams.is_empty() => None,
            _ => refused(format!("cannot apply the schema, queues or streams declared for {} on managed PostgreSQL", share.owner)),
        }),
        Hosting::Provider(offering) => refused(format!("requires hosted provisioning for {offering}")),
    }
}

pub(crate) async fn converge(
    change: &Change,
    instance: &Instance<InstancePlacement>,
    accounts: &Accounts,
    run: &Provisioning<'_>,
    bound: NonZero<usize>,
) -> Result<(HostedEndpoint, BTreeMap<Address, DeploymentError>), DeploymentError> {
    let name = instance.name();
    unsupported(instance).map_or(Ok(()), |refused| Err(refuse(name, refused.reason)))?;
    change.require_offer(instance)?;
    let configuration = &change.intent.configuration;
    let team = configuration.account(accounts).await?;
    let managed = Cluster { name, configuration, team: &team };
    let (cluster, attempt) = managed.acquire(run, change).await?;
    managed.share(instance, &cluster, attempt, run.claim, bound).await
}

pub(crate) fn unclaimed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> BTreeSet<String> {
    let recorded = state.contents.record.instances.get(instance.name()).map_or_default(|record| postgres::recorded_roles(&[], record));
    recorded.into_keys().filter(|database| !instance.shares.iter().any(|share| share.native_name == *database)).collect()
}

pub(crate) async fn release_pools(change: &Change, name: &Name, unclaimed: &BTreeSet<String>, accounts: &Accounts, state: &Snapshot) -> Result<(), DeploymentError> {
    let target = OperationTarget::ManagedDatabase(name.clone());
    let held = allocation(state, &target)?.ok_or_else(|| refused(&target, "has no recorded database allocation"))?;
    let team = change.intent.configuration.account(accounts).await?;
    let pools: &dyn Supplier<Pool> = &team;
    let server = held.identity.as_ref().map(|identity| identity.id.as_str());
    for pool in pools.discover().try_filter(|pool| ready(Some(pool.observed.server.as_str()) == server)).try_collect::<Vec<_>>().await? {
        let owner = unclaimed.iter().map(|database| Uuid::new_v5(&held.owner, database.as_bytes())).find(|owner| pool.is_owned_by(*owner));
        if owner.is_some() {
            pools.remove(&Recorded { identity: pool.identity.clone(), owner }, held.owner).await?;
        }
    }
    Ok(())
}

pub(crate) fn select_version<Machine>(instance: &mut Instance<InstancePlacement<Machine>>, offers: &BTreeMap<Name, Offer>, state: &Snapshot) -> Result<(), DeploymentError> {
    let name = instance.name();
    let target = OperationTarget::ManagedDatabase(name.clone());
    let prior = configuration(state, &target)?;
    let Hosting::Provider(HostedService::DigitaloceanPostgres(provider)) = &instance.placed.hosting else {
        return prior.is_none().ok_or_else(|| refuse(name, "moving the managed database to a machine requires a data transfer"));
    };
    if let Some(machine) = state.contents.volumes.get(name) {
        return Err(refuse(name, format!("the retained volume on {machine} requires a data transfer before switching to managed hosting")));
    }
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

pub(crate) async fn repair(accounts: &Accounts, claim: &Claim, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::ManagedDatabase(name) = &id.target else { return Ok(false) };
    let Some(plan) = intent::<Request>(&claim.state(), id)? else { return Ok(false) };
    let team = plan.configuration.account(accounts).await?;
    let cluster = Cluster { name, configuration: &plan.configuration, team: &team };
    let run = Provisioning::observing(claim, id.revision);
    Ok(cluster.change(&run, id, &plan).await?.is_some())
}

pub(crate) fn configuration(state: &Snapshot, target: &OperationTarget) -> Result<Option<Configuration>, DeploymentError> {
    origin(state, target).map(|(_, entry)| requested::<Request>(entry)).transpose().map(|request| request.flatten().map(|request| request.configuration))
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot, target: &OperationTarget) -> Result<Option<Observation<Server>>, DeploymentError> {
    let Some(configuration) = configuration(state, target)? else { return Ok(None) };
    let held = allocation(state, target)?.ok_or_else(|| refused(target, "has no recorded database allocation"))?;
    configuration.recorded(&configuration.account(accounts).await?, target, &held).await
}

pub(crate) async fn remove(accounts: &Accounts, target: &OperationTarget, run: &Provisioning<'_>) -> Result<OperationId, DeploymentError> {
    let configuration = configuration(&run.state(), target)?.ok_or_else(|| refused(target, "has no recorded database request"))?;
    let held = allocation(&run.state(), target)?.ok_or_else(|| refused(target, "has no recorded database allocation"))?;
    let team = configuration.account(accounts).await?;
    let servers: &dyn Supplier<Server> = &team;
    let steps = Steps::of(
        async |_| configuration.recorded(servers, target, &held).await,
        |found: Option<&Observation<Server>>, _| found.is_none(),
        async |live: Option<&Observation<Server>>, request| {
            let server = live.ok_or_else(|| refused(target, "has no database to remove"))?;
            Ok(servers.remove(&Recorded { identity: server.identity.clone(), owner: Some(held.owner) }, request).await?)
        },
        async |operation| servers.status(operation).await,
    );
    run.retire(target, steps).await
}

fn is_unchanged(expected: &Observation<Server>, current: &Observation<Server>) -> bool {
    let line = expected.observed.version.as_deref().and_then(|version| version.split('.').next());
    expected.identity == current.identity
        && expected.name == current.name
        && expected.location.region == current.location.region
        && expected.ready == current.ready
        && expected.observed.capacity == current.observed.capacity
        && current.observed.runs(expected.observed.engine, line)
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
