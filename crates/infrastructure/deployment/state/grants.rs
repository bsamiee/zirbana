use core::iter::{self, Sum};
use core::mem;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use url::{Host, Url};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::grant::{Access, Terms};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedName, Segment};
use zirbana_accounts::Identity;
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::{Share, ShareKind};
use zirbana_postgres::connection::NamedPool;
use zirbana_provisioning::outputs::Exposed;
use zirbana_reachability::networks;
use zirbana_reachability::paths::{Listener, Port, Server, Transport, Trust};
use zirbana_state::exchange::{self, Exchange, Grant, Lease, Ledger};
use zirbana_state::records::Fingerprint;

use super::record::{BucketKey, draw};
use super::work::Infrastructure;
use super::{Snapshot, is_stored_alike};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBJECTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServedObject {
    pub instance: RecordedName,
    pub share: String,
    pub content: Content,
    pub has_certificate: bool,
    pub hosted: Option<Identity>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Content {
    Database(String),
    KeyValue,
    Bucket(String),
}

impl ServedObject {
    pub(crate) fn new(instance: &Name, share: &Share, state: &Snapshot) -> Option<Self> {
        let content = match share.kind {
            ShareKind::Database { .. } => Content::Database(share.object().to_owned()),
            ShareKind::Prefix => Content::KeyValue,
            ShareKind::Bucket(_) => Content::Bucket(share.object().to_owned()),
            ShareKind::Identity(_) => return None,
        };
        Some(state.served(instance, &share.native_name, content))
    }
}

// --- [SUPPLIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum Supply {
    Database { name: String, topology: Topology },
    KeyValue { namespace: String, server: Server<String, EnvironmentAddress> },
    Bucket { name: String, server: Server<String, EnvironmentAddress> },
    PublicUrl(Url),
    Host(Host<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Topology {
    Cluster { writer: Server<String, EnvironmentAddress>, standbys: Vec<Server<String, EnvironmentAddress>> },
    Hosted(Server<String, EnvironmentAddress>),
}

impl Supply {
    fn fingerprint(&self) -> Result<Fingerprint, serde_json::Error> {
        let reached = |server: &Server<String, EnvironmentAddress>| (server.host.clone(), server.listeners.iter().map(Listener::endpoints).collect::<Vec<_>>());
        match self {
            Self::Database { name, topology: Topology::Cluster { writer: server, .. } | Topology::Hosted(server) } | Self::KeyValue { namespace: name, server } | Self::Bucket { name, server } =>
                Fingerprint::of(&(name, reached(server))),
            Self::PublicUrl(_) | Self::Host(_) => Fingerprint::of(self),
        }
    }

    // --- [TRANSITIONS]

    fn written_by(self, writing: Option<&str>) -> Option<Self> {
        let is_writing = |server: &Server<String, EnvironmentAddress>| server.host.as_deref() == writing;
        match self {
            Self::Database { name, topology: Topology::Cluster { writer, standbys } } => {
                let (next, standbys): (Vec<_>, Vec<_>) = iter::once(writer).chain(standbys).partition(is_writing);
                let [writer] = <[_; 1]>::try_from(next).ok()?;
                Some(Self::Database { name, topology: Topology::Cluster { writer, standbys } })
            }
            supply => supply.server().is_none_or(is_writing).then_some(supply),
        }
    }

    fn trusting(self, authority: &Trust) -> Self {
        let trusted = |port: Port| match port.transport {
            Transport::Tls(Trust::Authority(_)) => Port { transport: Transport::Tls(authority.clone()), ..port },
            Transport::Plain | Transport::Tls(Trust::Public | Trust::Server(_) | Trust::Unverified) => port,
        };
        let listener = |listener: Listener<EnvironmentAddress>| Listener { ports: listener.ports.into_nonempty_iter().map(|(name, port)| (name, trusted(port))).collect(), ..listener };
        let server = |Server { host, listeners }: Server<String, EnvironmentAddress>| Server { host, listeners: listeners.into_iter().map(listener).collect() };
        match self {
            Self::Database { name, topology: Topology::Cluster { writer, standbys } } =>
                Self::Database { name, topology: Topology::Cluster { writer: server(writer), standbys: standbys.into_iter().map(server).collect() } },
            Self::KeyValue { namespace, server: held } => Self::KeyValue { namespace, server: server(held) },
            Self::Bucket { name, server: held } => Self::Bucket { name, server: server(held) },
            hosted @ (Self::Database { topology: Topology::Hosted(_), .. } | Self::PublicUrl(_) | Self::Host(_)) => hosted,
        }
    }
}

// --- [DEMANDS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Demand {
    pub copies: usize,
    pub reserved_connections: u32,
}

impl Sum for Demand {
    fn sum<I: Iterator<Item = Self>>(demands: I) -> Self {
        demands.fold(Self::default(), |total, Self { copies, reserved_connections }| Self {
            copies: total.copies.saturating_add(copies),
            reserved_connections: total.reserved_connections.saturating_add(reserved_connections),
        })
    }
}

impl From<Demand> for zirbana_postgres::Demand {
    fn from(Demand { copies, reserved_connections }: Demand) -> Self { Self { replicas: copies, surge: copies, reserved_connections, poolers: 1, direct_readers: true } }
}

// --- [CREDENTIALS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Credential {
    Database { login: Login, reader: Option<Login>, pool: Option<NamedPool> },
    KeyValue(Login),
    Bucket { user: String, key: BucketKey },
}

impl Credential {
    pub(crate) fn user(&self) -> &str {
        match self {
            Self::Database { login, .. } | Self::KeyValue(login) => &login.user,
            Self::Bucket { user, .. } => user,
        }
    }

    pub(crate) fn users(&self) -> impl Iterator<Item = &str> {
        let reader = if let Self::Database { reader, .. } = self { reader.as_ref() } else { None };
        iter::once(self.user()).chain(reader.map(|reader| reader.user.as_str()))
    }

    pub(crate) fn pooled(self, pool: Option<NamedPool>) -> Self {
        match self {
            Self::Database { login, reader, .. } => Self::Database { login, reader, pool },
            Self::KeyValue(_) | Self::Bucket { .. } => self,
        }
    }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { is_stored_alike(self, other) }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Login {
    pub user: String,
    #[serde_as(serialize_as = "Exposed")]
    pub password: SecretString,
}

impl Login {
    fn draw(user: String) -> Self { Self { user, password: draw(Generated::Password, &mut UnwrapErr(SysRng)) } }
}

impl<'login> From<&'login Login> for zirbana_postgres::roles::Login<'login> {
    fn from(login: &'login Login) -> Self { Self { user: &login.user, password: &login.password } }
}

// --- [KEPT_PROGRAMS]

#[derive(Debug, Clone, Default)]
pub(crate) struct StayingPrograms {
    pub programs: BTreeMap<Address, BTreeSet<Address>>,
    pub yielding: BTreeMap<Address, BTreeSet<Address>>,
}

// --- [BACKENDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Backends;

impl Exchange for Backends {
    type Address = Address;
    type Credential = Option<Credential>;
    type Demand = Demand;
    type Environment = EnvironmentAddress;
    type Host = networks::Host<String>;
    type Server = Option<ServedObject>;
    type Supply = Supply;
    type Target = ComputeTarget;
    type Terms = Terms;

    fn draw(server: &Option<ServedObject>, terms: &Terms, generation: Uuid) -> Option<Credential> {
        let user = format!("login_{}", generation.simple());
        server.as_ref().map(|ServedObject { content, .. }| match (content, terms.access) {
            (Content::Database(_), Access::Read) => Credential::Database { login: Login::draw(user), reader: None, pool: None },
            (Content::Database(_), Access::Write) => Credential::Database { reader: Some(Login::draw(format!("{user}_read"))), login: Login::draw(user), pool: None },
            (Content::KeyValue, Access::Read | Access::Write) => Credential::KeyValue(Login::draw(user)),
            (Content::Bucket(_), Access::Read | Access::Write) => Credential::Bucket { user, key: BucketKey::generate(&mut UnwrapErr(SysRng)) },
        })
    }

    fn fingerprint(supply: &Supply) -> Result<Fingerprint, serde_json::Error> { supply.fingerprint() }
}

zirbana::Rewrite! { Infrastructure: Grant<Backends> }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn ends_with_its_program(object: &Address) -> bool { matches!(object.kind(), Kind::Process | Kind::Container) }

fn program(address: &Address) -> Option<Address> { matches!(address.root(), Segment::App(_) | Segment::Container(_) | Segment::Daemon(_)).then(|| address.root().clone().into()) }

impl Snapshot {
    // --- [SERVERS]

    pub(crate) fn served(&self, instance: &Name, share: &str, content: Content) -> ServedObject {
        let hosted = self.object(&self.services.address(instance).child(Segment::Runtime)).map(|server| server.identity.clone());
        ServedObject { instance: instance.clone().into(), share: share.to_owned(), content, has_certificate: self.services.has_certificate(instance), hosted }
    }

    // --- [LEASES]

    pub(crate) fn ledger(&self) -> Ledger<Backends> { Ledger { grants: self.grants.clone() } }

    pub(crate) fn leases(&self) -> impl Iterator<Item = (&Address, &EnvironmentAddress, &Lease<Backends>)> {
        self.grants.iter().flat_map(|(object, grant)| grant.leases().map(move |(consumer, _, lease)| (object, consumer, lease)))
    }

    pub(crate) fn leases_on(&self, instance: &Name) -> impl Iterator<Item = (&EnvironmentAddress, &Lease<Backends>)> {
        let is_here = |login: &exchange::Login<Backends>| login.server.as_ref().is_some_and(|served| *served.instance == *instance);
        self.leases().filter(move |(.., lease)| lease.logins.iter().any(is_here)).map(|(_, consumer, lease)| (consumer, lease))
    }

    pub(crate) fn lent_logins(&self, instance: &Name) -> impl Iterator<Item = (&ServedObject, &Lease<Backends>, &exchange::Login<Backends>)> {
        let logins = self.leases().flat_map(|(.., lease)| lease.logins.iter().filter_map(move |login| Some((login.server.as_ref()?, lease, login))));
        logins.filter(move |(served, ..)| *served.instance == *instance)
    }

    pub(crate) fn lent_users(&self, instance: &Name, server: &Identity) -> BTreeSet<&str> {
        let held = self.lent_logins(instance).filter(|(served, _, login)| served.hosted.as_ref() == Some(server) && login.stage != exchange::Stage::Ending);
        held.flat_map(|(.., login)| login.credential.iter().flat_map(Credential::users)).collect()
    }

    pub(crate) fn lent_login(&self, object: &Address, generation: Uuid) -> Option<&exchange::Login<Backends>> {
        self.grants.get(object)?.leases().flat_map(|(.., lease)| &lease.logins).find(|login| login.generation == generation)
    }

    pub(crate) fn borrowers<'held>(&'held self, objects: &'held BTreeSet<Address>) -> impl Iterator<Item = (&'held EnvironmentAddress, Access)> {
        let borrowed = self.leases().filter(|(object, _, lease)| objects.contains(*object) && !lease.logins.is_empty());
        borrowed.map(|(_, consumer, lease)| (consumer, lease.terms.access))
    }

    pub(crate) fn lent_sources(&self) -> impl Iterator<Item = (&Address, &EnvironmentAddress, &networks::Host<String>)> {
        self.leases().flat_map(|(object, consumer, lease)| lease.sources().map(move |(_, host)| (object, consumer, host)))
    }

    pub(crate) fn sources(&self, instance: &Name) -> BTreeSet<IpNet> {
        self.leases_on(instance).flat_map(|(_, lease)| lease.sources()).filter_map(|(_, host)| host.egress.as_ref()).flatten().copied().collect()
    }

    pub(crate) fn resupplied(&self, object: &Address, published: &Supply) -> Option<Supply> {
        match published {
            Supply::PublicUrl(_) | Supply::Host(_) => Some(published.clone()),
            Supply::Database { .. } | Supply::KeyValue { .. } | Supply::Bucket { .. } => {
                let (instance, _) = self.services.home(object)?;
                let writing = self.writer(instance).ok().and_then(|server| self.hosts.get(server.machine?));
                let supply = published.clone().written_by(writing.map(String::as_str))?;
                Some(match self.authority() {
                    Some(authority) => supply.trusting(&authority),
                    None => supply,
                })
            }
        }
    }

    // --- [KEPT_PROGRAMS]

    fn needed_by(&self, owners: BTreeSet<Address>) -> BTreeSet<Address> {
        let needs = |owner: &Address| {
            let recorded = self.records.iter().filter(|(address, _)| address.root() == owner.root()).flat_map(|(_, record)| record.live());
            recorded.flat_map(|request| request.dependencies.iter().chain(&request.references)).filter_map(program).collect::<Vec<_>>()
        };
        let needed = iter::successors(Some(owners), |held| {
            let next = held.iter().flat_map(&needs).chain(held.iter().cloned()).collect::<BTreeSet<_>>();
            (next.len() > held.len()).then_some(next)
        });
        needed.last().unwrap_or_default()
    }

    pub(crate) fn running_programs(&self) -> impl Iterator<Item = (Address, &Address)> {
        let is_program = |address: &Address| matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_) | Segment::Daemon(_)]);
        self.records.iter().filter(move |(address, record)| record.current.is_some() && is_program(address)).filter_map(|(address, _)| Some((program(address)?, address)))
    }

    pub(crate) fn staying(&self, used: &BTreeMap<Address, BTreeSet<EnvironmentAddress>>, leaves: impl Fn(&Address) -> bool) -> StayingPrograms {
        let running = self.running_programs().collect::<BTreeMap<_, _>>();
        let lent = used.keys().filter(|object| ends_with_its_program(object)).filter_map(|object| Some((program(object)?, object))).filter(|(owner, _)| leaves(owner) && running.contains_key(owner));
        let needed = lent.flat_map(|(owner, object)| self.needed_by(BTreeSet::from([owner])).into_iter().map(move |needed| (needed, [object.clone()])));
        let programs = grouped::<_, _, BTreeSet<_>>(needed.filter(|(owner, _)| leaves(owner)));
        let own = running.iter().filter(|(owner, address)| !leaves(owner) || self.protection(address).is_some()).map(|(owner, _)| owner.clone());
        let held = self.needed_by(own.collect());
        let yielding = programs.iter().filter(|(owner, _)| !held.contains(*owner)).map(|(owner, objects)| (owner.clone(), objects.clone())).collect();
        StayingPrograms { programs, yielding }
    }

    // --- [TRANSITIONS]

    pub(crate) fn keep(&mut self, StayingPrograms { yielding, .. }: &StayingPrograms, is_written: impl Fn(&Address) -> bool) {
        self.yielding.retain(|owner, _| !is_written(owner));
        self.yielding.extend(yielding.iter().filter(|(owner, _)| is_written(owner)).map(|(owner, objects)| (owner.clone(), objects.clone())));
    }

    pub(crate) fn reissue_leases(&mut self, rotation: Uuid) {
        let is_served = |grant: &Grant<Backends>| grant.leases().flat_map(|(.., lease)| &lease.logins).any(|login| login.server.is_some());
        let objects = self.grants.iter().filter(|(_, grant)| is_served(grant)).map(|(object, _)| object.clone()).collect::<Vec<_>>();
        self.grants = objects.iter().fold(Ledger { grants: mem::take(&mut self.grants) }, |ledger, object| ledger.rotate(object, rotation)).grants;
    }

    pub(crate) fn forget_grants(&mut self, is_removed: impl Fn(&Address) -> bool, is_gone: impl Fn(&Name) -> bool) {
        let left = Ledger { grants: mem::take(&mut self.grants) }.vacate(|server| server.as_ref().is_some_and(|served| is_gone(&served.instance)));
        let is_ending = |grant: &Grant<Backends>| grant.leases().any(|(.., lease)| !lease.logins.is_empty());
        self.grants = left.grants.into_iter().filter(|(object, grant)| !is_removed(object) || is_ending(grant)).collect();
    }
}
