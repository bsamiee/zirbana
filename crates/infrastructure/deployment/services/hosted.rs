use core::{iter, mem, num::NonZero};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::OptionFuture;
use jiff::SignedDuration;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::HostedService;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{names::Name, provider::neon};
use zirbana_accounts::{Declaration, Lookup, ObjectReference, Observation, Records, Supplier, Survey};
use zirbana_managed_databases::servers::{self, Access, AdministratorSource, Capacity, Engine, Login, Route, Server, SourceChange, SuspendTimeout};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, ShareKind};
use zirbana_postgres::connection::Pool;
use zirbana_postgres::installation::{ADMINISTRATOR, OLDEST_MAJOR};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use self::admission::{Firewall, egress};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::providers::{Databases, Place};
use crate::errors::{refused, unsupported_by};
use crate::machines::connections::Connections;
use crate::network::connectivity::Connectivity;
use crate::services::postgres::queues;
use crate::services::unserved;
use crate::state::record::{CredentialRequest, draw_secrets};
use crate::state::volumes::VolumeEntry;
use crate::state::work::servers::{HostedDetails, HostedServer, PoolAccess, PublicEndpoint};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied};
use crate::state::{Claim, Identities, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod admission;
mod arrivals;
mod databases;
mod planning;
mod sessions;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Snapshot {
    pub(crate) fn hosted_server(&self, address: &Address) -> Option<&HostedServer> { self.record(address)?.live().find_map(|request| HostedServer::work(&request.work)) }

    pub(crate) fn is_hosted(&self, server: &Name) -> bool { self.hosted_server(&self.services.address(server).child(Segment::Runtime)).is_some() }

    fn hosted_servers(&self) -> impl Iterator<Item = &HostedServer> { self.records.keys().filter_map(|address| self.hosted_server(address)) }

    pub fn database_endpoint<Machine>(&self, instance: &Instance<Hosting<Machine>>) -> Option<DatabaseEndpoint> {
        let HostedDetails { endpoint, pools, .. } = &self.outputs::<HostedServer>(&instance.address().child(Segment::Runtime))?.details;
        let PublicEndpoint { host, port, tls } = endpoint.clone()?;
        let pool = match pools.as_ref()? {
            PoolAccess::Direct => None,
            PoolAccess::Pooler { host, port } => Some(Pool::PgBouncer { host: host.clone(), port: *port }),
            PoolAccess::Logins(pools) => {
                let record = self.services.instances.get(instance.name())?;
                let named = instance.shares.iter().flat_map(|share| {
                    let logins = iter::chain([share.native_name.as_str()], queues::producers(share).map(|sender| sender.role.as_str()));
                    logins.filter_map(move |login| {
                        let (user, _) = record.login(login)?;
                        Some((share.object().to_owned(), [(login.to_owned(), pools.get(user)?.clone())]))
                    })
                });
                Some(Pool::Named(grouped(named)))
            }
        };
        Some(DatabaseEndpoint { host, port, tls, pool })
    }
}

impl HostedServer {
    pub(crate) const fn name(&self) -> &Name { &self.instance.0 }

    pub(crate) fn collector<'env>(&self, environment: &'env Environment) -> Option<&'env Id<{ Kind::Machine }>> {
        let served = self.machines(environment).map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let candidates = || crate::observation::monitoring::machines(environment);
        candidates().filter(|machine| served.contains(*machine)).min().or_else(|| candidates().next())
    }

    pub(crate) fn is_at(&self, place: &HostedService) -> bool {
        match (&self.provider, place) {
            (HostedService::NeonPostgres(own), HostedService::NeonPostgres(declared)) =>
                own.region == declared.region && own.organization.as_ref().zip(declared.organization.as_ref()).is_none_or(|(own, declared)| own == declared),
            (own, declared) => Place::from(own) == Place::from(declared),
        }
    }

    pub(crate) async fn account(&self, accounts: &Accounts) -> Result<Arc<dyn Databases>, DeploymentError> { Ok(accounts.database_account(&self.resource, &self.provider).await?) }

    fn require_version(&self, address: &Address, server: &Observation<Server>) -> Result<(), DeploymentError> {
        let runs = server.observed.runs(Engine::Postgres) && server.observed.major() == Some(self.major);
        runs.ok_or_else(|| refused(address, format!("does not run PostgreSQL {}. Declare the major it runs, or upgrade it at its provider", self.major)))?;
        (self.major >= OLDEST_MAJOR).ok_or_else(|| refused(address, format!("runs PostgreSQL {}, and {OLDEST_MAJOR} is the first version the engine manages. Upgrade it at its provider", self.major)))
    }
}

// --- [DECLARATIONS]

pub(crate) fn managed<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<&HostedService> { instance.hosting.provider().filter(|provider| provider.terms().size.is_some()) }

fn origin<'named, P>(named: &'named Environment, instance: &Instance<P>) -> &'named Origin {
    let declared = named.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

fn capacity(provider: &HostedService) -> Capacity {
    let suspend_timeout = if let HostedService::NeonPostgres(server) = provider { server.suspend_timeout } else { None };
    let suspend_timeout = suspend_timeout.map(|timeout| match timeout {
        neon::SuspendTimeout::Never => SuspendTimeout::Never,
        neon::SuspendTimeout::After(idle) => SuspendTimeout::After(SignedDuration::from_secs(idle.seconds())),
    });
    Capacity { size: provider.terms().size.map_or_default(Cow::into_owned), nodes: None, storage_bytes: None, suspend_timeout }
}

pub(crate) fn unsupported<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.hosting {
        Hosting::Machines { .. } => None,
        Hosting::Unserved(engine) => Some(unserved(instance, *engine)),
        Hosting::Provider { offering, .. } if offering.terms().size.is_some() => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure: None, .. } => None,
            _ => refused(format!("cannot apply the schema files declared for {} on managed PostgreSQL. Leave out `structure`, or serve it from a machine", share.owner)),
        }),
        Hosting::Provider { offering, .. } => refused(format!("needs {offering}, which no deployment can order. Leave it out of `hosted`, and a machine serves {}", instance.category)),
    }
}

pub(crate) async fn major<Machine>(instance: &Instance<Hosting<Machine>>, named: &Environment, accounts: &Accounts, state: &Snapshot) -> Result<Option<NonZero<u16>>, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let prior = state.hosted_server(&address);
    let Some(provider) = managed(instance) else {
        return prior.is_none().then_some(instance.hosting.major()).ok_or_else(|| unsupported_by(name, "moving the managed database to a machine requires a data transfer"));
    };
    let retained = state.service_volumes(name).find_map(VolumeEntry::machine).map(|machine| format!("the retained volume on {machine} requires a data transfer before switching to managed hosting"));
    retained.map_or(Ok(()), |reason| Err(unsupported_by(name, reason)))?;
    match (instance.hosting.major().or_else(|| prior.map(|prior| prior.major)), origin(named, instance).id()) {
        (None, Some(id)) => Ok(find(&*accounts.database_account(name.as_ref(), provider).await?, &address, id).await?.observed.major()),
        (major, _) => Ok(major),
    }
}

// --- [DISCOVERY]

async fn find(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

pub(crate) async fn survey(servers: &dyn Supplier<Server>, provider: &HostedService, id: Option<&str>, records: &Records) -> Survey<Server> {
    let capacity = capacity(provider);
    servers.survey(records, id.map(|id| Declaration::new(id, [servers::Change { capacity: Some(&capacity), .. }])).as_slice()).await
}

// --- [ORDERS]

pub(crate) async fn acquire(
    (connections, connectivity): (&Connections<'_>, Option<&Connectivity<'_>>),
    claim: &Claim,
    state: &Snapshot,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let Connections { environment, operator, .. } = *connections;
    let address = &step.change.address;
    let configuration = HostedServer::work(&step.request.work).cloned().ok_or_else(|| refused(address, "orders no database server"))?;
    let account = configuration.account(operator.supplier_accounts().await?).await?;
    let (servers, access) = (&*account as &dyn Supplier<Server>, &*account as &dyn Access);
    let terms = (capacity(&configuration.provider), configuration.major.to_string());
    let identities = Identities::of(state, step);
    let firewall = configuration.firewall(servers.capabilities(), environment, identities, async |machine| egress(connections, connectivity, machine, identities).await).await?;
    let awaited = firewall.as_ref().and_then(|firewall| firewall.awaited.first());
    awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
    let sources = firewall.as_ref().map(|firewall| &firewall.sources);
    let create = async |ordering: &mut Step<'_, Infrastructure, DeploymentError>| {
        let login = (servers.capabilities().administrator == AdministratorSource::Caller).then(|| draw_administrator(claim, configuration.name()));
        let login = OptionFuture::from(login).await.transpose()?;
        Ok(ordering.create(servers, configuration.request(&terms, login.as_ref(), sources)).await?)
    };
    let (object, found) = state.obtain(servers, &configuration.origin, step, create).await?;
    let server = match object.owner {
        Some(_) => step.change(servers, &object, servers::Change { capacity: Some(&terms.0), sources: sources.map(SourceChange::Replace), .. }, None).await?,
        None => found,
    };
    let endpoint = match server.observed.endpoint(Route::Public) {
        Some(endpoint) => Some(PublicEndpoint { host: endpoint.host.clone(), port: endpoint.port, tls: tls(access.trust(&server).await?) }),
        None => None,
    };
    let earlier = step.outputs_of::<HostedServer>();
    let pools = earlier.filter(|earlier| earlier.object == object).and_then(|earlier| earlier.details.pools.clone());
    let (sources, machines) = firewall.map_or_default(|Firewall { sources, machines, .. }| (Some(sources), machines));
    let supplied = Supplied::new(earlier, object, &configuration.origin, HostedDetails { sources, machines, endpoint, pools });
    Ok(HostedServer::complete(supplied, ()))
}

async fn draw_administrator(claim: &Claim, instance: &Name) -> Result<Login, DeploymentError> {
    let wanted = [CredentialRequest { instance: instance.clone(), volume: None, secrets: &[Generated::Password] }];
    let drawing = claim.update(|state| {
        state.services = draw_secrets(mem::take(&mut state.services), &wanted, &BTreeSet::new(), UnwrapErr(SysRng))?;
        Ok::<_, DeploymentError>(())
    });
    drawing.await?;
    Ok(Login { user: ADMINISTRATOR.to_owned(), password: claim.state().services.stored(instance)?.secret(Generated::Password)?.clone() })
}

pub(crate) async fn remove(accounts: &Accounts, object: &ObjectReference, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let configuration = state.hosted_server(address).ok_or_else(|| refused(address, "has no recorded database"))?;
    step.remove(&*configuration.account(accounts).await? as &dyn Supplier<Server>, object).await?;
    Ok(Outputs::default())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use arrivals::{Arrival, admit_borrowers, dismiss, readmit};
pub(crate) use databases::{Shared, discard, others, share, unclaimed};
pub(crate) use planning::Change;
pub(crate) use sessions::{Opened, tls};
