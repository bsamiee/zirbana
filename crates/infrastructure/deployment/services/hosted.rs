use core::{future::ready, iter, num::NonZero, pin::pin};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::TryStreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use secrecy::SecretString;
use serde::Serialize;
use sha2::{Digest, Sha256};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::provider::{ProviderScope, neon};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana_accounts::{ObjectReference, Observation, Supplier};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_managed_databases::DatabaseService;
use zirbana_managed_databases::servers::{self, AdministratorSource, Capacity, Endpoint, Engine, Login, Point, Route, Server, Source, SourceChange, SuspendTimeout};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_postgres::connection::Pool;
use zirbana_postgres::installation::{ADMINISTRATOR, OLDEST_MAJOR};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_reachability::paths::{Transport, Trust};

use self::admission::{Firewall, consumers};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::objects::acquired;
use crate::changes::observation::{Field, Reading, ResourceObservation};
use crate::errors::refused;
use crate::network::connectivity::Connectivity;
use crate::notes;
use crate::operator::{Claimed, Operator};
use crate::services::unserved;
use crate::state::copies::Original;
use crate::state::logins::PasswordLogin;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::branches::ServerBranch;
use crate::state::work::observed::Observed;
use crate::state::work::servers::{HostedDetails, HostedServer};
use crate::state::{Identities, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod admission;
mod sessions;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub(crate) configuration: HostedServer,
    pub(crate) object: Option<ObjectReference>,
    server: Option<Observation<Server>>,
    firewall: Option<Firewall>,
    #[serde(skip)]
    endpoint: Option<DatabaseEndpoint>,
    differs: BTreeSet<Part>,
    refusal: Option<zirbana_accounts::Refusal>,
    is_unfinished: bool,
}

impl Change {
    pub(crate) async fn observe(operator: &Operator<'_>, original: Option<Original<'_>>, connectivity: &Connectivity<'_>, instance: &Instance<Hosting>) -> Result<Self, DeploymentError> {
        let state = connectivity.state;
        let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
        let branch = match (state.hosted_server(&address), original) {
            (Some(recorded), _) => recorded.branch.clone(),
            (None, Some(original)) => Box::pin(original.branch(operator, instance)).await?.map(Box::new),
            (None, None) => None,
        };
        let configuration = HostedServer::declared(operator, connectivity.placement, instance, state, branch)?;
        let origin = &configuration.origin;
        let service = configuration.service(&operator.accounts).await?;
        let has_password = state.services.instances.get(name).is_some_and(|instance| instance.administrator.is_some());
        (service.capabilities().administrator != AdministratorSource::Caller || origin.id().is_none() || has_password).ok_or_else(|| {
            DeploymentError::refused(name, "its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`")
        })?;

        let is_unfinished = state.open(&address).is_some();
        let object = state.acquired(&address, origin, Some(service.provider()))?;
        let server = match (&object, origin.id()) {
            (Some(object), _) => service.recorded(object).await?,
            (None, Some(id)) if !is_unfinished => Some(find(&*service, &address, id).await?),
            (None, _) => None,
        };
        let is_lost = object.is_some() && server.is_none();
        let firewall = OptionFuture::from((!is_lost).then(|| configuration.firewall(service.capabilities(), operator, Some(connectivity), state.into()))).await.transpose()?.flatten();
        if object.is_none() && server.is_none() && !is_unfinished {
            configuration.review_order(&*service, operator, instance, firewall.as_ref()).await?;
        }

        let recorded = state.outputs::<HostedServer>(&address).map(|outputs| &outputs.details);
        let reached = server.as_ref().zip(recorded).filter(|(server, _)| server.observed.endpoint(Route::Public).is_some()).map(async |(server, recorded)| {
            let former = || recorded.endpoint.as_ref().map_or(Transport::Tls(Trust::Unverified), |former| former.tls.clone());
            public_endpoint(server, service.trust(server).await.map_or_else(|_| former(), Transport::Tls))
        });
        let endpoint = OptionFuture::from(reached).await.flatten();
        let sources = firewall.as_ref().and_then(Firewall::settled).map(SourceChange::Replace);
        let change = servers::Change { capacity: Some(capacity(&configuration.provider)), sources, ..servers::Change::<SourceChange<'_>>::default() };
        let compared = server.as_ref().map(|server| {
            let lacking = change.lacking(Some(&server.observed));
            let lacking = iter::chain(lacking.sources.map(|_| Part::Sources), lacking.capacity.map(|_| Part::Capacity));
            let is_listed = recorded.is_none_or(|recorded| firewall.as_ref().is_none_or(|firewall| firewall.machines == recorded.machines));
            let is_moved = recorded.is_some_and(|recorded| recorded.endpoint != endpoint);
            let is_unsettled = firewall.is_some() && sources.is_none() || !is_listed;
            let differs = lacking.chain(is_unsettled.then_some(Part::Sources)).chain(is_moved.then_some(Part::Endpoint)).collect();
            (differs, service.compare(server, &change).refusal)
        });
        let (differs, refusal) = compared.unwrap_or_default();
        Ok(Self { configuration, object, server, firewall, endpoint, differs, refusal, is_unfinished })
    }

    pub(crate) fn address(&self) -> Address { self.configuration.address() }

    pub(crate) const fn is_due(&self) -> bool {
        match (&self.object, &self.server) {
            (Some(_), Some(_)) => self.is_unfinished || !self.differs.is_empty(),
            (None, _) | (_, None) => !matches!(self.configuration.origin, Origin::Existing(_)),
        }
    }

    pub(crate) fn observation(&self, state: &Snapshot) -> ResourceObservation {
        let Some(server) = &self.server else { return ResourceObservation { fields: self.fields(state), ..ResourceObservation::absent(self.object.as_ref(), None) } };
        let recorded = self.object.as_ref().filter(|_| !self.differs.is_empty());
        let effects = if self.differs.contains(&Part::Capacity) { (Interruption::Connections, DataEffect::Retained) } else { (Interruption::None, DataEffect::None) };
        ResourceObservation {
            state: self.differs.iter().map(|part| <&str>::from(part).to_owned()).collect::<BTreeSet<_>>().into(),
            effects: recorded.map(|_| effects),
            fields: self.fields(state),
            observed: recorded.filter(|_| self.differs.contains(&Part::Sources)).map(|_| Observed::HostedServer { sources: server.observed.sources.clone() }),
            ..
        }
    }

    pub(crate) fn supported(&self) -> Result<(), DeploymentError> {
        let (configuration, address) = (&self.configuration, self.address());
        let Some(server) = &self.server else {
            let remedy = "Once the instance is out of the definition, `destroy` drops its record, and declaring it again orders another server";
            return self.object.as_ref().map_or(Ok(()), |object| Err(refused(&address, format!("{} is gone at its supplier. {remedy}", object.identity.id))));
        };
        configuration.require_version(&address, server)?;
        let obstacle = match &configuration.origin {
            _ if self.is_unfinished => None,
            _ if let Some(failure) = server.failure() => Some(format!("cannot be changed, as {failure}")),
            Origin::Existing(_) if self.differs.contains(&Part::Capacity) =>
                Some(format!("does not have the declared size {}, and `existing` never changes it. `adopt` takes it over", capacity(&configuration.provider))),
            Origin::Existing(_) => (!configuration.ranges().all(|range| server.observed.admits(range)))
                .then(|| "shuts out a range in its `admits`, and `existing` never changes that. Admit it at the supplier, or take the server over with `adopt`".to_owned()),
            Origin::Create | Origin::Adopt { .. } => self.refusal.map(|refusal| format!("cannot be changed, as {refusal}")),
        };
        obstacle.map_or(Ok(()), |reason| Err(refused(&address, reason)))
    }

    pub(crate) fn admissions(&self) -> impl Iterator<Item = notes::Admission> {
        let former = self.server.as_ref().and_then(|server| server.observed.sources.as_ref());
        let listed = self.firewall.as_ref().filter(|_| self.server.is_none() || self.differs.contains(&Part::Sources)).map(|Firewall { sources, awaited, .. }| {
            let removed = former.into_iter().flat_map(|former| former.difference(sources)).cloned().collect();
            notes::Admission::Listed { sources: sources.clone(), awaited: awaited.clone(), removed, adopts: self.server.is_some() && self.object.is_none() }
        });
        let is_ordered = self.object.is_none() && self.server.is_none() && self.configuration.origin == Origin::Create;
        let joins_default_group = is_ordered && self.firewall.is_none() && self.configuration.branch.is_none();
        let is_open = self.firewall.as_ref().map(|firewall| &firewall.sources).or(former).is_some_and(|sources| sources.contains(&Source::EVERYONE));
        iter::chain(listed.or_else(|| joins_default_group.then_some(notes::Admission::DefaultSecurityGroup)), is_open.then_some(notes::Admission::Everyone))
    }

    fn fields(&self, state: &Snapshot) -> Vec<Field> {
        let (address, object, server) = (&self.address(), self.object.as_ref(), self.server.as_ref());
        let recorded = state.work_of::<HostedServer>(address);
        let details = state.outputs::<HostedServer>(address).map(|outputs| &outputs.details);
        let (admitted, reached) = (details.and_then(|details| details.sources.as_ref()), details.and_then(|details| details.endpoint.as_ref()));
        let observed = server.map(|server| &server.observed);
        let [desired, before] = [Some(&self.configuration), recorded].map(|configuration| configuration.map(|configuration| capacity(&configuration.provider)));
        let capacities = [desired.as_ref(), before.as_ref(), observed.and_then(|server| server.capacity.as_ref())];
        let sizes = capacities.map(|capacity| capacity.map(|capacity| capacity.size.to_ascii_lowercase()).filter(|size| !size.is_empty()));
        let endpoints = [reached, self.endpoint.as_ref()];
        let [former_socket, socket] = endpoints.map(|endpoint| endpoint.map(|DatabaseEndpoint { host, port, .. }| format!("{host}:{port}")));
        let authority = |tls: &Transport| tls.authority().map(|certificates| hex::encode(Sha256::digest(certificates.as_bytes())));
        let [former_authority, authority] = endpoints.map(|endpoint| Reading::known(endpoint.map(|endpoint| authority(&endpoint.tls))));
        let fields = [
            Field::compared("resource", [Reading::known(Some(true)), Reading::known(object.map(|_| true)), Reading::present(server.map(|_| true))]),
            Field::of("engine", Engine::Postgres, recorded.map(|_| Engine::Postgres), observed.map(|server| &server.engine)),
            Field::of("major", self.configuration.major, recorded.map(|recorded| recorded.major), observed.and_then(Server::major)),
            Field::compared("capacity.size", sizes.map(Reading::known)),
            Field::compared("capacity.suspendTimeout", capacities.map(|capacity| Reading::known(capacity.and_then(|capacity| capacity.suspend_timeout)))),
            Field::of("admits", self.firewall.as_ref().and_then(Firewall::settled), admitted, observed.and_then(|server| server.sources.as_ref())),
            Field::of("ready", true, recorded.map(|_| true), server.map(Observation::is_ready)),
            Field::of("endpoint", (), former_socket, socket),
            Field::compared("endpoint.authority", [Reading::Unknown, former_authority, authority]),
            Field::of("identity", (), object.map(|object| &object.identity), server.map(|server| &server.identity)),
        ];
        fields.into_iter().flatten().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, strum::IntoStaticStr, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Part {
    #[strum(serialize = "admits")]
    Sources,
    #[strum(serialize = "capacity.size")]
    Capacity,
    #[strum(serialize = "endpoint")]
    Endpoint,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Snapshot {
    pub fn database_endpoint<Machine>(&self, instance: &Instance<Hosting<Machine>>) -> Option<DatabaseEndpoint> {
        let HostedDetails { endpoint, pools, .. } = &self.outputs::<HostedServer>(&instance.address().child(Segment::Runtime))?.details;
        let (endpoint, pools, record) = (endpoint.clone()?, pools.as_ref()?, self.services.instances.get(instance.name())?);
        let logins = instance.shares.iter().flat_map(|share| share.logins().map(move |(_, login)| (share.object(), login)));
        let named = logins.filter_map(|(object, login)| Some((object.to_owned(), [(login.to_string(), pools.get(&record.login(&login)?.user)?.clone())])));
        let pool = endpoint.pool.or_else(|| (!pools.is_empty()).then(|| Pool::Named(grouped(named))));
        Some(DatabaseEndpoint { pool, ..endpoint })
    }

    pub(crate) fn hosted_server(&self, address: &Address) -> Option<&HostedServer> { self.record(address)?.live().find_map(|request| request.work_of::<HostedServer>()) }
    pub(crate) fn is_hosted(&self, server: &Name) -> bool { self.hosted_server(&self.services.address(server).child(Segment::Runtime)).is_some() }
    pub(crate) fn hosted_servers(&self) -> impl Iterator<Item = &HostedServer> { self.records.keys().filter_map(|address| self.hosted_server(address)) }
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

    pub(super) fn require_version(&self, address: &Address, server: &Observation<Server>) -> Result<(), DeploymentError> {
        let runs = server.observed.runs(Engine::Postgres) && server.observed.major() == Some(self.major);
        runs.ok_or_else(|| refused(address, format!("does not run PostgreSQL {}. Declare the major it runs, or upgrade it at its provider", self.major)))?;
        (self.major >= OLDEST_MAJOR).ok_or_else(|| refused(address, format!("runs PostgreSQL {}, and {OLDEST_MAJOR} is the first version the engine manages. Upgrade it at its provider", self.major)))
    }

    async fn service(&self, accounts: &Accounts) -> Result<Arc<dyn DatabaseService>, DeploymentError> { accounts.database_account(&self.provider).await }
}

// --- [DECLARATIONS]

pub(crate) fn managed<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<&HostedService> { instance.hosting.provider().filter(|provider| provider.terms().size.is_some()) }

pub(crate) fn origin<'run, P>(environment: &'run Environment, instance: &Instance<P>) -> &'run Origin {
    let declared = instance.declared.as_ref().and_then(|id| environment.instances.find(id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

pub(crate) fn unsupported<Machine>(instance: &Instance<Hosting<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.hosting {
        Hosting::Machines { .. } => None,
        Hosting::Unserved(engine) => Some(unserved(instance.address(), *engine, instance.category)),
        Hosting::Provider { offering, .. } if offering.terms().size.is_none() =>
            refused(format!("needs {offering}, which no deployment can order. Leave it out of `hosted`, and a machine serves {}", instance.category)),
        Hosting::Provider { .. } => {
            let declared = instance.shares.iter().find(|share| share.structure().is_some())?;
            refused(format!("cannot apply the schema files declared for {} on managed PostgreSQL. Leave out `structure`, or serve it from a machine", declared.owner))
        }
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
            (None, Some(id)) => Ok(find(&*self.accounts.database_account(provider).await?, &address, id).await?.observed.major()),
            (major, _) => Ok(major),
        }
    }
}

async fn find(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(zirbana_accounts::Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

// --- [ORDERS]

impl HostedServer {
    fn request<'order>(&'order self, capacity: &'order Capacity, version: &'order str, administrator: Option<&'order Login>, sources: Option<&'order BTreeSet<Source>>) -> servers::Request<'order> {
        let empty = servers::Origin::Empty { engine: Engine::Postgres, version: Some(version), administrator };
        let origin = self.branch.as_ref().map_or(empty, |branch| servers::Origin::Restored { server: &branch.archive.identity.id, point: &Point::Latest });
        servers::Request { name: &self.resource, origin, capacity, network: None, sources, expires_at: self.branch.as_ref().map(|branch| branch.expires) }
    }

    fn declared(operator: &Operator<'_>, placement: &Placement, instance: &Instance<Hosting>, state: &Snapshot, branch: Option<Box<ServerBranch>>) -> Result<Self, DeploymentError> {
        let (name, backend, environment) = (instance.name(), &operator.document.backend, operator.environment);
        let refuse = |reason: &str| DeploymentError::refused(name, reason);
        let (provider, origin) = (managed(instance).ok_or_else(|| refuse("names no managed PostgreSQL"))?, origin(environment, instance));
        let resource = format!("db-{}", hex::encode(&Sha256::digest(format!("{backend}/{}/{name}", environment.id.name()).as_bytes()).0[..12]));
        let provider = branch.as_ref().map_or_else(|| provider.clone(), |branch| branch.serving(provider));
        let major = branch.as_ref().map(|branch| branch.major).or_else(|| instance.hosting.major()).ok_or_else(|| refuse("no supported PostgreSQL major was resolved"))?;
        let messaging = instance.shares.iter().filter(|share| share.kind.messages().next().is_some());
        messaging.clone().next().filter(|_| major < Schema::OLDEST_MAJOR).map_or(Ok(()), |share| {
            let oldest = Schema::OLDEST_MAJOR;
            let needed = format!("{} keeps queues or streams there, which need PostgreSQL {oldest} or later, and this server has {major}", share.owner);
            Err(refuse(&format!("{needed}. State `major: {oldest}` for a new server where its supplier offers that, or serve it from a machine")))
        })?;
        let unrelayed = messaging.map(|share| &share.owner).find(|owner| placement.relays.get(*owner).is_some_and(BTreeSet::is_empty));
        unrelayed.map_or(Ok(()), |owner| {
            let reason = format!("no machine runs a process of the app of {owner}, and no controller is there to relay its queues and streams");
            Err(refuse(&format!("{reason}. Set one up with `controller install`, place a process of that app on a machine, or serve the database from one")))
        })?;
        let is_moved = state.hosted_server(&instance.address().child(Segment::Runtime)).is_some_and(|prior| !prior.is_at(&provider));
        (!is_moved).ok_or_else(|| refuse("moving a managed database to another supplier, account or region requires a data transfer"))?;
        let is_admitting = provider.terms().admits.is_some() && !matches!(origin, Origin::Existing(_));
        let consumers = if is_admitting { consumers(operator, placement, instance, state)? } else { BTreeSet::new() };
        let served = Self { instance: name.clone().into(), resource, provider, major, consumers, origin: origin.clone(), branch };
        let collector = served.collector(environment).filter(|_| is_admitting).cloned().map(ComputeTarget::from);
        Ok(Self { consumers: served.consumers.into_iter().chain(collector).collect(), ..served })
    }

    async fn review_order(&self, servers: &dyn Supplier<Server>, operator: &Operator<'_>, instance: &Instance<Hosting>, firewall: Option<&Firewall>) -> Result<(), DeploymentError> {
        let administrator = (servers.capabilities().administrator == AdministratorSource::Caller).then(|| Login { user: ADMINISTRATOR.to_owned(), password: SecretString::default() });
        let (size, version, unsettled) = (capacity(&self.provider), self.major.to_string(), BTreeSet::from([Source::EVERYONE]));
        let sources = firewall.map(|firewall| firewall.settled().unwrap_or(&unsettled));
        servers.review(&self.request(&size, &version, administrator.as_ref(), sources))?;
        let address = instance.address().child(Segment::Runtime);
        let mut namesakes = pin!(servers.discover().try_filter(|server| ready(server.name.as_ref() == Some(&self.resource))));
        if let Some(Observation { identity, .. }) = namesakes.try_next().await? {
            let remedy = match servers.capabilities().administrator {
                AdministratorSource::Caller => "Delete that server there, or give the instance another name",
                AdministratorSource::SecretStore | AdministratorSource::Supplier => "Take it over with its ID in `adopt`, delete it there, or give the instance another name",
            };
            let (supplier, resource) = (servers.provider(), &self.resource);
            let reason = format!("cannot be ordered. {supplier} already has a server named `{resource}` with the ID `{}`, and no record says who ordered it. {remedy}", identity.id);
            return Err(refused(&address, reason));
        }
        let needed = instance.shares.iter().filter_map(|share| Some((share, &share.kind.try_as_database_ref()?.extensions)));
        let needed = needed.flat_map(|(share, extensions)| extensions.iter().map(move |extension| (&share.owner, extension.name()))).collect_vec();
        let offer = OptionFuture::from(needed.first().map(async |_| operator.accounts.database_offer(&self.provider, Some(self.major), Timestamp::now()).await)).await.transpose()?.flatten();
        let listed = offer.and_then(|offer| offer.extensions);
        let missing = needed.into_iter().find(|(_, extension)| listed.as_ref().is_none_or(|listed| !listed.contains(*extension)));
        let reason = listed.as_ref().map_or("publishes no list of its extensions", |_| "does not list it");
        missing.map_or(Ok(()), |(owner, extension)| {
            let needed = format!("{owner} needs PostgreSQL {} with `{extension}`, and {} {reason}", self.major, servers.provider());
            Err(DeploymentError::refused(instance.name(), format!("{needed}. Order the server without it first, and declare it once the server runs and tells what it has")))
        })
    }
}

impl Claimed<'_> {
    pub(crate) async fn acquire_hosted_server(
        &self,
        connectivity: Option<&Connectivity<'_>>,
        state: &Snapshot,
        step: &mut Step<'_, Infrastructure>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let configuration = step.work::<HostedServer>()?;
        let service = configuration.service(&self.accounts).await?;
        let (size, version) = (capacity(&configuration.provider), configuration.major.to_string());
        let identities = Identities::of(state, step);
        let firewall = configuration.firewall(service.capabilities(), self, connectivity, identities).await?;
        let awaited = firewall.as_ref().and_then(|firewall| firewall.awaited.first());
        awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
        let sources = firewall.as_ref().map(|firewall| &firewall.sources);
        let create = async |ordering: &mut Step<'_, Infrastructure>| {
            let login = (service.capabilities().administrator == AdministratorSource::Caller).then(|| self.draw_administrator(configuration.name()));
            let login = OptionFuture::from(login).await.transpose()?;
            ordering.create(&**service, configuration.request(&size, &version, login.as_ref(), sources)).await
        };
        let change = servers::Change { capacity: Some(size.clone()), sources: sources.map(SourceChange::Replace), ..servers::Change::<SourceChange<'_>>::default() };
        let (object, server) = state.obtain(&**service, &configuration.origin, step, create, |_| Ok(Some(change))).await?;
        let trust = OptionFuture::from(server.observed.endpoint(Route::Public).map(|_| service.trust(&server))).await.transpose()?;
        let endpoint = trust.and_then(|trust| public_endpoint(&server, Transport::Tls(trust)));
        let pools = step.record.outputs_of::<HostedServer>().filter(|earlier| earlier.object == object).and_then(|earlier| earlier.details.pools.clone());
        let (sources, machines) = firewall.map_or_default(|Firewall { sources, machines, .. }| (Some(sources), machines));
        Ok(acquired::<HostedServer, _>(step, object, &configuration.origin, HostedDetails { sources, machines, endpoint, pools }))
    }

    async fn draw_administrator(&self, instance: &Name) -> Result<Login, DeploymentError> {
        let drawing = self.claim.update(|state| state.services.instances.entry(instance.clone().into()).or_default().initialize(ServiceEngine::Postgres));
        drawing.await?;
        let state = self.state();
        let PasswordLogin { user, password } = state.services.stored(instance)?.administrator()?;
        Ok(Login { user: user.clone(), password: SecretString::clone(password) })
    }
}

fn public_endpoint(server: &Observation<Server>, tls: Transport) -> Option<DatabaseEndpoint> {
    let Endpoint { host, port, .. } = server.observed.endpoint(Route::Public)?;
    let pool = server.observed.pooler(Route::Public).map(|Endpoint { host, port, .. }| Pool::PgBouncer { host: host.clone(), port: *port });
    Some(DatabaseEndpoint { host: host.clone(), port: *port, tls, pool })
}

pub(crate) fn capacity(provider: &HostedService) -> Capacity {
    let declared = if let HostedService::NeonPostgres(server) = provider { server.suspend_timeout } else { None };
    let suspend_timeout = declared.map(|timeout| match timeout {
        neon::SuspendTimeout::Never => SuspendTimeout::Never,
        neon::SuspendTimeout::After(idle) => SuspendTimeout::After(SignedDuration::from_secs(idle.seconds())),
    });
    Capacity { size: provider.terms().size.map_or_default(Cow::into_owned), suspend_timeout, .. }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use sessions::{HostedClient, Pools};
