use core::future::ready;
use core::iter;
use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::TryStreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::Serialize;
use sha2::{Digest, Sha256};
use url::Host;
use zirbana::reference::{Address, ComputeTarget, Origin, Segment};
use zirbana_accounts::{ObjectReference, Observation, Refusal, Supplier};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_managed_databases::DatabaseService;
use zirbana_managed_databases::servers::{self, AdministratorSource, Capacity, Engine, Login, Point, Route, Server, Source, SourceChange};
use zirbana_placement::catalog::Generated;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ShareKind};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;

use super::admission::{Firewall, consumers};
use super::sessions::{HostedClient, tls};
use super::{capacity, find, managed, origin};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::errors::{refused, unsupported_by};
use crate::network::connectivity::Connectivity;
use crate::operator::{Context, Operator};
use crate::plan::{Original, notes};
use crate::state::Snapshot;
use crate::state::work::branches::{ArchiveServer, ServerBranch};
use crate::state::work::observed::Observed;
use crate::state::work::servers::{HostedServer, PublicEndpoint, ServerCopy};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub(crate) configuration: HostedServer,
    pub(crate) object: Option<ObjectReference>,
    server: Option<Observation<Server>>,
    firewall: Option<Firewall>,
    #[serde(skip)]
    trust: Option<Tls>,
    differs: BTreeSet<Part>,
    refusal: Option<Refusal>,
    is_unfinished: bool,
}

impl Change {
    // --- [OBSERVATION]

    pub(crate) async fn observe(operator: &Operator<'_>, original: Option<Original<'_>>, connectivity: &Connectivity<'_>, instance: &Instance<Hosting>) -> Result<Self, DeploymentError> {
        let state = connectivity.state;
        let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
        let branch = match (state.hosted_server(&address), original) {
            (Some(recorded), _) => recorded.branch.clone(),
            (None, Some(original)) => Box::pin(original.branch(operator, instance)).await?,
            (None, None) => None,
        };
        let configuration = HostedServer::declared(operator, connectivity.placement, instance, state, branch)?;
        let origin = &configuration.origin;
        let service = configuration.service(&operator.accounts).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let has_password = state.services.instances.get(name).is_some_and(|instance| instance.secrets.contains_key(&Generated::Password));
        (servers.capabilities().administrator != AdministratorSource::Caller || origin.id().is_none() || has_password)
            .ok_or_else(|| unsupported_by(name, "its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`"))?;

        // --- [OBJECT]

        let is_unfinished = state.record(&address).and_then(Record::open).is_some();
        let object = state.acquired(&address, origin, Some(servers.provider()))?;
        let server = match (&object, origin.id()) {
            (Some(object), _) => servers.recorded(object).await?,
            (None, Some(id)) if !is_unfinished => Some(find(servers, &address, id).await?),
            (None, _) => None,
        };
        let is_lost = object.is_some() && server.is_none();
        let firewall = OptionFuture::from((!is_lost).then(|| configuration.firewall(servers.capabilities(), operator, Some(connectivity), state.into()))).await.transpose()?.flatten();
        if object.is_none() && server.is_none() && !is_unfinished {
            configuration.review_order(servers, operator, instance, firewall.as_ref()).await?;
        }
        let served = server.as_ref().filter(|server| object.is_some() && server.observed.endpoint(Route::Public).is_some());
        let trust = OptionFuture::from(served.map(|server| service.trust(server))).await.and_then(Result::ok).map(tls);

        // --- [DIFFERENCES]

        let recorded = state.outputs::<HostedServer>(&address).map(|outputs| &outputs.details);
        let (size, sources) = (capacity(&configuration.provider), firewall.as_ref().and_then(Firewall::settled).map(SourceChange::Replace));
        let compared = server.as_ref().map(|server| {
            let lacks = |change: servers::Change<'_>| !servers.compare(server, &change).differences.is_empty();
            let is_listed = recorded.is_none_or(|recorded| firewall.as_ref().is_none_or(|firewall| firewall.machines == recorded.machines));
            let is_moved = recorded.map(|recorded| recorded.endpoint.as_ref()).is_some_and(|recorded| {
                let is_trusted = recorded.zip(trust.as_ref()).is_none_or(|(recorded, trust)| recorded.tls == *trust);
                !is_trusted || recorded.map(PublicEndpoint::socket) != socket(server)
            });
            let parts = [
                (Part::Sources, lacks(servers::Change { sources, .. }) || firewall.is_some() && sources.is_none() || !is_listed),
                (Part::Capacity, lacks(servers::Change { capacity: Some(&size), .. })),
                (Part::Endpoint, is_moved),
            ];
            let refusal = servers.compare(server, &servers::Change { capacity: Some(&size), sources, .. }).refusal;
            (parts.into_iter().filter_map(|(part, differs)| differs.then_some(part)).collect(), refusal)
        });
        let (differs, refusal) = compared.unwrap_or_default();
        Ok(Self { configuration, object, server, firewall, trust, differs, refusal, is_unfinished })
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

    fn fields(&self, state: &Snapshot) -> BTreeMap<Option<String>, Vec<Field>> {
        let (address, object, server) = (&self.address(), self.object.as_ref(), self.server.as_ref());
        let recorded = state.work_of::<HostedServer>(address);
        let details = state.outputs::<HostedServer>(address).map(|outputs| &outputs.details);
        let (admitted, reached) = (details.and_then(|details| details.sources.as_ref()), details.and_then(|details| details.endpoint.as_ref()));
        let observed = server.map(|server| &server.observed);
        let [desired, before] = [Some(&self.configuration), recorded].map(|configuration| configuration.map(|configuration| capacity(&configuration.provider)));
        let capacities = [desired.as_ref(), before.as_ref(), observed.and_then(|server| server.capacity.as_ref())];
        let sizes = capacities.map(|capacity| capacity.map(|capacity| capacity.size.to_ascii_lowercase()).filter(|size| !size.is_empty()));
        let authorities = [reached.map(|endpoint| &endpoint.tls), self.trust.as_ref()].map(|tls| Reading::known(tls.map(fingerprint)));
        let [former_authority, authority] = authorities;
        let fields = [
            Field::compared("resource", [Reading::known(Some(true)), Reading::known(object.map(|_| true)), Reading::present(server.map(|_| true))]),
            Field::of("engine", Engine::Postgres, recorded.map(|_| Engine::Postgres), observed.map(|server| &server.engine)),
            Field::of("major", self.configuration.major, recorded.map(|recorded| recorded.major), observed.and_then(Server::major)),
            Field::compared("capacity.size", sizes.map(Reading::known)),
            Field::compared("capacity.suspendTimeout", capacities.map(|capacity| Reading::known(capacity.and_then(|capacity| capacity.suspend_timeout)))),
            Field::of("admits", self.firewall.as_ref().and_then(Firewall::settled), admitted, observed.and_then(|server| server.sources.as_ref())),
            Field::of("ready", true, recorded.map(|_| true), server.map(Observation::is_ready)),
            Field::of("endpoint", (), reached.map(PublicEndpoint::socket).map(joined), server.and_then(socket).map(joined)),
            Field::compared("endpoint.authority", [Reading::Unknown, former_authority, authority]),
            Field::of("identity", (), object.map(|object| &object.identity), server.map(|server| &server.identity)),
        ];
        BTreeMap::from([(None, fields.into_iter().flatten().collect())])
    }

    // --- [REVIEW]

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn socket(server: &Observation<Server>) -> Option<(&Host<String>, NonZero<u16>)> { server.observed.endpoint(Route::Public).map(|endpoint| (&endpoint.host, endpoint.port)) }

fn joined((host, port): (&Host<String>, NonZero<u16>)) -> String { format!("{host}:{port}") }

fn fingerprint(tls: &Tls) -> Option<String> { tls.authority().map(|certificates| hex::encode(Sha256::digest(certificates.as_bytes()))) }

impl HostedServer {
    fn declared(operator: &Operator<'_>, placement: &Placement, instance: &Instance<Hosting>, state: &Snapshot, branch: Option<ServerBranch>) -> Result<Self, DeploymentError> {
        let (name, backend, environment) = (instance.name(), &operator.document.backend, operator.environment);
        let refuse = |reason: &str| unsupported_by(name, reason);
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

    // --- [ORDERS]

    pub(super) fn request<'order>(
        &'order self,
        (capacity, version): &'order (Capacity, String),
        administrator: Option<&'order Login>,
        sources: Option<&'order BTreeSet<Source>>,
    ) -> servers::Request<'order> {
        let empty = servers::Origin::Empty { engine: Engine::Postgres, version: Some(version), administrator };
        let origin = self.branch.as_ref().map_or(empty, |branch| servers::Origin::Restored { server: &branch.archive.identity.id, point: &Point::Latest });
        servers::Request { name: &self.resource, origin, capacity, network: None, sources, expires_at: self.branch.as_ref().map(|branch| branch.expires_at(Timestamp::now())) }
    }

    async fn review_order(&self, servers: &dyn Supplier<Server>, operator: &Operator<'_>, instance: &Instance<Hosting>, firewall: Option<&Firewall>) -> Result<(), DeploymentError> {
        let administrator = (servers.capabilities().administrator == AdministratorSource::Caller).then(|| Login { user: ADMINISTRATOR.to_owned(), password: SecretString::default() });
        let (terms, unsettled) = ((capacity(&self.provider), self.major.to_string()), BTreeSet::from([Source::EVERYONE]));
        let sources = firewall.map(|firewall| firewall.settled().unwrap_or(&unsettled));
        servers.check(&self.request(&terms, administrator.as_ref(), sources))?;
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
        let needed = instance.shares.iter().filter_map(|share| if let ShareKind::Database { extensions, .. } = &share.kind { Some((share, extensions)) } else { None });
        let needed = needed.flat_map(|(share, extensions)| extensions.iter().map(move |extension| (&share.owner, extension.name()))).collect_vec();
        let offer = OptionFuture::from(needed.first().map(async |_| operator.accounts.database_offer(&self.provider, Some(self.major), Timestamp::now()).await)).await.transpose()?.flatten();
        let listed = offer.and_then(|offer| offer.extensions);
        let missing = needed.into_iter().find(|(_, extension)| listed.as_ref().is_none_or(|listed| !listed.contains(*extension)));
        let reason = listed.as_ref().map_or("publishes no list of its extensions", |_| "does not list it");
        missing.map_or(Ok(()), |(owner, extension)| {
            let needed = format!("{owner} needs PostgreSQL {} with `{extension}`, and {} {reason}", self.major, servers.provider());
            Err(unsupported_by(instance.name(), format!("{needed}. Order the server without it first, and declare it once the server runs and tells what it has")))
        })
    }
}

// --- [ARCHIVES]

impl ArchiveServer {
    pub(crate) fn capacity(&self) -> Capacity { capacity(&self.offering) }
}

impl ServerCopy {
    pub(crate) async fn open<'run>(&self, context: &Context<'run>, service: Arc<dyn DatabaseService>, copy: &ObjectReference) -> Result<HostedClient<'run>, DeploymentError> {
        let Self { resource, instance, offering, major, copy: order, .. } = self.clone();
        let client = order.open(service, copy).await?.ok_or_else(|| unsupported_by(&instance, format!("its copy {} is gone at the supplier", copy.identity.id)))?;
        let configuration = HostedServer { instance, resource, provider: offering, major, consumers: BTreeSet::new(), origin: Origin::Create, branch: None };
        Ok(HostedClient { run: context.run, configuration, client })
    }
}
