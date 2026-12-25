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
use zirbana::reference::{Address, Origin, Segment};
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
use crate::changes::acquisition;
use crate::plan::Planner;
use crate::record::{CredentialKind, InstanceRecord, draw_credentials};
use crate::services::postgres::{self, DatabaseRequest};
use crate::state::{Claim, Snapshot, object};
use crate::storage::refused;
use crate::suppliers::{obtain, unsupported_by};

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

    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.holds(&self.capacity())) }

    async fn account(&self, accounts: &Accounts) -> Result<Team, DeploymentError> {
        let team = accounts.database_account(&self.resource, &self.provider)?;
        let is_same = team.account().await?.as_ref() == Some(&self.account);
        let refused = || DeploymentError::Destination { name: self.resource.clone(), reason: format!("the current account differs from the recorded team {}", self.account) };
        is_same.then_some(team).ok_or_else(refused)
    }

    fn running(&self, address: &Address, found: Observation<Server>) -> Result<Observation<Server>, DeploymentError> {
        let runs = found.observed.runs(&Engine::Postgres, Some(&self.major.to_string()));
        runs.then_some(found).ok_or_else(|| refused(address, format!("runs another engine than PostgreSQL {}", self.major)))
    }

    async fn recorded(&self, servers: &dyn Supplier<Server>, address: &Address, held: &Recorded) -> Result<Observation<Server>, DeploymentError> { self.running(address, servers.require(held).await?) }

    fn holder(&self, held: &Recorded) -> Uuid { held.owner.unwrap_or_else(|| Uuid::new_v5(&Uuid::NAMESPACE_OID, self.resource.as_bytes())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Change {
    pub(crate) configuration: Configuration,
    held: Option<Recorded>,
    pub(crate) observed: Option<Observation<Server>>,
    pub(crate) action: Action,
}

impl Change {
    pub(crate) async fn observe(Planner { operator, named, .. }: &Planner<'_>, instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Self, DeploymentError> {
        let (name, address, backend) = (instance.name(), instance.address().child(Segment::Runtime), &operator.document.backend);
        let refuse = |reason: &str| unsupported_by(name, reason);
        let (provider, origin) = (managed(instance).ok_or_else(|| refuse("names no managed PostgreSQL"))?, origin(named, instance));
        let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{}/{name}", named.id.name()).as_bytes())[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse("no supported PostgreSQL major was resolved"))?;
        let team = operator.accounts.database_account(&resource, provider)?;
        let servers: &dyn Supplier<Server> = &team;
        let account = team.account().await?.ok_or_else(|| refuse("no team ID was returned for the managed database account"))?;
        let is_moved = configuration(state, &address)?.is_some_and(|prior| prior.account != account);
        (!is_moved).ok_or_else(|| refuse("changing the managed database account requires a data transfer"))?;
        let configuration = Configuration { resource, account, provider: provider.clone(), major, origin: origin.clone() };
        let is_sent = state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.is_some());
        let held = state.acquired(&address, origin)?;
        let observed = match (&held, origin.id()) {
            (Some(held), _) => Some(configuration.recorded(servers, &address, held).await?),
            (None, _) if is_sent => None,
            (None, Some(id)) => Some(configuration.running(&address, found(servers, &address, id).await?)?),
            (None, None) => {
                let is_taken = servers.discover().try_any(|server| ready(server.name.as_ref() == Some(&configuration.resource))).await?;
                (!is_taken).ok_or_else(|| refused(&address, "already exists without a recorded owner"))?;
                None
            }
        };
        let action = match &observed {
            None if !is_sent && let Some((owner, extension)) = extension(instance) => {
                let unknown = format!("the DigitalOcean offer does not establish whether PostgreSQL {major} supplies `{extension}` for {owner}");
                return Err(refuse(&format!("{unknown}. Use a server with a known extension catalog before ordering")));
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
    let (address, origin) = (&step.change.address.clone(), &configuration.origin);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let name = &configuration.resource;
        let wanted = servers::Request {
            name,
            engine: Engine::Postgres,
            origin: servers::Origin::Empty { edition: None, version: Some(&version), administrator: None },
            capacity: &capacity,
            network: None,
            sources: None,
        };
        Ok(ordering.create(servers, wanted).await?)
    };
    let (held, _) = obtain(servers, address, origin, state.acquired(address, origin)?, step, create).await?;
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
    is_included: &dyn Fn(&Address) -> bool,
    bound: NonZero<usize>,
) -> Result<(HostedEndpoint, BTreeMap<Address, DeploymentError>), DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    unsupported(instance).map_or(Ok(()), |refused| Err(unsupported_by(name, refused.reason)))?;
    let held = claim.state().held(&address)?.ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let team = change.configuration.account(accounts).await?;
    let (cluster, owner, pools) = (change.configuration.recorded(&team, &address, &held).await?, change.configuration.holder(&held), &team as &dyn Supplier<Pool>);
    let access = team.connection(&cluster, false).await?;
    let ((host, port), endpoints) = (endpoint(name, &access.endpoint)?, administered(name, &access)?);
    let logins = instance.shares.iter().flat_map(|share| [share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)]).collect::<Vec<_>>();
    let drawing = claim.update(|state| {
        let record = core::mem::take(&mut state.services);
        state.services = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
        Ok::<_, DeploymentError>(())
    });
    drawing.await?;
    let state = claim.state();
    let record = state.services.instances.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
    let requests = instance.shares.iter().filter_map(|share| match &share.kind {
        ShareKind::Database { extensions, settings, limits, .. } => Some(DatabaseRequest::new(share, (extensions, settings), *limits)),
        _ => None,
    });
    let requests = requests.update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned())).collect::<Vec<_>>();
    let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let recorded = postgres::recorded_roles(&requests, record);
    let spec = zirbana_postgres::ServerSpec { databases: &databases, logins: &[], recorded: &recorded, .. };
    let server = postgres::server(endpoints, bound);
    let (observed, unread) = server.observe(&spec, &postgres::passwords(record)).await?;
    let is_selected = |database: &str| postgres::owner(&requests, database).is_none_or(is_included);
    let (planned, refused) = server.plan(&spec, &observed, unread).await;
    let failed = refused.into_iter().filter(|(database, _)| is_selected(database));
    let failed = failed.map(|(database, failure)| (database.clone(), postgres::refused(failure, name, postgres::owner(&requests, &database))));
    let failed = Mutex::new(failed.collect::<BTreeMap<_, _>>());
    let fail = |database: &str, failure| drop(failed.lock().unwrap_or_else(PoisonError::into_inner).insert(database.to_owned(), failure));
    let settled = async |database: &str, result: Result<(), DeploymentError>| result.err().into_iter().for_each(|failure| fail(database, failure));
    let left = server.apply(&planned.of(&spec, is_selected), &BTreeSet::new(), &|role| record.share_secret(role, Generated::Password), async |_, _| Ok(()), settled).await;
    DeploymentError::all(left)?;
    let open = pools.discover().try_filter(|pool| ready(pool.observed.server == cluster.identity.id)).try_collect::<Vec<_>>().await?;
    let (sizes, stored) = (spec.pooled_connections(&observed, bound), InstanceRecord { name, instance: record });
    let pooled = async |database: &str, user: &str| {
        let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| unsupported_by(name, "invalid pool size"))?;
        let (holder, settings) = (Uuid::new_v5(&owner, user.as_bytes()), pools::Settings { database, user: Some(user), size, .. });
        let changed = match open.iter().find(|pool| pool.is_owned_by(holder)) {
            Some(pool) => pools.change(&Recorded { identity: pool.identity.clone(), owner: Some(holder) }, &settings, owner).await,
            None => pools.create(pools::Request { server: &cluster, settings }, holder).await,
        }?;
        let pool = OptionFuture::from(changed.id.as_deref().map(|id| pools.read(Lookup::Id(id)))).await.transpose()?.flatten();
        let pool = pool.ok_or_else(|| unsupported_by(name, "the provider holds no such pool"))?.observed;
        let public = pool.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| unsupported_by(name, "the pool has no public endpoint"))?;
        let (at, listening) = endpoint(name, public)?;
        Endpoints { host: &public.host, server: listening, ..endpoints }.verify_login(user, stored.credential(user, Generated::Password)?, &pool.connection_name).await?;
        Ok::<_, DeploymentError>(NamedPool { host: at, port: listening, database: pool.connection_name })
    };
    let mut named = BTreeMap::new();
    for &DatabaseSpec { name: database, roles, .. } in databases.iter().filter(|wanted| is_selected(wanted.name)) {
        let user = roles.writer.as_str();
        let is_failed = failed.lock().unwrap_or_else(PoisonError::into_inner).contains_key(database);
        match OptionFuture::from((!is_failed).then(|| pooled(database, user))).await.transpose() {
            Ok(pool) => named.extend(pool.map(|pool| (database.to_owned(), BTreeMap::from([(user.to_owned(), pool)])))),
            Err(failure) => fail(database, failure),
        }
    }
    let failed = failed.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter();
    let failed = failed.map(|(database, failure)| (postgres::owner(&requests, &database).cloned().unwrap_or_else(|| instance.address()), failure)).collect();
    let tls = access.authority.clone().map_or(Tls::Require, |authority| Tls::Verified { authority });
    Ok((HostedEndpoint { host, port, pool: Some(PostgresPool::Named(named)), reader: None, region: cluster.location.region.clone(), tls }, failed))
}

pub(crate) fn unclaimed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> BTreeSet<String> {
    let recorded = state.services.instances.get(instance.name()).map_or_default(|record| postgres::recorded_roles(&[], record));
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

pub(crate) const fn managed<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<&Postgres> {
    if let Hosting::Provider(HostedService::DigitaloceanPostgres(provider)) = &instance.placed.hosting { Some(provider) } else { None }
}

fn origin<'named, P>(named: &'named Environment, instance: &Instance<P>) -> &'named Origin {
    let declared = named.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

async fn found(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

pub(crate) async fn survey(accounts: &Accounts, name: &Name, provider: &Postgres, id: &str, records: &Records) -> Result<Survey<Server>, DeploymentError> {
    let (team, capacity) = (accounts.database_account(name.as_ref(), provider)?, capacity(provider));
    Ok((&team as &dyn Supplier<Server>).survey(records, &[Declaration { id, changes: vec![servers::Change::Resize(&capacity)] }]).await)
}

fn capacity(provider: &Postgres) -> Capacity { Capacity { size: provider.size.clone(), nodes: None, storage_bytes: None } }

pub(crate) async fn major<Machine>(
    instance: &Instance<InstancePlacement<Machine>>,
    named: &Environment,
    accounts: &Accounts,
    offers: &BTreeMap<Name, Offer>,
    state: &Snapshot,
) -> Result<Option<NonZero<u16>>, DeploymentError> {
    let (name, address) = (instance.name(), instance.address());
    let prior = configuration(state, &address.child(Segment::Runtime))?;
    let Some(provider) = managed(instance) else {
        return prior.is_none().then_some(instance.placed.major).ok_or_else(|| unsupported_by(name, "moving the managed database to a machine requires a data transfer"));
    };
    let stated = match (instance.placed.major, origin(named, instance).id()) {
        (None, Some(id)) => {
            let found = found(&accounts.database_account(name.as_ref(), provider)?, &address, id).await?;
            found.observed.version.as_deref().and_then(|version| version.split('.').next()?.parse().ok())
        }
        (major, _) => major,
    };
    let is_moved = |held: &Configuration| (&held.provider.region, &held.provider.credential) != (&provider.region, &provider.credential);
    let retained = state.volumes.get(name).map(|machine| format!("the retained volume on {machine} requires a data transfer before switching to managed hosting"));
    let moved = prior.as_ref().filter(|prior| is_moved(prior)).map(|_| "moving a managed database requires a data transfer".to_owned());
    let upgraded = prior.as_ref().filter(|prior| stated.is_some_and(|major| major != prior.major)).map(|_| "changing a managed PostgreSQL major requires an upgrade".to_owned());
    retained.or(moved).or(upgraded).map_or(Ok(()), |reason| Err(unsupported_by(name, reason)))?;
    let major = stated.or_else(|| prior.map(|prior| prior.major)).or_else(|| offers.get(name)?.latest_major());
    major.map(Some).ok_or_else(|| unsupported_by(name, "the provider listed no available PostgreSQL major"))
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

pub(crate) async fn others(address: &Address, known: &BTreeSet<&str>, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
    let Some((configuration, found)) = configuration(state, address)?.zip(find(accounts, state, address).await?) else { return Ok(BTreeSet::new()) };
    let (access, name) = (configuration.account(accounts).await?.connection(&found, false).await?, Name::try_new(&*configuration.resource)?);
    Ok(postgres::server(administered(&name, &access)?, bound).other_databases(known).await?)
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
    let port = NonZero::new(*port).ok_or_else(|| unsupported_by(name, "the database service provided no TCP port"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(address)) => Host::Ipv4(address),
        Ok(IpAddr::V6(address)) => Host::Ipv6(address),
        Err(_) => Host::parse(host).map_err(|source| unsupported_by(name, source.to_string()))?,
    };
    Ok((host, port))
}

fn administered<'access>(name: &Name, access: &'access Connection) -> Result<Endpoints<'access>, DeploymentError> {
    let administrator = access.login.as_ref().ok_or_else(|| unsupported_by(name, "the provider supplied no administrator"))?;
    Ok(Endpoints {
        host: &access.endpoint.host,
        server: endpoint(name, &access.endpoint)?.1,
        ssl_mode: PgSslMode::Require,
        authority: access.authority.as_deref(),
        administrator: &administrator.user,
        superuser: false,
        password: &administrator.password,
        database: access.database.as_deref().ok_or_else(|| unsupported_by(name, "the provider supplied no maintenance database"))?,
        ..
    })
}
