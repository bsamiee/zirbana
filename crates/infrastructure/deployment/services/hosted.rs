use core::{iter, num::NonZero};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::OptionFuture;
use jiff::SignedDuration;
use secrecy::SecretString;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::HostedService;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{names::Name, provider::ProviderScope, provider::neon};
use zirbana_accounts::{Observation, Supplier};
use zirbana_managed_databases::DatabaseService;
use zirbana_managed_databases::servers::{self, AdministratorSource, Capacity, Engine, Login, Route, Server, SourceChange, SuspendTimeout};
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_postgres::connection::Pool;
use zirbana_postgres::installation::OLDEST_MAJOR;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use self::admission::Firewall;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::objects::acquired;
use crate::errors::refused;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::services::postgres::queues;
use crate::services::unserved;
use crate::state::logins::PasswordLogin;
use crate::state::record;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::servers::{HostedDetails, HostedServer, PoolAccess, PublicEndpoint};
use crate::state::{Identities, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod admission;
mod planning;
mod pools;
mod sessions;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Snapshot {
    pub(crate) fn hosted_server(&self, address: &Address) -> Option<&HostedServer> { self.record(address)?.live().find_map(|request| request.work_of::<HostedServer>()) }

    pub(crate) fn is_hosted(&self, server: &Name) -> bool { self.hosted_server(&self.services.address(server).child(Segment::Runtime)).is_some() }

    pub(crate) fn hosted_servers(&self) -> impl Iterator<Item = &HostedServer> { self.records.keys().filter_map(|address| self.hosted_server(address)) }

    pub fn database_endpoint<Machine>(&self, instance: &Instance<Hosting<Machine>>) -> Option<DatabaseEndpoint> {
        let endpoint = self.hosted_endpoint(instance.name())?.clone();
        let pool = match self.outputs::<HostedServer>(&instance.address().child(Segment::Runtime))?.details.pools.as_ref()? {
            PoolAccess::Direct => None,
            PoolAccess::Pooler { host, port } => Some(Pool::PgBouncer { host: host.clone(), port: *port }),
            PoolAccess::Logins(pools) => {
                let record = self.services.instances.get(instance.name())?;
                let named = instance.shares.iter().flat_map(|share| {
                    let logins = iter::chain([share.native_name.as_str()], queues::producers(share).map(|sender| sender.role.as_str()));
                    logins.filter_map(move |login| Some((share.object().to_owned(), [(login.to_owned(), pools.get(&record.login(login)?.user)?.clone())])))
                });
                Some(Pool::Named(grouped(named)))
            }
        };
        Some(DatabaseEndpoint { pool, ..endpoint.into() })
    }
}

impl HostedServer {
    pub(crate) const fn name(&self) -> &Name { &self.instance.0 }

    pub(crate) fn collector<'env>(&self, environment: &'env Environment) -> Option<&'env Id<{ Kind::Machine }>> {
        let served = self.machines(environment).map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let candidates = || environment.hosts().map(|machine| &machine.id);
        candidates().filter(|machine| served.contains(*machine)).min().or_else(|| candidates().next())
    }

    pub(crate) fn is_at(&self, place: &HostedService) -> bool {
        let [own, declared] = [&self.provider, place].map(|service| ProviderScope { credential: None, ..service.provider_scope() });
        own.shares_place(declared)
    }

    async fn service(&self, accounts: &Accounts) -> Result<Arc<dyn DatabaseService>, DeploymentError> { Ok(accounts.database_account(&self.resource, &self.provider).await?) }

    pub(super) fn require_version(&self, address: &Address, server: &Observation<Server>) -> Result<(), DeploymentError> {
        let runs = server.observed.runs(Engine::Postgres) && server.observed.major() == Some(self.major);
        runs.ok_or_else(|| refused(address, format!("does not run PostgreSQL {}. Declare the major it runs, or upgrade it at its provider", self.major)))?;
        (self.major >= OLDEST_MAJOR).ok_or_else(|| refused(address, format!("runs PostgreSQL {}, and {OLDEST_MAJOR} is the first version the engine manages. Upgrade it at its provider", self.major)))
    }
}

// --- [DECLARATIONS]

pub(crate) fn managed<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<&HostedService> { instance.hosting.provider().filter(|provider| provider.terms().size.is_some()) }

pub(crate) fn origin<'run, P>(environment: &'run Environment, instance: &Instance<P>) -> &'run Origin {
    let declared = instance.declared.as_ref().and_then(|id| environment.instances.find(id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

fn capacity(provider: &HostedService) -> Capacity {
    let suspend_timeout = if let HostedService::NeonPostgres(server) = provider { server.suspend_timeout } else { None };
    let suspend_timeout = suspend_timeout.map(|timeout| match timeout {
        neon::SuspendTimeout::Never => SuspendTimeout::Never,
        neon::SuspendTimeout::After(idle) => SuspendTimeout::After(SignedDuration::from_secs(idle.seconds())),
    });
    Capacity { size: provider.terms().size.map_or_default(Cow::into_owned), suspend_timeout, .. }
}

pub(crate) fn unsupported<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.hosting {
        Hosting::Machines { .. } => None,
        Hosting::Unserved(engine) => Some(unserved(instance, *engine)),
        Hosting::Provider { offering, .. } if offering.terms().size.is_some() => instance
            .shares
            .iter()
            .find(|share| share.structure().is_some())
            .and_then(|share| refused(format!("cannot apply the schema files declared for {} on managed PostgreSQL. Leave out `structure`, or serve it from a machine", share.owner))),
        Hosting::Provider { offering, .. } => refused(format!("needs {offering}, which no deployment can order. Leave it out of `hosted`, and a machine serves {}", instance.category)),
    }
}

impl Operator<'_> {
    pub(crate) async fn postgres_major<Machine>(&self, instance: &Instance<Hosting<Machine>>, state: &Snapshot) -> Result<Option<NonZero<u16>>, DeploymentError> {
        let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
        let prior = state.hosted_server(&address);
        let Some(provider) = managed(instance) else {
            return prior.is_none().then_some(instance.hosting.major()).ok_or_else(|| DeploymentError::refused(name, "moving the managed database to a machine requires a data transfer"));
        };
        let retained =
            state.service_volumes(name).find_map(VolumeEntry::machine).map(|machine| format!("the retained volume on {machine} requires a data transfer before switching to managed hosting"));
        retained.map_or(Ok(()), |reason| Err(DeploymentError::refused(name, reason)))?;
        match (instance.hosting.major().or_else(|| prior.map(|prior| prior.major)), origin(self.environment, instance).id()) {
            (None, Some(id)) => Ok(find(&*self.accounts.database_account(name.as_ref(), provider).await?, &address, id).await?.observed.major()),
            (major, _) => Ok(major),
        }
    }
}

// --- [DISCOVERY]

async fn find(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(zirbana_accounts::Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

// --- [ORDERS]

impl Claimed<'_> {
    pub(crate) async fn acquire_hosted_server(
        &self,
        connectivity: Option<&Connectivity<'_>>,
        state: &Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let configuration = step.work::<HostedServer>()?;
        let service = configuration.service(&self.accounts).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let (size, version) = (capacity(&configuration.provider), configuration.major.to_string());
        let identities = Identities::of(state, step);
        let firewall = configuration.firewall(servers.capabilities(), self, connectivity, identities).await?;
        let awaited = firewall.as_ref().and_then(|firewall| firewall.awaited.first());
        awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
        let sources = firewall.as_ref().map(|firewall| &firewall.sources);
        let create = async |ordering: &mut Step<'_, Infrastructure, DeploymentError>| {
            let login = (servers.capabilities().administrator == AdministratorSource::Caller).then(|| self.draw_administrator(configuration.name()));
            let login = OptionFuture::from(login).await.transpose()?;
            Ok(ordering.create(servers, configuration.request(&size, &version, login.as_ref(), sources)).await?)
        };
        let change = servers::Change { capacity: Some(&size), sources: sources.map(SourceChange::Replace), .. };
        let (object, server) = state.obtain(servers, &configuration.origin, step, create, |_| Ok(Some(change))).await?;
        let endpoint = match server.observed.endpoint(Route::Public) {
            Some(endpoint) => Some(PublicEndpoint { host: endpoint.host.clone(), port: endpoint.port, tls: tls(service.trust(&server).await?) }),
            None => None,
        };
        let pools = step.record.outputs_of::<HostedServer>().filter(|earlier| earlier.object == object).and_then(|earlier| earlier.details.pools.clone());
        let (sources, machines) = firewall.map_or_default(|Firewall { sources, machines, .. }| (Some(sources), machines));
        Ok(acquired::<HostedServer, _>(step, object, &configuration.origin, HostedDetails { sources, machines, endpoint, pools }))
    }

    async fn draw_administrator(&self, instance: &Name) -> Result<Login, DeploymentError> {
        let drawing = self.claim.update(|state| state.services.instances.entry(instance.clone().into()).or_default().initialize(&record::Engine::Postgres(None)));
        drawing.await?;
        let state = self.state();
        let PasswordLogin { user, password } = state.services.stored(instance)?.administrator()?;
        Ok(Login { user: user.clone(), password: SecretString::clone(password) })
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use planning::Change;
pub(crate) use pools::Pools;
pub(crate) use sessions::{HostedClient, tls};
