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
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Host;
use zirbana::environment::Environment;
use zirbana::reference::{Address, ComputeTarget, Origin, Segment};
use zirbana_accounts::{ObjectReference, Observation, Refusal, Supplier};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_managed_databases::servers::{self, Access, AdministratorSource, Capacity, Engine, Login, Point, Route, Server, Source, SourceChange};
use zirbana_placement::catalog::Generated;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ShareKind};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::record::Record;

use super::admission::{Firewall, consumers, egress};
use super::sessions::{Opened, tls};
use super::{capacity, find, managed, origin};
use crate::DeploymentError;
use crate::accounts::providers::Databases;
use crate::changes::acquisition_action;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::definition::target;
use crate::errors::{refused, unsupported_by};
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::plan::{Planner, notes};
use crate::state::Snapshot;
use crate::state::work::Resource;
use crate::state::work::branches::{ArchiveBranch, ArchiveServer, ServerBranch};
use crate::state::work::observed::Observed;
use crate::state::work::servers::{HostedServer, PublicEndpoint};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Status {
    Unordered,
    Unconfirmed,
    Unrecorded(Observation<Server>),
    Recorded { object: ObjectReference, server: Observation<Server> },
    Lost(ObjectReference),
}

impl Status {
    const fn server(&self) -> Option<&Observation<Server>> {
        match self {
            Self::Unrecorded(server) | Self::Recorded { server, .. } => Some(server),
            Self::Unordered | Self::Unconfirmed | Self::Lost(_) => None,
        }
    }

    pub(crate) const fn object(&self) -> Option<&ObjectReference> {
        match self {
            Self::Recorded { object, .. } | Self::Lost(object) => Some(object),
            Self::Unordered | Self::Unconfirmed | Self::Unrecorded(_) => None,
        }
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

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub(crate) configuration: HostedServer,
    pub(crate) status: Status,
    firewall: Option<Firewall>,
    #[serde(skip)]
    trust: Option<Tls>,
    differs: BTreeSet<Part>,
    refusal: Option<Refusal>,
    is_unfinished: bool,
}

impl Change {
    // --- [OBSERVATION]

    pub(crate) async fn observe(
        Planner { operator, named, review, .. }: &Planner<'_>,
        (placement, connectivity): (&Placement, &Connectivity<'_>),
        instance: &Instance<Hosting>,
        state: &Snapshot,
    ) -> Result<Self, DeploymentError> {
        let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
        let refuse = |reason: &str| unsupported_by(name, reason);
        let branch = match (state.hosted_server(&address), review.original()) {
            (Some(recorded), _) => recorded.branch.clone(),
            (None, Some(original)) => Box::pin(original.branch(operator, named, instance)).await?,
            (None, None) => None,
        };
        let configuration = HostedServer::declared(operator, named, (placement, instance), state, branch)?;
        let origin = &configuration.origin;
        let account = configuration.account(&operator.accounts).await?;
        let servers: &dyn Supplier<Server> = &*account;
        let has_password = state.services.instances.get(name).is_some_and(|instance| instance.secrets.contains_key(&Generated::Password));
        (servers.capabilities().administrator != AdministratorSource::Caller || origin.id().is_none() || has_password)
            .ok_or_else(|| refuse("its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`"))?;
        let is_unfinished = state.record(&address).and_then(Record::open).is_some();
        let status = match (state.acquired(&address, origin, Some(servers.provider()))?, origin.id()) {
            (Some(object), _) => match servers.recorded(&object).await? {
                Some(server) => Status::Recorded { object, server },
                None => Status::Lost(object),
            },
            (None, _) if is_unfinished => Status::Unconfirmed,
            (None, Some(id)) => Status::Unrecorded(find(servers, &address, id).await?),
            (None, None) => Status::Unordered,
        };
        let connections = operator.connections(named);
        let firewall = match &status {
            Status::Lost(_) => None,
            Status::Unordered | Status::Unconfirmed | Status::Unrecorded(_) | Status::Recorded { .. } =>
                configuration.firewall(servers.capabilities(), named, state.into(), async |machine| egress(&connections, Some(connectivity), machine, state.into()).await).await?,
        };
        if matches!(status, Status::Unordered) {
            configuration.review_order(&*account, operator, instance, firewall.as_ref()).await?;
        }
        let trust = match &status {
            Status::Recorded { server, .. } if server.observed.endpoint(Route::Public).is_some() => (&*account as &dyn Access).trust(server).await.ok().map(tls),
            _ => None,
        };
        let (size, sources) = (capacity(&configuration.provider), firewall.as_ref().and_then(Firewall::settled).map(SourceChange::Replace));
        let compared = status.server().map(|server| {
            let lacks = |change: servers::Change<'_>| !servers.compare(server, &change).differences.is_empty();
            let recorded = state.outputs::<HostedServer>(&address).map(|outputs| &outputs.details);
            let is_listed = recorded.is_none_or(|recorded| firewall.as_ref().is_none_or(|firewall| firewall.machines == recorded.machines));
            let is_moved = recorded.map(|recorded| recorded.endpoint.as_ref()).is_some_and(|recorded| {
                let is_trusted = recorded.zip(trust.as_ref()).is_none_or(|(recorded, trust)| recorded.tls == *trust);
                !is_trusted || recorded.map(PublicEndpoint::socket) != socket(server)
            });
            let parts = [
                (Part::Sources, lacks(servers::Change { sources, .. }) || firewall.is_some() && sources.is_none() || !is_listed),
                (Part::Capacity, lacks(servers::Change { capacity: Some(&size), .. })),
                (Part::Endpoint, matches!(status, Status::Recorded { .. }) && is_moved),
            ];
            let refusal = servers.compare(server, &servers::Change { capacity: Some(&size), sources, .. }).refusal;
            (parts.into_iter().filter_map(|(part, differs)| differs.then_some(part)).collect(), refusal)
        });
        let (differs, refusal) = compared.unwrap_or_default();
        Ok(Self { configuration, status, firewall, trust, differs, refusal, is_unfinished })
    }

    pub(crate) fn address(&self) -> Address { self.configuration.address() }

    pub(crate) const fn action(&self) -> Action {
        match &self.status {
            Status::Recorded { .. } if self.differs.is_empty() && !self.is_unfinished => Action::Keep,
            Status::Recorded { .. } => Action::Update,
            Status::Unordered | Status::Unconfirmed | Status::Unrecorded(_) | Status::Lost(_) => acquisition_action(&self.configuration.origin),
        }
    }

    pub(crate) fn observation(&self, state: &Snapshot) -> ResourceObservation {
        let fields = BTreeMap::from([(None, self.fields(state))]);
        let differs = self.differs.iter().map(|part| <&str>::from(part).to_owned()).collect::<BTreeSet<_>>().into();
        match &self.status {
            Status::Lost(object) => ResourceObservation::lost(ObservedState::Unread(format!("{} is gone at its supplier", object.identity.id))),
            Status::Unordered | Status::Unconfirmed => ResourceObservation { fields, ..ObservedState::Absent.into() },
            Status::Unrecorded(_) => ResourceObservation { state: differs, fields, .. },
            Status::Recorded { server, .. } => {
                let effects = match (self.differs.contains(&Part::Capacity), self.differs.is_empty()) {
                    (true, _) => Some((Interruption::Connections, DataEffect::Retained)),
                    (false, false) => Some((Interruption::None, DataEffect::None)),
                    (false, true) => None,
                };
                let observed = self.differs.contains(&Part::Sources).then(|| Observed::HostedServer { sources: server.observed.sources.clone() });
                ResourceObservation { state: differs, effects, fields, observed }
            }
        }
    }

    fn fields(&self, state: &Snapshot) -> Vec<Field> {
        let address = &self.address();
        let recorded = state.work(address).and_then(HostedServer::work);
        let details = state.outputs::<HostedServer>(address).map(|outputs| &outputs.details);
        let (admitted, reached) = (details.and_then(|details| details.sources.as_ref()), details.and_then(|details| details.endpoint.as_ref()));
        let (server, object) = (self.status.server(), self.status.object());
        let observed = server.map(|server| &server.observed);
        let [desired, before] = [Some(&self.configuration), recorded].map(|configuration| configuration.map(|configuration| capacity(&configuration.provider)));
        let sizes = [desired.as_ref(), before.as_ref(), observed.and_then(|server| server.capacity.as_ref())];
        let size = |capacity: Option<&Capacity>| Reading::known(capacity.map(|capacity| capacity.size.to_ascii_lowercase()).filter(|size| !size.is_empty()));
        let declared = self.firewall.as_ref().and_then(Firewall::settled);
        let fields = [
            Field::compared("resource", [Reading::known(Some(true)), Reading::known(object.map(|_| true)), server.map(|_| json!(true)).into()]),
            Field::compared("engine", [Reading::known(Some(Engine::Postgres)), Reading::known(recorded.map(|_| Engine::Postgres)), Reading::known(observed.map(|server| &server.engine))]),
            Field::compared("major", [Reading::known(Some(self.configuration.major)), Reading::known(recorded.map(|recorded| recorded.major)), Reading::known(observed.and_then(Server::major))]),
            Field::compared("capacity.size", sizes.map(size)),
            Field::compared("capacity.suspendTimeout", sizes.map(|capacity| Reading::known(capacity.and_then(|capacity| capacity.suspend_timeout)))),
            Field::compared("admits", [Reading::known(declared), Reading::known(admitted), Reading::known(observed.and_then(|server| server.sources.as_ref()))]),
            Field::compared("ready", [Reading::known(Some(true)), Reading::known(recorded.map(|_| true)), Reading::known(server.map(|server| server.ready))]),
            Field::compared("endpoint", [Reading::Unknown, Reading::known(reached.map(PublicEndpoint::socket).map(joined)), Reading::known(server.and_then(socket).map(joined))]),
            Field::compared("endpoint.authority", [Reading::Unknown, Reading::known(reached.map(|endpoint| fingerprint(&endpoint.tls))), Reading::known(self.trust.as_ref().map(fingerprint))]),
            Field::compared("identity", [Reading::Unknown, Reading::known(object.map(|object| &object.identity)), Reading::known(server.map(|server| &server.identity))]),
        ];
        fields.into_iter().flatten().collect()
    }

    // --- [REVIEW]

    pub(crate) fn supported(&self) -> Result<(), DeploymentError> {
        let (configuration, address) = (&self.configuration, self.address());
        let server = match &self.status {
            Status::Unordered | Status::Unconfirmed => return Ok(()),
            Status::Lost(object) => {
                let remedy = "Once the instance is out of the definition, `destroy` drops its record, and declaring it again orders another server";
                return Err(refused(&address, format!("{} is gone at its supplier. {remedy}", object.identity.id)));
            }
            Status::Unrecorded(server) | Status::Recorded { server, .. } => server,
        };
        configuration.require_version(&address, server)?;
        match (&configuration.origin, self.refusal) {
            _ if self.is_unfinished => Ok(()),
            _ if let Some(failure) = &server.failure => Err(refused(&address, format!("cannot be changed, as {failure}"))),
            (Origin::Existing(_), _) if self.differs.contains(&Part::Capacity) =>
                Err(refused(&address, format!("does not have the declared size {}, and `existing` never changes it. `adopt` takes it over", capacity(&configuration.provider)))),
            (Origin::Existing(_), _) if !configuration.ranges().all(|range| server.observed.admits(range)) =>
                Err(refused(&address, "shuts out a range in its `admits`, and `existing` never changes that. Admit it at the supplier, or take the server over with `adopt`")),
            (Origin::Create | Origin::Adopt(_), Some(refusal)) => Err(refused(&address, format!("cannot be changed, as {refusal}"))),
            (Origin::Create | Origin::Adopt(_), None) | (Origin::Existing(_), _) => Ok(()),
        }
    }

    pub(crate) fn admissions(&self) -> impl Iterator<Item = notes::Admission> {
        let former = self.status.server().and_then(|server| server.observed.sources.as_ref());
        let is_reached = self.status.server().is_some() && !self.differs.contains(&Part::Sources);
        let listed = self.firewall.as_ref().filter(|_| !is_reached).map(|Firewall { sources, awaited, .. }| {
            let removed = former.into_iter().flat_map(|former| former.difference(sources)).cloned().collect();
            notes::Admission::Listed { sources: sources.clone(), awaited: awaited.clone(), removed, adopts: self.status.server().is_some() && self.status.object().is_none() }
        });
        let joins_default_group =
            matches!((&self.configuration.origin, &self.status, &self.firewall), (Origin::Create, Status::Unordered | Status::Unconfirmed, None)) && self.configuration.branch.is_none();
        let is_open = self.firewall.as_ref().map(|firewall| &firewall.sources).or(former).is_some_and(|sources| sources.contains(&Source::EVERYONE));
        iter::chain(listed.or_else(|| joins_default_group.then_some(notes::Admission::DefaultSecurityGroup)), is_open.then_some(notes::Admission::Everyone))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn socket(server: &Observation<Server>) -> Option<(&Host<String>, NonZero<u16>)> { server.observed.endpoint(Route::Public).map(|endpoint| (&endpoint.host, endpoint.port)) }

fn joined((host, port): (&Host<String>, NonZero<u16>)) -> String { format!("{host}:{port}") }

fn fingerprint(tls: &Tls) -> Option<String> { tls.authority().map(|certificates| hex::encode(Sha256::digest(certificates.as_bytes()))) }

impl HostedServer {
    fn declared(
        operator: &Operator<'_>,
        named: &Environment,
        (placement, instance): (&Placement, &Instance<Hosting>),
        state: &Snapshot,
        branch: Option<ServerBranch>,
    ) -> Result<Self, DeploymentError> {
        let (name, backend) = (instance.name(), &operator.document.backend);
        let refuse = |reason: &str| unsupported_by(name, reason);
        let (provider, origin) = (managed(instance).ok_or_else(|| refuse("names no managed PostgreSQL"))?, origin(named, instance));
        let resource = format!("db-{}", hex::encode(&Sha256::digest(format!("{backend}/{}/{name}", named.id.name()).as_bytes()).0[..12]));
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
        let candidates = target::placement(operator.document, named, &state.native())?;
        let consumers = if is_admitting { consumers((placement, &candidates), instance, named, state) } else { BTreeSet::new() };
        let served = Self { instance: name.clone().into(), resource, provider, major, consumers, origin: origin.clone(), branch };
        let collector = served.collector(named).filter(|_| is_admitting).cloned().map(ComputeTarget::from);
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

    async fn review_order(&self, account: &dyn Databases, operator: &Operator<'_>, instance: &Instance<Hosting>, firewall: Option<&Firewall>) -> Result<(), DeploymentError> {
        let servers: &dyn Supplier<Server> = account;
        let administrator = (servers.capabilities().administrator == AdministratorSource::Caller).then(|| Login { user: ADMINISTRATOR.to_owned(), password: SecretString::default() });
        let (terms, unsettled) = ((capacity(&self.provider), self.major.to_string()), BTreeSet::from([Source::EVERYONE]));
        let sources = firewall.map(|firewall| firewall.settled().unwrap_or(&unsettled));
        (account as &dyn Access).supports(&self.request(&terms, administrator.as_ref(), sources))?;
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
        self.require_extensions(account, operator, instance).await
    }

    async fn require_extensions(&self, account: &dyn Databases, operator: &Operator<'_>, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let needed = instance.shares.iter().filter_map(|share| if let ShareKind::Database { extensions, .. } = &share.kind { Some((share, extensions)) } else { None });
        let needed = needed.flat_map(|(share, extensions)| extensions.iter().map(move |extension| (&share.owner, extension.name()))).collect_vec();
        let offer = OptionFuture::from(needed.first().map(async |_| operator.accounts.database_offer(&self.provider, Some(self.major), Timestamp::now()).await)).await.transpose()?.flatten();
        let listed = offer.and_then(|offer| offer.extensions);
        let missing = needed.into_iter().find(|(_, extension)| listed.as_ref().is_none_or(|listed| !listed.contains(*extension)));
        let reason = listed.as_ref().map_or("publishes no list of its extensions", |_| "does not list it");
        missing.map_or(Ok(()), |(owner, extension)| {
            let needed = format!("{owner} needs PostgreSQL {} with `{extension}`, and {} {reason}", self.major, account.provider());
            Err(unsupported_by(instance.name(), format!("{needed}. Order the server without it first, and declare it once the server runs and tells what it has")))
        })
    }
}

// --- [ARCHIVES]

impl ArchiveServer {
    pub(crate) fn capacity(&self) -> Capacity { capacity(&self.offering) }

    pub(crate) fn opened(
        &self,
        operator: &Operator<'_>,
        ArchiveBranch { root, instance, .. }: &ArchiveBranch,
        account: Arc<dyn Databases>,
        (held, server): (ObjectReference, Observation<Server>),
    ) -> Opened {
        let Self { resource, offering, major, .. } = self.clone();
        let configuration = HostedServer { instance: instance.clone(), resource, provider: offering, major, consumers: BTreeSet::new(), origin: Origin::Create, branch: None };
        Opened { configuration, account, held, firewall: root.clone(), server, cleanups: operator.cleanups.clone() }
    }
}
