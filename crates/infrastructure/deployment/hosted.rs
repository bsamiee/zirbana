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
use serde_json::Value;
use sqlx::postgres::PgSslMode;
use tokio::time::{Instant, timeout_at};
use url::Host;
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana_accounts::{Lookup, Observation, Progress, Submission};
use zirbana_managed_databases::offers::Offer;
use zirbana_managed_databases::servers::digitalocean::{PoolSpec, Servers, matches_resize_source};
use zirbana_managed_databases::servers::{Endpoint, Engine, Server, ServerSpec};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::postgres::{EngineRole, IDLE_IN_TRANSACTION, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::{DatabaseSpec, Endpoints};
use zirbana_provisioning::change::Key;
use zirbana_provisioning::claim::{Shared, request, requests};
use zirbana_provisioning::journal::{Intent, Provisioning};
use zirbana_provisioning::reconciler::{Attempt, Dispatch, History, Receipt, Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget, Revision};

use crate::accounts::Accounts;
use crate::errors::refused;
use crate::record::{CredentialKind, Deployed, InstanceRecord, draw_credentials, history, identified, origin, provisioning};
use crate::services::postgres::{self, DatabaseRequest};
use crate::services::raised;
use crate::{DeploymentError, DriverError};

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
    fn settings<'input>(&'input self, version: &'input str) -> ServerSpec<'input> {
        ServerSpec { name: &self.resource, engine: Engine::Postgres, version: Some(version), size: &self.provider.size, nodes: NonZero::<u32>::MIN, network: None, storage_bytes: None }
    }

    async fn client(&self, accounts: &Accounts) -> Result<Servers, DeploymentError> {
        let servers = accounts.database_servers(&self.resource, &self.provider)?;
        (servers.client.account().await?.team() == Some(&self.account))
            .then_some(servers)
            .ok_or_else(|| DeploymentError::Destination { name: self.resource.clone(), reason: format!("the current account differs from the recorded team {}", self.account) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    intent: Request,
    action: OperationAction,
    attempt: Option<Ordered>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    configuration: Configuration,
    owner: Option<Uuid>,
    observed: Option<Server>,
}

impl Request {
    fn matches(&self, other: &Self) -> bool { self.configuration == other.configuration && self.owner == other.owner && self.observes(other.observed.as_ref()) }

    fn observes(&self, current: Option<&Server>) -> bool {
        match (self.observed.as_ref(), current) {
            (Some(expected), Some(live)) => matches_resize_source(expected, live),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ordered {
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
            write!(out, " from {} ({})", server.size.as_deref().unwrap_or("unknown size"), server.id)?;
        }
        write!(out, " to {}", provider.size)
    }
}

impl Change {
    pub(crate) const fn configuration(&self) -> &Configuration { &self.intent.configuration }

    pub(crate) async fn observe(
        backend: &Name,
        environment: &Name,
        instance: &Instance<InstancePlacement>,
        provider: &Postgres,
        accounts: &Accounts,
        state: &Snapshot<Deployed>,
    ) -> Result<Self, DeploymentError> {
        let name = instance.name();
        let target = OperationTarget::ManagedDatabase(name.clone());
        let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{environment}/{name}").as_bytes())[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse(name, "no supported PostgreSQL major was resolved"))?;
        let servers = accounts.database_servers(&resource, provider)?;
        let team = servers.client.account().await?;
        let account = team.team().ok_or_else(|| refuse(name, "no team ID was returned for the managed database account"))?.to_owned();
        if configuration(state, &target)?.is_some_and(|prior| prior.account != account) {
            return Err(refuse(name, "changing the managed database account requires a data transfer"));
        }
        let configuration = Configuration { resource, account, provider: provider.clone(), major };
        let version = major.to_string();
        let spec = configuration.settings(&version);
        let recorded = state
            .journal()
            .current(&target)
            .map(|(id, entry)| {
                matches!(id.action, OperationAction::Create | OperationAction::Resize).ok_or_else(|| refused(&target, "has a conflicting operation"))?;
                let held = request(id, entry)?;
                let dispatched = Receipt::of(&held)?.is_some_and(|receipt| receipt.dispatch != Dispatch::Prepared);
                Ok::<_, DeploymentError>(Ordered {
                    sequence: entry.sequence(),
                    request: entry.request(),
                    action: id.action,
                    intent: serde_path_to_error::deserialize(held.intent.inputs)?,
                    dispatched,
                    pending: entry.outcome().is_none(),
                })
            })
            .transpose()?;
        let pending = recorded.as_ref().filter(|attempt| attempt.pending);
        if pending.is_some_and(|attempt| attempt.intent.configuration != configuration) {
            return Err(refused(&target, "has a pending operation with different settings"));
        }
        let held = history(state, &target)?;
        let owner = held.origin().map(|origin| origin.request);
        let observed = match owner {
            Some(_) => read(&servers, &held, &target, &spec).await?.map(|found| found.observed),
            None => {
                if servers.find(&spec, None).await?.is_some() {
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
            (None, Some(server), _) if spec.matches_capacity(server) => OperationAction::Retain,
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
        let version = self.intent.configuration.major.to_string();
        let desired = self.intent.configuration.settings(&version);
        let waiting_or_ready = |server: &Server| desired.matches_engine(server) && (!server.ready || desired.matches_capacity(server));
        match (&self.intent.observed, &current.intent.observed) {
            (None, None) => self.action == OperationAction::Create && current.action == OperationAction::Create,
            (None, Some(server)) => self.action == OperationAction::Create && attempt.dispatched && waiting_or_ready(server),
            (Some(prior), Some(server)) => matches_resize_source(prior, server) || attempt.dispatched && prior.id == server.id && prior.immutable_id == server.immutable_id && waiting_or_ready(server),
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
    servers: &'cluster Servers,
}

impl Cluster<'_> {
    async fn change(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, (target, action): (&OperationTarget, OperationAction), plan: &Request) -> Result<Option<Server>, DeploymentError> {
        let version = self.configuration.major.to_string();
        let spec = self.configuration.settings(&version);
        if action == OperationAction::Resize && plan.owner.is_none_or(|owner| origin(&run.journal.state(), target).is_none_or(|(_, held)| held.request() != owner)) {
            return Err(refused(target, "changed owner before dispatching the resize"));
        }
        let key = Key { address: target.clone(), action: action.into() };
        let intent = Intent::from(serde_json::to_value(plan)?);
        let owner = plan.owner.unwrap_or(run.intend::<_, DeploymentError>(&key, intent.clone()).await?);
        let cluster = Reconciler::new(
            if action == OperationAction::Create { Repetition::Owner } else { Repetition::Never },
            async |lookup| {
                let found = match lookup {
                    Some(Lookup::Id(cluster)) => self.servers.read_owned(cluster, owner, &spec).await?,
                    Some(Lookup::Owner(_)) => self.servers.find(&spec, Some(owner)).await?,
                    None => None,
                };
                Ok(found.map(observed))
            },
            |found, _| found.is_some_and(|server| server.ready && spec.matches_capacity(&server.observed) && spec.matches_engine(&server.observed)),
            async |found, Attempt { request, .. }| {
                let live = found.map(|found| &found.observed);
                let unchanged = plan.observes(live) && live.is_none_or(|server| server.ready && spec.matches_engine(server));
                unchanged.ok_or_else(|| refused(target, "changed identity, version or capacity before dispatch"))?;
                match (action, live) {
                    (OperationAction::Create, None) => Ok(Submission::new(self.servers.create(&spec, request).await?.id, None)),
                    (OperationAction::Resize, Some(server)) => {
                        self.servers.update(server, &spec, owner).await?;
                        Ok(Submission::new(server.id.clone(), None))
                    }
                    _ => Err(refused(target, "has no matching database for this operation")),
                }
            },
            async |_| Ok(Progress::Finished),
        );
        match cluster.converge(run, key, intent).await?.1 {
            Poll::Ready(server) => Ok(server.map(|server| server.observed)),
            Poll::Pending => Ok(None),
        }
    }

    async fn acquire(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, change: &Change) -> Result<(Server, Uuid), DeploymentError> {
        let target = OperationTarget::ManagedDatabase(self.name.clone());
        if change.action == OperationAction::Retain {
            let held = history(&run.journal.state(), &target)?;
            let owner = held.origin().ok_or_else(|| refused(&target, "has no recorded database allocation"))?.request;
            let version = self.configuration.major.to_string();
            let spec = self.configuration.settings(&version);
            let live = read(self.servers, &held, &target, &spec).await?.map(|found| found.observed);
            let server = live
                .filter(|server| change.intent.observes(Some(server)) && Some(owner) == change.intent.owner)
                .ok_or_else(|| refused(&target, "changed owner, identity or capacity before applying"))?;
            return Ok((server, owner));
        }
        let open = requests(&run.journal.state(), &target)?.into_iter().find(|request| request.outcome.is_none() && request.action == change.action.into());
        let plan = open.map_or_else(|| Ok(change.intent.clone()), |open| serde_path_to_error::deserialize(open.intent.inputs))?;
        (plan.configuration == change.intent.configuration).ok_or_else(|| refused(&target, "has an operation with different settings"))?;
        let server = self.change(run, (&target, change.action), &plan).await?.ok_or_else(|| refused(&target, "has not finished provisioning"))?;
        let state = run.journal.state();
        let (_, entry) = origin(&state, &target).ok_or_else(|| refused(&target, "has no recorded creation request"))?;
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
    changes: &BTreeMap<Name, Change>,
    instances: &[Instance<InstancePlacement>],
    accounts: &Accounts,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(BTreeMap<Name, HostedEndpoint>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let mut endpoints = BTreeMap::new();
    let mut failures = Vec::new();
    for instance in instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))) {
        let name = instance.name();
        let apply = async {
            unsupported(instance).map_or(Ok(()), |reason| Err(refuse(name, reason)))?;
            let change = changes.get(name).ok_or_else(|| refuse(name, "the managed database has no reviewed operation"))?;
            change.require_offer(instance)?;
            let configuration = &change.intent.configuration;
            let servers = configuration.client(accounts).await?;
            let managed = Cluster { name, configuration, servers: &servers };
            let (cluster, attempt) = managed.acquire(&provisioning(claim, revision, Some(deadline)), change).await?;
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

pub(crate) async fn repair(accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::ManagedDatabase(name) = &id.target else { return Ok(false) };
    let Some(entry) = claim.state().journal().get(id) else { return Ok(false) };
    let plan = serde_path_to_error::deserialize::<_, Request>(request(id, entry)?.intent.inputs)?;
    let servers = plan.configuration.client(accounts).await?;
    let cluster = Cluster { name, configuration: &plan.configuration, servers: &servers };
    let run = provisioning(claim, id.revision, None);
    Ok(cluster.change(&run, (&id.target, id.action), &plan).await?.is_some())
}

pub(crate) fn configuration(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Configuration>, DeploymentError> {
    let created = origin(state, target).map(|(id, entry)| Ok::<_, DeploymentError>(serde_path_to_error::deserialize::<_, Request>(request(id, entry)?.intent.inputs)?));
    Ok(created.transpose()?.map(|request| request.configuration))
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Server>, DeploymentError> {
    let Some(configuration) = configuration(state, target)? else { return Ok(None) };
    let servers = configuration.client(accounts).await?;
    let found = read(&servers, &history(state, target)?, target, &configuration.settings(&configuration.major.to_string())).await?;
    Ok(found.map(|found| found.observed))
}

async fn read(servers: &Servers, held: &History, target: &OperationTarget, spec: &ServerSpec<'_>) -> Result<Option<Observation<Server>>, DeploymentError> {
    let owner = held.origin().ok_or_else(|| refused(target, "has no recorded database allocation"))?.request;
    let found = match held.lookup() {
        Some(Lookup::Id(id)) => servers.read_owned(id, owner, spec).await?,
        Some(Lookup::Owner(_)) | None => servers.find(spec, Some(owner)).await?,
    };
    let found = found.map(observed);
    identified(held, target, found.as_ref())?;
    Ok(found)
}

fn observed(server: Server) -> Observation<Server> { Observation::new(server.id.clone(), server.immutable_id.clone().unwrap_or_else(|| server.id.clone()), None, server.ready, server) }

pub(crate) async fn remove(accounts: &Accounts, target: &OperationTarget, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Uuid, DeploymentError> {
    let state = run.journal.state();
    let configuration = configuration(&state, target)?.ok_or_else(|| refused(target, "has no recorded database request"))?;
    let servers = configuration.client(accounts).await?;
    let held = history(&state, target)?;
    let version = configuration.major.to_string();
    let spec = configuration.settings(&version);
    let removal = Reconciler::new(
        Repetition::Conditional,
        async |_| read(&servers, &held, target, &spec).await,
        |found, _| found.is_none(),
        async |live, Attempt { owner, .. }| {
            let server = &live.ok_or_else(|| refused(target, "has no database to remove"))?.identity.id;
            servers.delete(server, owner).await?;
            Ok(Submission::new(server, None))
        },
        async |_| Ok(Progress::Finished),
    );
    removal.retire(run, target.clone(), Value::Null.into()).await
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
