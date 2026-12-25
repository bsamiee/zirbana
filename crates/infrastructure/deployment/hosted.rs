use core::future::ready;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::TryStreamExt;
use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgSslMode;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{sleep, timeout};
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::{self, HostedService};
use zirbana::machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Declaration, Lookup, Observation, Provider, ProviderError, Recorded, Records, Supplier, Survey, http};
use zirbana_managed_databases::pools::{self, Pool};
use zirbana_managed_databases::servers::{self, Capacity, Connection, Endpoint, Engine, Login, Server, Source};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::installation::{ADMINISTRATOR, IDLE_IN_TRANSACTION};
use zirbana_postgres::{Endpoints, PostgresError, connection};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::record::Record;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::providers::{Cloud, Place};
use crate::application::task::{data_shares, intend_seeds};
use crate::changes::{Live, Standing, acquisition};
use crate::errors::both;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::plan::Planner;
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, draw_credentials, draw_secrets};
use crate::release::Running;
use crate::services::postgres::{self, DatabaseRequest, Reconciled};
use crate::services::unserved;
use crate::state::{Claim, Snapshot, object};
use crate::storage::refused;
use crate::suppliers::{Identities, Suppliers, obtain, unsupported_by};
use crate::worker::Transfers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    instance: Name,
    resource: String,
    pub provider: HostedService,
    major: NonZero<u16>,
    pub machines: BTreeSet<Id<{ Kind::Machine }>>,
    pub origin: Origin,
}

impl Configuration {
    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.holds(&capacity(&self.provider))) }

    const fn is_generated(&self) -> bool { matches!(self.provider, HostedService::AzurePostgres(_) | HostedService::GoogleCloudSql(_)) }

    async fn account(&self, accounts: &Accounts) -> Result<Arc<dyn Cloud>, DeploymentError> { Ok(accounts.database_account(&self.resource, &self.provider).await?) }

    fn running(&self, address: &Address, found: Observation<Server>) -> Result<Observation<Server>, DeploymentError> {
        let runs = found.observed.runs(Engine::Postgres, Some(&self.major.to_string()));
        runs.then_some(found).ok_or_else(|| refused(address, format!("does not run PostgreSQL {}. Declare the major it runs, or upgrade it at its provider", self.major)))
    }

    async fn recorded(&self, servers: &dyn Supplier<Server>, address: &Address, held: &Recorded) -> Result<Observation<Server>, DeploymentError> { self.running(address, servers.require(held).await?) }

    async fn admission(&self, accounts: &Accounts, named: &Environment, identities: Identities<'_>) -> Result<Option<Admission>, DeploymentError> {
        let stated = self.provider.admits();
        let ranges = stated.iter().filter_map(|admits| if let hosting::Admission::Range(range) = admits { Some(Source::Network(*range)) } else { None });
        match (&self.origin, &self.provider) {
            (Origin::Existing(_), _) => Ok(Admission::stated(ranges.collect())),
            (Origin::Create | Origin::Adopt(_), HostedService::AwsRds(server)) => Ok(Admission::stated(server.security_groups.iter().map(|group| Source::SecurityGroup(group.to_string())).collect())),
            (Origin::Create | Origin::Adopt(_), _) => {
                let machines = named.machines.iter().filter(|machine| self.machines.contains(&machine.id));
                let answers = join_all(machines.map(async |machine| self.sources(accounts, machine, identities).await.map(|sources| sources.ok_or(&machine.id)))).await;
                let (sources, awaited): (Vec<_>, BTreeSet<_>) = answers.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().partition_result();
                let sources = ranges.chain(sources.into_iter().flatten()).collect::<BTreeSet<_>>();
                let is_open = matches!(self.provider, HostedService::DigitaloceanPostgres(_)) && sources.is_empty() && awaited.is_empty();
                let own = OptionFuture::from((is_open || stated.contains(&hosting::Admission::Runner)).then(own_address)).await.transpose()?;
                let sources = sources.into_iter().chain(own.map(Source::Network)).collect::<BTreeSet<_>>();
                let sources = if sources.iter().any(Source::is_everyone) { [Source::EVERYONE].into() } else { sources };
                Ok(Some(Admission { sources, awaited: awaited.into_iter().cloned().collect() }))
            }
        }
    }

    async fn sources(&self, accounts: &Accounts, machine: &machine::Machine, identities: Identities<'_>) -> Result<Option<Vec<Source>>, DeploymentError> {
        let unnamed =
            |reason: &str| refused(&Address::from(&machine.id), format!("{reason}, by which `{}` could admit it. State the address it connects from in `admits` of the server", self.instance));
        let reachable = |addresses: Vec<IpAddr>| {
            let public = addresses.iter().map(IpAddr::to_canonical).filter(|address| address.is_ipv4() && address.is_global()).map(|address| Source::Network(address.into())).collect::<Vec<_>>();
            let is_named = !public.is_empty() || self.provider.admits().iter().any(|admits| matches!(admits, hosting::Admission::Range(_)));
            is_named.then_some(Some(public)).ok_or_else(|| unnamed("has no public IPv4 address"))
        };
        match (&machine.capacity, identities.held(&(&machine.id).into())?, &self.provider) {
            (machine::Capacity::Digitalocean(droplet), held, HostedService::DigitaloceanPostgres(server)) if droplet.credential == server.credential =>
                Ok(held.map(|held| vec![Source::Machine(held.identity.id)])),
            (machine::Capacity::Ssh(server), ..) => {
                let found = lookup_host((server.host.to_string(), 0)).await.map_err(|error| unnamed(&format!("has a host name that leads to no address ({error})")))?;
                reachable(found.map(|found| found.ip()).collect())
            }
            (.., None, _) => Ok(None),
            (capacity, Some(held), _) => reachable(accounts.compute(capacity, Some(&held.identity.id)).await?.machines().require(&held).await?.observed.public),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Admission {
    sources: BTreeSet<Source>,
    awaited: BTreeSet<Id<{ Kind::Machine }>>,
}

impl Admission {
    fn stated(sources: BTreeSet<Source>) -> Option<Self> { (!sources.is_empty()).then_some(Self { sources, awaited: BTreeSet::new() }) }

    fn is_reached(&self, server: &Observation<Server>, origin: &Origin) -> bool {
        server.observed.sources.as_ref().is_some_and(|held| match origin {
            Origin::Existing(_) => self.sources.iter().all(|source| held.iter().any(|held| matches!((held, source), (Source::Network(held), Source::Network(source)) if held.contains(source)))),
            Origin::Create | Origin::Adopt(_) => self.awaited.is_empty() && *held == self.sources,
        })
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Change {
    pub(crate) configuration: Configuration,
    pub(crate) held: Option<Recorded>,
    pub(crate) observed: Option<Observation<Server>>,
    admission: Option<Admission>,
    pub(crate) action: Action,
}

impl Change {
    pub(crate) async fn observe(Planner { operator, named, .. }: &Planner<'_>, placement: &Placement, instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Self, DeploymentError> {
        let (name, address, backend) = (instance.name(), instance.address().child(Segment::Runtime), &operator.document.backend);
        let refuse = |reason: &str| unsupported_by(name, reason);
        let (provider, origin) = (managed(instance).ok_or_else(|| refuse("names no managed PostgreSQL"))?, origin(named, instance));
        let resource = format!("db-{}", hex::encode(&Sha256::digest(format!("{backend}/{}/{name}", named.id.name()).as_bytes()).0[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse("no supported PostgreSQL major was resolved"))?;
        let is_here = configuration(state, &address)?.is_none_or(|prior| Place::of_service(&prior.provider) == Place::of_service(provider));
        is_here.ok_or_else(|| refuse("moving a managed database to another supplier or region requires a data transfer"))?;
        let is_admitted = !matches!((provider, origin), (HostedService::AwsRds(_), _) | (_, Origin::Existing(_)));
        let machines = is_admitted.then(|| served(placement, instance, named, state)).transpose()?.unwrap_or_default();
        let configuration = Configuration { instance: name.clone(), resource, provider: provider.clone(), major, machines, origin: origin.clone() };
        let is_unknown = configuration.is_generated() && origin.id().is_some() && state.services.instances.get(name).is_none_or(|held| !held.secrets.contains_key(&Generated::Password));
        (!is_unknown).ok_or_else(|| refuse("its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`"))?;
        let account = configuration.account(&operator.accounts).await?;
        let servers: &dyn Supplier<Server> = &*account;
        let is_sent = state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.is_some());
        let held = state.acquired(&address, origin)?;
        let observed = match (&held, origin.id()) {
            (Some(held), _) => Some(configuration.recorded(servers, &address, held).await?),
            (None, _) if is_sent => None,
            (None, Some(id)) => Some(configuration.running(&address, found(servers, &address, id).await?)?),
            (None, None) => {
                let is_taken = servers.discover().try_any(|server| ready(server.name.as_ref() == Some(&configuration.resource))).await?;
                (!is_taken).ok_or_else(|| refused(&address, "already exists without a recorded owner"))?;
                let extension = instance.shares.iter().find_map(|share| if let ShareKind::Database { extensions, .. } = &share.kind { Some((&share.owner, extensions.first()?)) } else { None });
                let unknown = extension.map(|(owner, extension)| format!("the offer of {} does not establish whether PostgreSQL {major} supplies `{extension}` for {owner}", servers.provider()));
                unknown.map_or(Ok(()), |unknown| Err(refuse(&format!("{unknown}. Use a server with a known extension catalog before ordering"))))?;
                None
            }
        };
        let admission = configuration.admission(&operator.accounts, named, state.into()).await?;
        let is_admitting = |server| admission.as_ref().is_none_or(|admission| admission.is_reached(server, origin));
        let action = match &observed {
            Some(_) if is_sent => Action::Update,
            Some(server) if !server.ready => return Err(refused(&address, "is not ready for a change")),
            Some(server) if matches!(origin, Origin::Existing(_)) && !configuration.is_sized(server) => {
                return Err(refused(&address, format!("does not have the declared size {}, and `existing` never changes it. `adopt` takes it over", capacity(provider))));
            }
            Some(server) if matches!(origin, Origin::Existing(_)) && !is_admitting(server) => {
                return Err(refused(&address, "shuts out a range in its `admits`, and `existing` never changes that. Admit it at the supplier, or take the server over with `adopt`"));
            }
            Some(server) if held.is_some() && configuration.is_sized(server) && is_admitting(server) => Action::Keep,
            Some(_) if held.is_some() => Action::Update,
            _ => acquisition(origin),
        };
        Ok(Self { configuration, held, observed, admission, action })
    }

    fn admitted(&self) -> Option<(String, String)> {
        let admission = self.admission.as_ref().filter(|_| !matches!(self.configuration.origin, Origin::Existing(_)))?;
        let held = self.observed.as_ref().map(|server| server.observed.sources.iter().flatten().filter(|held| !admission.sources.contains(held)).join(", "));
        let is_changed = self.observed.as_ref().is_none_or(|server| !admission.is_reached(server, &self.configuration.origin));
        let words = self.configuration.machines.iter().map(ToString::to_string).chain(self.configuration.provider.admits().iter().map(ToString::to_string)).join(", ");
        let accepts = [words, admission.sources.iter().join(", ")].into_iter().find(|accepts| !accepts.is_empty());
        is_changed.then(|| (accepts.unwrap_or_else(|| "nobody".to_owned()), held.unwrap_or_default()))
    }

    pub(crate) fn live(&self) -> Option<Live> {
        let (accepts, closes) = self.admitted().filter(|_| self.observed.is_none() || self.held.is_some())?;
        let shown = if closes.is_empty() { json!({ "accepts": accepts }) } else { json!({ "accepts": accepts, "closes": closes }) };
        let is_resized = self.observed.as_ref().is_some_and(|server| !self.configuration.is_sized(server));
        let effects = if is_resized { (Interruption::Connections, DataEffect::Retained) } else { (Interruption::None, DataEffect::None) };
        Some(if self.observed.is_none() { Live::ordered(shown) } else { Live { standing: Standing::Differs(["admits".to_owned()].into()), effects, shown } })
    }

    pub(crate) fn notes(&self) -> impl Iterator<Item = String> {
        let taken = self.admitted().filter(|(_, closes)| self.action == Action::Adopt && !closes.is_empty());
        let taken = taken.map(|(accepts, closes)| format!("accepts {accepts} alone once `adopt` takes it over, and shuts out {closes}. State in `admits` what still connects"));
        let sources = self.admission.as_ref().filter(|_| !matches!(self.configuration.origin, Origin::Existing(_))).map(|admission| &admission.sources);
        let sources = sources.or_else(|| self.observed.as_ref()?.observed.sources.as_ref());
        let is_open = sources.is_some_and(|sources| sources.iter().any(Source::is_everyone));
        let open = is_open.then(|| "accepts connections from every address, with its password and TLS as the only protection".to_owned());
        iter::chain(taken, open)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.placed.hosting {
        Hosting::Machine { .. } => None,
        Hosting::Unserved(engine) => Some(unserved(instance, *engine)),
        Hosting::Provider(offering) if offering.size().is_some() => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if structure.is_none() && queues.is_empty() && streams.is_empty() => None,
            _ => refused(format!("cannot apply the schema, queues or streams declared for {} on managed PostgreSQL. Leave them out, or serve it from a machine", share.owner)),
        }),
        Hosting::Provider(offering) => refused(format!("needs {offering}, which no deployment can order. Leave it out of `hosted`, and a machine serves {}", instance.category)),
    }
}

fn served(placement: &Placement, instance: &Instance<InstancePlacement>, named: &Environment, state: &Snapshot) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
    let uses = |app: &Id<{ Kind::App }>| !data_shares(&placement.dependencies, [instance], app).is_empty();
    let placed = placement.processes.iter().filter(|run| uses(&run.process.app)).flat_map(|run| run.on.keys()).map(Id::name).cloned();
    let released = state.releasing().chain(state.released().map(|(_, request)| request)).filter_map(|request| Running::read(request).transpose());
    let released = released.collect::<Result<Vec<_>, _>>()?.into_iter().flat_map(|running| running.containers.into_keys());
    let on = released.filter(|replica| uses(&replica.process.app)).map(|replica| replica.machine).chain(placed).collect::<BTreeSet<_>>();
    Ok(named.machines.iter().map(|machine| &machine.id).filter(|id| on.contains(id.name())).cloned().collect())
}

pub(crate) async fn acquire(suppliers: &Suppliers<'_>, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let (Connections { environment, accounts, .. }, claim, state) = (suppliers.connections, suppliers.claim, suppliers.state);
    let configuration = serde_path_to_error::deserialize::<_, Configuration>(&step.request.work)?;
    let account = configuration.account(accounts).await?;
    let (servers, version, capacity) = (&*account as &dyn Supplier<Server>, configuration.major.to_string(), capacity(&configuration.provider));
    let (address, origin) = (&step.change.address, &configuration.origin);
    let admission = configuration.admission(accounts, environment, Identities::of(state, step)).await?;
    let awaited = admission.iter().flat_map(|admission| &admission.awaited).next();
    awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
    let sources = admission.as_ref().map(|admission| &admission.sources);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let administrator = OptionFuture::from(configuration.is_generated().then(|| administrator(claim, &configuration.instance))).await.transpose()?;
        let wanted = servers::Request {
            name: &configuration.resource,
            engine: Engine::Postgres,
            origin: servers::Origin::Empty { version: Some(&version), administrator: administrator.as_ref() },
            capacity: &capacity,
            network: None,
            sources: sources.filter(|_| servers.provider() != Provider::Azure),
        };
        Ok(ordering.create(servers, wanted).await?)
    };
    let (held, _) = obtain(servers, origin, state.acquired(address, origin)?, step, create).await?;
    if held.owner.is_some() {
        step.change(servers, &held, servers::Change::Resize(&capacity), None).await?;
        OptionFuture::from(sources.map(|wanted| step.change(servers, &held, servers::Change::Admit(wanted), None))).await.transpose()?;
    }
    object(step, &held, origin)
}

async fn administrator(claim: &Claim, instance: &Name) -> Result<Login, DeploymentError> {
    let wanted = [CredentialRequest { instance: instance.clone(), volume: None, secrets: &[Generated::Password] }];
    let drawing = claim.update(|state| {
        state.services = draw_secrets(mem::take(&mut state.services), &wanted, &BTreeSet::new(), UnwrapErr(SysRng))?;
        Ok::<_, DeploymentError>(())
    });
    drawing.await?;
    Ok(Login { user: ADMINISTRATOR.to_owned(), password: claim.state().services.stored(instance)?.secret(Generated::Password)?.clone() })
}

// --- [ADMISSION]

async fn own_address() -> Result<IpNet, DeploymentError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?.accepted()?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    Ok(address.map(|address| IpAddr::V4(address).into()).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))?)
}

async fn attended<T>(
    servers: &dyn Supplier<Server>,
    (address, held, server): (&Address, &Recorded, &Observation<Server>),
    work: impl AsyncFnOnce() -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let is_ours = held.owner.is_some() && servers.provider() != Provider::Aws;
    let guarded = server.observed.sources.as_ref().filter(|sources| is_ours && !sources.iter().any(Source::is_everyone));
    let own = OptionFuture::from(guarded.map(|_| own_address())).await.transpose()?;
    match guarded.zip(own).filter(|(sources, own)| !sources.iter().any(|source| matches!(source, Source::Network(range) if range.contains(own)))) {
        None => work().await,
        Some((sources, own)) => {
            admit(servers, held, &sources.iter().cloned().chain([Source::Network(own)]).collect()).await?;
            let worked = async {
                arrive(address, server).await?;
                work().await
            };
            let worked = worked.await;
            both(worked, admit(servers, held, sources).await).map(|(done, ())| done)
        }
    }
}

async fn admit(servers: &dyn Supplier<Server>, held: &Recorded, sources: &BTreeSet<Source>) -> Result<(), DeploymentError> {
    let sent = servers.change(held, &servers::Change::Admit(sources), Uuid::new_v4()).await?;
    Ok(OptionFuture::from(sent.operation.as_ref().map(|operation| servers.finish(operation, "change who reaches the database server"))).await.transpose().map(drop)?)
}

async fn arrive(address: &Address, server: &Observation<Server>) -> Result<(), DeploymentError> {
    const WITHIN: Duration = Duration::from_mins(5);
    let Some(Endpoint { host, port, .. }) = server.observed.endpoints.iter().find(|endpoint| endpoint.private != Some(true)) else { return Ok(()) };
    let trying = async {
        while !matches!(timeout(Duration::from_secs(5), TcpStream::connect((host.as_str(), *port))).await, Ok(Ok(_))) {
            sleep(Duration::from_secs(1)).await;
        }
    };
    timeout(WITHIN, trying).await.map_err(|_| refused(address, format!("did not answer at {host}:{port} within {} minutes after it admitted this computer", WITHIN.as_secs() / 60)))
}

// --- [DATABASES]

pub(crate) struct Shared {
    pub(crate) endpoint: HostedEndpoint,
    pub(crate) databases: Vec<(Address, Result<(), DeploymentError>)>,
    pub(crate) reconciled: Reconciled,
}

pub(crate) async fn share(
    (change, taken): (&Change, Option<Recorded>),
    instance: &Instance<InstancePlacement>,
    Operator { document, accounts, .. }: &Operator<'_>,
    claim: &Claim,
    is_included: &dyn Fn(&Address) -> bool,
    retires: bool,
    bound: NonZero<usize>,
) -> Result<Shared, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let held = taken.or_else(|| change.held.clone()).ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let (account, pooling) = (change.configuration.account(accounts).await?, accounts.pooling_account(name, &change.configuration.provider)?);
    let cluster = change.configuration.recorded(&*account, &address, &held).await?;
    let access = account.connection(&cluster, false).await?;
    let (host, port) = endpoint(&address, &access.endpoint)?;
    let logins = instance.shares.iter().flat_map(|share| [share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)]).collect::<Vec<_>>();
    let drawing = claim.update(|state| {
        let record = mem::take(&mut state.services);
        state.services = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
        Ok::<_, DeploymentError>(())
    });
    drawing.await?;
    let state = claim.state();
    let mut serving = state.services.stored(name)?.instance.clone();
    serving.shares.retain(|login, _| retires || logins.contains(login));
    let (stored, endpoints) = (InstanceRecord { name, instance: &serving }, administered(&address, &access, serving.secrets.get(&Generated::Password))?);
    let requests = instance.shares.iter().filter_map(|share| match &share.kind {
        ShareKind::Database { extensions, settings, limits, .. } =>
            Some(DatabaseRequest { is_selected: is_included(&share.owner), ..DatabaseRequest::new(share, (extensions, settings), *limits).beside(&state) }),
        _ => None,
    });
    let requests = requests.update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned())).collect::<Vec<_>>();
    let open = OptionFuture::from(pooling.as_ref().map(|team| pools::held(team, &cluster.identity.id))).await.transpose()?.unwrap_or_default();
    let (named, databases) = (Mutex::new(BTreeMap::new()), Mutex::new(Vec::new()));
    let pooled = async |request: &DatabaseRequest<'_>, connections: Option<u64>| {
        let Some(team) = &pooling else { return Ok(()) };
        let pools: &dyn Supplier<Pool> = team;
        let (database, user) = (request.native_name, &request.roles.writer);
        let size = connections.and_then(|connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| unsupported_by(name, "invalid pool size"))?;
        let holder = pool_holder(&cluster.identity.id, user);
        match open.iter().find(|pool| pool.is_owned_by(holder)) {
            Some(pool) => pools.change(&Recorded { identity: pool.identity.clone(), owner: Some(holder), account: None }, &size, holder).await,
            None => pools.create(pools::Request { server: &cluster, database, user, size }, holder).await,
        }?;
        let made = pools::held(team, &cluster.identity.id).await?.into_iter().find(|pool| pool.is_owned_by(holder));
        let pool = made.ok_or_else(|| unsupported_by(name, "the provider holds no such pool"))?.observed;
        let public = pool.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| unsupported_by(name, "the pool has no public endpoint"))?;
        let (at, listening) = endpoint(&address, public)?;
        Endpoints { host: &public.host, server: listening, ..endpoints }.verify_login(user, stored.credential(user, Generated::Password)?, &pool.connection_name).await?;
        named.lock().entry(database.to_owned()).or_insert_with(BTreeMap::new).insert(user.clone(), NamedPool { host: at, port: listening, database: pool.connection_name });
        Ok(())
    };
    let created = async |made: &BTreeSet<&Address>| intend_seeds(document, made, claim).await;
    let settled = |database: &Address, result| databases.lock().push((database.clone(), result));
    let reconciling = async || postgres::reconcile(&postgres::server(endpoints, bound), stored, &requests, (&Transfers::default(), retires), created, pooled, settled).await;
    let reconciled = attended(&*account, (&address, &held, &cluster), reconciling).await?;
    let pool = Some(if pooling.is_some() { PostgresPool::Named(named.into_inner()) } else { PostgresPool::Shared { host: host.clone(), port } });
    let tls = access.authority.clone().map_or(Tls::Require, |authority| Tls::Verified { authority });
    Ok(Shared { endpoint: HostedEndpoint { host, port, pool, reader: None, region: cluster.location.region.clone(), tls }, databases: databases.into_inner(), reconciled })
}

pub(crate) fn unclaimed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> BTreeSet<String> {
    let recorded = state.services.instances.get(instance.name()).map_or_default(|record| postgres::recorded_roles(&[], record));
    recorded.into_iter().map(|(database, _)| database).filter(|database| !instance.shares.iter().any(|share| share.native_name == *database)).collect()
}

pub(crate) async fn release_pools(change: &Change, unclaimed: &BTreeSet<String>, accounts: &Accounts) -> Result<(), DeploymentError> {
    let Configuration { instance, provider, .. } = &change.configuration;
    let closing = change.held.as_ref().zip(accounts.pooling_account(instance, provider)?);
    let closing = closing.as_ref().map(|(held, team)| close_pools(team, &held.identity.id, unclaimed.iter().map(String::as_str)));
    Ok(OptionFuture::from(closing).await.transpose().map(drop)?)
}

fn pool_holder(server: &str, database: &str) -> Uuid { Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, server.as_bytes()), database.as_bytes()) }

async fn close_pools(team: &Team, server: &str, databases: impl IntoIterator<Item = &str>) -> Result<(), ProviderError> {
    let (supplier, holders) = (team as &dyn Supplier<Pool>, databases.into_iter().map(|database| pool_holder(server, database)).collect::<BTreeSet<_>>());
    let held = pools::held(team, server).await?.into_iter().filter_map(|pool| Some((pool.owning_request().filter(|holder| holders.contains(holder))?, pool)));
    join_all(held.map(async |(holder, pool)| supplier.delete(&pool, holder).await)).await.into_iter().try_for_each(|closed| closed.map(drop))
}

pub(crate) fn managed<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<&HostedService> {
    if let Hosting::Provider(provider) = &instance.placed.hosting { Some(provider).filter(|provider| provider.size().is_some()) } else { None }
}

fn origin<'named, P>(named: &'named Environment, instance: &Instance<P>) -> &'named Origin {
    let declared = named.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

async fn found(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

pub(crate) async fn survey(servers: &dyn Supplier<Server>, provider: &HostedService, id: Option<&str>, records: &Records) -> Survey<Server> {
    let capacity = capacity(provider);
    servers.survey(records, id.map(|id| Declaration { id, changes: vec![servers::Change::Resize(&capacity)] }).as_slice()).await
}

fn capacity(provider: &HostedService) -> Capacity { Capacity { size: provider.size().map_or_default(ToString::to_string), nodes: None, storage_bytes: None } }

pub(crate) async fn major<Machine>(instance: &Instance<InstancePlacement<Machine>>, named: &Environment, accounts: &Accounts, state: &Snapshot) -> Result<Option<NonZero<u16>>, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let prior = configuration(state, &address)?;
    let Some(provider) = managed(instance) else {
        return prior.is_none().then_some(instance.placed.major).ok_or_else(|| unsupported_by(name, "moving the managed database to a machine requires a data transfer"));
    };
    let retained = state.volumes.get(name).map(|machine| format!("the retained volume on {machine} requires a data transfer before switching to managed hosting"));
    retained.map_or(Ok(()), |reason| Err(unsupported_by(name, reason)))?;
    let stated = match (instance.placed.major, origin(named, instance).id()) {
        (None, Some(id)) => {
            let found = found(&*accounts.database_account(name.as_ref(), provider).await?, &address, id).await?;
            found.observed.version.as_deref().and_then(|version| version.split('.').next()?.parse().ok())
        }
        (major, _) => major,
    };
    Ok(stated.or_else(|| prior.map(|prior| prior.major)))
}

pub(crate) fn is_managed(state: &Snapshot, address: &Address) -> bool { !matches!(configuration(state, address), Ok(None)) }

pub(crate) fn configuration(state: &Snapshot, address: &Address) -> Result<Option<Configuration>, DeploymentError> {
    let request = state.record(address).and_then(|record| record.live().find(|request| request.work.get("provider").is_some()));
    Ok(request.map(|request| serde_path_to_error::deserialize(&request.work)).transpose()?)
}

struct Opened {
    configuration: Configuration,
    account: Arc<dyn Cloud>,
    held: Recorded,
    server: Observation<Server>,
}

impl Opened {
    async fn of(accounts: &Accounts, state: &Snapshot, address: &Address, held: Option<Recorded>) -> Result<Option<Self>, DeploymentError> {
        let Some((configuration, held)) = configuration(state, address)?.zip(held) else { return Ok(None) };
        let account = configuration.account(accounts).await?;
        let server = (&*account as &dyn Supplier<Server>).recorded(&held).await?;
        Ok(server.map(|server| Self { configuration, account, held, server }))
    }

    async fn administer<T>(
        &self,
        address: &Address,
        state: &Snapshot,
        bound: NonZero<usize>,
        work: impl AsyncFnOnce(zirbana_postgres::Server<'_>) -> Result<T, PostgresError>,
    ) -> Result<T, DeploymentError> {
        let access = self.account.connection(&self.server, false).await?;
        let password = state.services.instances.get(&self.configuration.instance).and_then(|held| held.secrets.get(&Generated::Password));
        let endpoints = administered(address, &access, password)?;
        attended(&*self.account, (address, &self.held, &self.server), async || Ok(work(postgres::server(endpoints, bound)).await?)).await
    }
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot, address: &Address, held: Option<Recorded>) -> Result<Option<Observation<Server>>, DeploymentError> {
    Ok(Opened::of(accounts, state, address, held).await?.map(|opened| opened.server))
}

pub(crate) async fn others(address: &Address, known: &BTreeSet<&str>, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
    let Some(opened) = Opened::of(accounts, state, address, state.held(address)?).await? else { return Ok(BTreeSet::new()) };
    opened.administer(address, state, bound, async |server| server.other_databases(known).await).await
}

pub(crate) async fn dispose(instance: &Address, database: &str, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let address = instance.child(Segment::Runtime);
    let opened = Opened::of(accounts, state, &address, state.held(&address)?).await?.ok_or_else(|| refused(&address, "has no recorded server at its provider"))?;
    let pooling = accounts.pooling_account(&opened.configuration.instance, &opened.configuration.provider)?;
    OptionFuture::from(pooling.as_ref().map(|team| close_pools(team, &opened.server.identity.id, [database]))).await.transpose()?;
    opened.administer(&address, state, bound, async |server| server.drop_database(database, &postgres::role_names(database)).await).await
}

pub(crate) async fn remove(accounts: &Accounts, held: &Recorded, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let configuration = configuration(state, address)?.ok_or_else(|| refused(address, "has no recorded database"))?;
    step.remove(&*configuration.account(accounts).await? as &dyn Supplier<Server>, held).await?;
    Ok(Outputs::default())
}

fn endpoint(address: &Address, Endpoint { host, port, .. }: &Endpoint) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refused(address, "has no TCP port at its provider"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(ip)) => Host::Ipv4(ip),
        Ok(IpAddr::V6(ip)) => Host::Ipv6(ip),
        Err(_) => Host::parse(host).map_err(|source| refused(address, format!("has the unusable host {host}: {source}")))?,
    };
    Ok((host, port))
}

fn administered<'access>(address: &Address, access: &'access Connection, recorded: Option<&'access SecretString>) -> Result<Endpoints<'access>, DeploymentError> {
    let login = access.login.as_ref().map(|login| (login.user.as_str(), &login.password)).or_else(|| Some((ADMINISTRATOR, recorded?)));
    let (administrator, password) = login.ok_or_else(|| refused(address, "has no administrator its provider names, and no password of one is recorded"))?;
    Ok(Endpoints {
        host: &access.endpoint.host,
        server: endpoint(address, &access.endpoint)?.1,
        tls: access.authority.as_deref().map_or(connection::Tls::Mode(PgSslMode::Require), |authority| connection::Tls::Verified { authority }),
        administrator,
        superuser: false,
        password,
        database: access.database.as_deref().ok_or_else(|| refused(address, "has no maintenance database its provider names"))?,
        ..
    })
}
