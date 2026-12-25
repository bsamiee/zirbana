use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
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
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Declaration, Lookup, Observation, Recorded, Records, Scope, Supplier, Survey};
use zirbana_managed_databases::offers::Offer;
use zirbana_managed_databases::pools::{self, Pool};
use zirbana_managed_databases::servers::{self, Access, Capacity, Connection, Endpoint, Engine, Server};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::installation::IDLE_IN_TRANSACTION;
use zirbana_postgres::{DatabaseSpec, Endpoints};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::record::{CredentialKind, InstanceRecord, draw_credentials};
use crate::services::postgres::{self, DatabaseRequest};
use crate::state::{Claim, Snapshot, object};
use crate::storage::refused;
use crate::suppliers::{acquisition, obtain};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    resource: String,
    account: String,
    pub provider: Postgres,
    major: NonZero<u16>,
    #[serde(default)]
    pub origin: Origin,
}

impl Configuration {
    fn capacity(&self) -> Capacity { capacity(&self.provider) }

    fn runs(&self, server: &Observation<Server>) -> bool { server.observed.runs(&Engine::Postgres, Some(&self.major.to_string())) }

    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.holds(&self.capacity())) }

    async fn account(&self, accounts: &Accounts) -> Result<Team, DeploymentError> {
        let team = accounts.database_account(&self.resource, &self.provider)?;
        (team.account().await?.as_ref() == Some(&self.account))
            .then_some(team)
            .ok_or_else(|| DeploymentError::Destination { name: self.resource.clone(), reason: format!("the current account differs from the recorded team {}", self.account) })
    }

    async fn recorded(&self, servers: &dyn Supplier<Server>, address: &Address, held: &Recorded) -> Result<Observation<Server>, DeploymentError> { self.running(address, servers.require(held).await?) }

    fn running(&self, address: &Address, found: Observation<Server>) -> Result<Observation<Server>, DeploymentError> {
        self.runs(&found).then_some(found).ok_or_else(|| refused(address, format!("runs another engine than PostgreSQL {}", self.major)))
    }

    fn holder(&self, held: &Recorded) -> Uuid { held.owner.unwrap_or_else(|| Uuid::new_v5(&Uuid::NAMESPACE_OID, self.resource.as_bytes())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub(crate) configuration: Configuration,
    held: Option<Recorded>,
    pub(crate) observed: Option<Observation<Server>>,
    pub(crate) action: Action,
}

impl Change {
    pub(crate) async fn observe(
        backend: &Name,
        environment: &Name,
        (instance, origin): (&Instance<InstancePlacement>, &Origin),
        provider: &Postgres,
        accounts: &Accounts,
        state: &Snapshot,
    ) -> Result<Self, DeploymentError> {
        let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
        let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{environment}/{name}").as_bytes())[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse(name, "no supported PostgreSQL major was resolved"))?;
        let team = accounts.database_account(&resource, provider)?;
        let servers: &dyn Supplier<Server> = &team;
        let account = team.account().await?.ok_or_else(|| refuse(name, "no team ID was returned for the managed database account"))?;
        if configuration(state, &address)?.is_some_and(|prior| prior.account != account) {
            return Err(refuse(name, "changing the managed database account requires a data transfer"));
        }
        let configuration = Configuration { resource, account, provider: provider.clone(), major, origin: origin.clone() };
        let is_sent = state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.is_some());
        let held = state.acquired(&address, origin)?;
        let observed = match (&held, origin.id()) {
            (Some(held), _) => Some(configuration.recorded(servers, &address, held).await?),
            (None, _) if is_sent => None,
            (None, Some(id)) => {
                let found = servers.read(Lookup::Id(id)).await?.ok_or_else(|| refused(&address, "was not found at its declared native identity"))?;
                Some(configuration.running(&address, found)?)
            }
            (None, None) => {
                let is_taken = servers.discover().try_any(|server| ready(server.name.as_ref() == Some(&configuration.resource))).await?;
                (!is_taken).ok_or_else(|| refused(&address, "already exists without a recorded owner"))?;
                None
            }
        };
        let action = match &observed {
            None if !is_sent && let Some((owner, extension)) = extension(instance) => {
                let reason =
                    format!("the DigitalOcean offer does not establish whether PostgreSQL {major} supplies `{extension}` for {owner}. Use a server with a known extension catalog before ordering");
                return Err(refuse(name, reason));
            }
            None => Action::Create,
            Some(_) if is_sent => Action::Update,
            Some(server) if !server.ready => return Err(refused(&address, "is not ready for a change")),
            Some(server) if matches!(origin, Origin::Existing(_)) && !configuration.is_sized(server) => {
                return Err(refused(&address, format!("does not have the declared size {}, and `existing` never changes it. `adopt` takes it over", configuration.capacity())));
            }
            Some(_) if held.is_none() => acquisition(origin),
            Some(server) if configuration.is_sized(server) => Action::Keep,
            Some(_) => Action::Update,
        };
        Ok(Self { configuration, held, observed, action })
    }
}

struct Cluster<'cluster> {
    name: &'cluster Name,
    team: &'cluster Team,
}

impl Cluster<'_> {
    async fn share(
        &self,
        instance: &Instance<InstancePlacement>,
        cluster: &Observation<Server>,
        cluster_owner: Uuid,
        claim: &Claim,
        (is_included, bound): (&dyn Fn(&Address) -> bool, NonZero<usize>),
    ) -> Result<(HostedEndpoint, BTreeMap<Address, DeploymentError>), DeploymentError> {
        let (name, pools) = (self.name, self.team as &dyn Supplier<Pool>);
        let access = self.team.connection(cluster, false).await?;
        let (host, port) = endpoint(name, &access.endpoint)?;
        let endpoints = administered(name, &access)?;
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
                ShareKind::Database { extensions, settings, limits, .. } => Some(DatabaseRequest::new(share, (extensions, settings), *limits)),
                _ => None,
            })
            .update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned()))
            .collect::<Vec<_>>();
        let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
        let recorded = postgres::recorded_roles(&requests, record);
        let spec = zirbana_postgres::ServerSpec { databases: &databases, logins: &[], recorded: &recorded, .. };
        let server = postgres::server(endpoints, bound);
        let (observed, unread) = server.observe(&spec, &postgres::passwords(record)).await?;
        let is_selected = |database: &str| postgres::owner(&requests, database).is_none_or(is_included);
        let (planned, refused) = server.plan(&spec, &observed, unread).await;
        let planned = planned.of(&spec, is_selected);
        let failed = refused
            .into_iter()
            .filter(|(database, _)| is_selected(database))
            .map(|(database, failure)| (postgres::refused(failure, name, postgres::owner(&requests, &database)), database))
            .map(|(failure, database)| (database, failure));
        let failed = Mutex::new(failed.collect::<BTreeMap<_, _>>());
        let fail =
            |database: &str, result: Result<(), DeploymentError>| drop(result.err().and_then(|failure| failed.lock().unwrap_or_else(PoisonError::into_inner).insert(database.to_owned(), failure)));
        let left = server.apply(&planned, &BTreeSet::new(), &|role| record.share_secret(role, Generated::Password), async |_, _| Ok(()), async |database: &str, result| fail(database, result)).await;
        DeploymentError::all(left)?;
        let held = pools.discover().try_filter(|pool| ready(pool.observed.server == cluster.identity.id)).try_collect::<Vec<_>>().await?;
        let holder = |database: &str| Uuid::new_v5(&cluster_owner, database.as_bytes());
        let kept = |database: &str| {
            let owner = holder(database);
            let pool = held.iter().find(|pool| pool.is_owned_by(owner));
            pool.map(|pool| (pool, Recorded { identity: pool.identity.clone(), owner: Some(owner) }))
        };
        let sizes = spec.pooled_connections(&observed, bound);
        let stored = InstanceRecord { name, instance: record };
        let mut named = BTreeMap::new();
        for &DatabaseSpec { name: database, roles, .. } in databases.iter().filter(|wanted| is_selected(wanted.name)) {
            let user = roles.writer.as_str();
            if failed.lock().unwrap_or_else(PoisonError::into_inner).contains_key(database) {
                continue;
            }
            let pooled = async {
                let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| refuse(name, "invalid pool size"))?;
                let changed = match kept(user) {
                    Some((_, pool)) => pools.change(&pool, &size, cluster_owner).await,
                    None => pools.create(pools::Request { server: cluster, database, user, size }, holder(user)).await,
                }?;
                let pool = OptionFuture::from(changed.id.as_deref().map(|id| pools.read(Lookup::Id(id)))).await.transpose()?.flatten();
                let pool = pool.ok_or_else(|| refuse(name, "the provider holds no such pool"))?;
                let public = pool.observed.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| refuse(name, "the pool has no public endpoint"))?;
                let (pool_host, pool_port) = endpoint(name, public)?;
                Endpoints { host: &public.host, server: pool_port, ..endpoints }.verify_login(user, stored.credential(user, Generated::Password)?, &pool.observed.connection_name).await?;
                Ok::<_, DeploymentError>(NamedPool { host: pool_host, port: pool_port, database: pool.observed.connection_name })
            };
            match pooled.await {
                Ok(pool) => drop(named.insert(database.to_owned(), BTreeMap::from([(user.to_owned(), pool)]))),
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

pub(crate) async fn acquire(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let configuration = serde_path_to_error::deserialize::<_, Configuration>(&step.request.work)?;
    let team = configuration.account(accounts).await?;
    let (servers, version, capacity) = (&team as &dyn Supplier<Server>, configuration.major.to_string(), configuration.capacity());
    let (address, origin, sources) = (&step.change.address.clone(), &configuration.origin, BTreeSet::new());
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let name = &configuration.resource;
        let wanted = servers::Request { name, engine: Engine::Postgres, version: Some(&version), capacity: &capacity, network: None, sources: &sources, administrator: None, restore: None };
        Ok(ordering.create(servers, wanted).await?)
    };
    let held = obtain(servers, (address, origin, state.acquired(address, origin)?), step, create).await?;
    if held.owner.is_some() {
        step.change(servers, &held, servers::Change::Resize(&capacity), None).await?;
    }
    Ok(object(&held, origin)?)
}

pub(crate) async fn share(
    change: &Change,
    instance: &Instance<InstancePlacement>,
    accounts: &Accounts,
    claim: &Claim,
    selected: (&dyn Fn(&Address) -> bool, NonZero<usize>),
) -> Result<(HostedEndpoint, BTreeMap<Address, DeploymentError>), DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    unsupported(instance).map_or(Ok(()), |refused| Err(refuse(name, refused.reason)))?;
    let held = claim.state().held(&address)?.ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let team = change.configuration.account(accounts).await?;
    let cluster = change.configuration.recorded(&team, &address, &held).await?;
    Cluster { name, team: &team }.share(instance, &cluster, change.configuration.holder(&held), claim, selected).await
}

pub(crate) fn unclaimed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> BTreeSet<String> {
    let recorded = state.contents.record.instances.get(instance.name()).map_or_default(|record| postgres::recorded_roles(&[], record));
    recorded.into_keys().filter(|database| !instance.shares.iter().any(|share| share.native_name == *database)).collect()
}

pub(crate) async fn release_pools(change: &Change, address: &Address, unclaimed: &BTreeSet<String>, accounts: &Accounts, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(held) = state.held(&address.child(Segment::Runtime))? else { return Ok(()) };
    let (identity, owner) = (&held.identity, change.configuration.holder(&held));
    let team = change.configuration.account(accounts).await?;
    let pools: &dyn Supplier<Pool> = &team;
    for pool in pools.discover().try_filter(|pool| ready(pool.observed.server == identity.id)).try_collect::<Vec<_>>().await? {
        let holder = unclaimed.iter().map(|database| Uuid::new_v5(&owner, database.as_bytes())).find(|holder| pool.is_owned_by(*holder));
        if holder.is_some() {
            pools.remove(&Recorded { identity: pool.identity.clone(), owner: holder }, owner).await?;
        }
    }
    Ok(())
}

pub(crate) fn origin<'named>(named: &'named Environment, declared: Option<&Id<{ Kind::Instance }>>) -> &'named Origin {
    named.instances.iter().find(|instance| Some(&instance.id) == declared).map_or(const { &Origin::Create }, |instance| &instance.origin)
}

pub(crate) async fn survey(accounts: &Accounts, name: &Name, (provider, id): (&Postgres, &str), records: &Records) -> Result<Survey<Server>, DeploymentError> {
    let (team, capacity) = (accounts.database_account(name.as_ref(), provider)?, capacity(provider));
    Ok((&team as &dyn Supplier<Server>).survey(records, &[Declaration { id, changes: vec![servers::Change::Resize(&capacity)] }]).await)
}

fn capacity(provider: &Postgres) -> Capacity { Capacity { size: provider.size.clone(), nodes: NonZero::<u32>::MIN, storage_bytes: None } }

pub(crate) async fn stated_major(instance: &Instance<InstancePlacement<impl Sized>>, origin: &Origin, accounts: &Accounts) -> Result<Option<NonZero<u16>>, DeploymentError> {
    let Some((Hosting::Provider(HostedService::DigitaloceanPostgres(provider)), id)) = Some(&instance.placed.hosting).zip(origin.id()).filter(|_| instance.placed.major.is_none()) else {
        return Ok(instance.placed.major);
    };
    let team = accounts.database_account(instance.name().as_ref(), provider)?;
    let found = (&team as &dyn Supplier<Server>).read(Lookup::Id(id)).await?.ok_or_else(|| refused(&instance.address(), "was not found at its declared native identity"))?;
    Ok(found.observed.version.as_deref().and_then(|version| version.split('.').next()?.parse().ok()))
}

pub(crate) fn select_version<Machine>(instance: &mut Instance<InstancePlacement<Machine>>, offers: &BTreeMap<Name, Offer>, state: &Snapshot) -> Result<(), DeploymentError> {
    let name = instance.name();
    let prior = configuration(state, &instance.address().child(Segment::Runtime))?;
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

pub(crate) fn is_managed(state: &Snapshot, address: &Address) -> bool {
    state.record(address).is_some_and(|record| record.standing.iter().chain(&record.latest).any(|request| request.work.get("provider").is_some()))
}

pub(crate) fn configuration(state: &Snapshot, address: &Address) -> Result<Option<Configuration>, DeploymentError> {
    let request = state.record(address).and_then(|record| record.standing.as_ref().or_else(|| record.open())).filter(|request| request.work.get("provider").is_some());
    Ok(request.map(|request| serde_path_to_error::deserialize(&request.work)).transpose()?)
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<Option<Observation<Server>>, DeploymentError> {
    let Some((configuration, held)) = configuration(state, address)?.zip(state.held(address)?) else { return Ok(None) };
    let team = configuration.account(accounts).await?;
    let servers: &dyn Supplier<Server> = &team;
    let found = servers.read(Lookup::Id(&held.identity.id)).await?;
    let is_same = found.as_ref().is_none_or(|found| found.is(team.provider(), &held.identity) && servers.owns(found, held.owner));
    is_same.then_some(found).ok_or_else(|| refused(address, "differs from its recorded owner"))
}

pub(crate) async fn dispose(instance: &Address, database: &str, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let address = instance.child(Segment::Runtime);
    let (configuration, held) = configuration(state, &address)?.zip(state.held(&address)?).ok_or_else(|| refused(&address, "has no recorded database"))?;
    let team = configuration.account(accounts).await?;
    let access = team.connection(&configuration.recorded(&team, &address, &held).await?, false).await?;
    let name = Name::try_new(&*configuration.resource)?;
    Ok(postgres::server(administered(&name, &access)?, bound).drop_database(database, &postgres::role_names(database)).await?)
}

pub(crate) async fn remove(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let (configuration, held) = configuration(state, address)?.zip(state.held(address)?).ok_or_else(|| refused(address, "has no recorded database"))?;
    step.remove(&configuration.account(accounts).await? as &dyn Supplier<Server>, &held).await?;
    Ok(Outputs::default())
}

fn extension(instance: &Instance<InstancePlacement>) -> Option<(&Address, &zirbana::resource::postgres::Extension)> {
    instance.shares.iter().find_map(|share| match &share.kind {
        ShareKind::Database { extensions, .. } => extensions.first().map(|extension| (&share.owner, extension)),
        _ => None,
    })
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

fn administered<'access>(name: &Name, access: &'access Connection) -> Result<Endpoints<'access>, DeploymentError> {
    let administrator = access.login.as_ref().ok_or_else(|| refuse(name, "the provider supplied no administrator"))?;
    Ok(Endpoints {
        host: &access.endpoint.host,
        server: endpoint(name, &access.endpoint)?.1,
        ssl_mode: PgSslMode::Require,
        authority: access.authority.as_deref(),
        administrator: &administrator.user,
        superuser: false,
        password: &administrator.password,
        database: access.database.as_deref().ok_or_else(|| refuse(name, "the provider supplied no maintenance database"))?,
        ..
    })
}

fn refuse(name: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.into() } }
