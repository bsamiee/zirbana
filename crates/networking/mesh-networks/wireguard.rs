use core::fmt;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use core::{iter, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use base64::display::Base64Display;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::{BoxFuture, FutureExt, join_all};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NonEmptyIterator};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, ObjectReference, Pending};
use zirbana_firewall::{Admission, Protocol};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::Interface;
use zirbana_reachability::networks::{Attachment, Host};

use self::device::{Connections, Device, InterfaceSection, Keys, PeerSection, Registration};
use self::routing::Routing;
use crate::isolation::Isolation;
use crate::mesh::{Departure, Detachment, Driver, Enrollment, Membership, MeshError, Prerequisite, Presence};

// --- [MODULES] -------------------------------------------------------------------------

mod device;
mod routing;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr)]
pub struct PublicKey([u8; 32]);

impl fmt::Display for PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}", Base64Display::new(&self.0, &STANDARD)) }
}

impl FromStr for PublicKey {
    type Err = InvalidKey;

    fn from_str(text: &str) -> Result<Self, InvalidKey> { STANDARD.decode(text).ok().and_then(|bytes| bytes.try_into().ok()).map(Self).ok_or_else(|| InvalidKey(text.to_owned())) }
}

impl TryFrom<&Membership> for PublicKey {
    type Error = InvalidKey;

    fn try_from(membership: &Membership) -> Result<Self, InvalidKey> { membership.member.identity.id.parse() }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no public key of WireGuard")]
pub struct InvalidKey(String);

// --- [MEMBERS]

#[derive(Debug, Clone)]
pub struct Member {
    pub host: Host<String>,
    pub public: BTreeSet<Attachment>,
    pub key: Option<PublicKey>,
    pub machine: Option<Machine>,
    pub relays: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub addresses: BTreeSet<IpNet>,
    pub endpoint: Option<SocketAddr>,
    pub last_handshake: Option<Duration>,
    pub received: u64,
    pub sent: u64,
}

impl Contact {
    #[must_use]
    pub fn is_current(&self) -> bool {
        const REJECT_AFTER: Duration = Duration::from_secs(180);
        self.last_handshake.is_some_and(|age| age < REJECT_AFTER)
    }
}

#[derive(Debug, Clone, Copy)]
struct Leaver {
    request: Uuid,
    key: Option<PublicKey>,
}

// --- [NETWORKS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub id: Uuid,
    pub ranges: NEBTreeSet<Ipv4Net>,
    pub port: NonZero<u16> = NonZero::new(51820).unwrap(),
    pub mtu: NonZero<u16> = NonZero::new(1280).unwrap(),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{range}` has no free address for `{member}`")]
pub struct RangeFull {
    pub range: Ipv4Net,
    pub member: String,
}

#[derive(Debug, Clone)]
pub struct Network {
    settings: Settings,
    interface: String,
    members: BTreeMap<String, Member>,
    addresses: BTreeMap<String, NEBTreeSet<Ipv4Addr>>,
    routing: Routing,
}

impl Network {
    pub fn new(settings: Settings, members: impl IntoIterator<Item = Member>, reserved: &BTreeMap<String, NEBTreeSet<Ipv4Addr>>) -> Result<Self, RangeFull> {
        let members = members.into_iter().map(|member| (member.host.id.clone(), member)).collect::<BTreeMap<_, _>>();
        let numbered = settings.ranges.iter().map(|range| assign(*range, members.keys(), reserved)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let numbered = numbered.into_iter().into_grouping_map().collect::<BTreeSet<_>>().into_iter();
        let assigned = numbered.filter_map(|(name, addresses)| Some((name.clone(), NEBTreeSet::try_from_set(addresses)?)));
        let addresses = reserved.iter().map(|(name, addresses)| (name.clone(), addresses.clone())).chain(assigned).collect();
        let interface = format!("wg{:012x}", settings.id.as_u128() & 0xFFFF_FFFF_FFFF);
        let routing = Routing::new(&members);
        Ok(Self { settings, interface, members, addresses, routing })
    }

    // --- [PLANNING]

    #[must_use]
    pub const fn addresses(&self) -> &BTreeMap<String, NEBTreeSet<Ipv4Addr>> { &self.addresses }

    #[must_use]
    pub fn peers(&self, name: &str) -> BTreeMap<&str, Peer> { self.routing.peers(name) }

    pub fn relayed(&self) -> impl Iterator<Item = (&str, [&str; 2])> { self.routing.relayed() }

    #[must_use]
    pub fn callers(&self, name: &str) -> BTreeSet<&str> {
        let dialed = self.routing.dialed().collect::<BTreeSet<_>>();
        dialed.iter().filter(|&&(from, to)| to == name && !dialed.contains(&(to, from))).map(|&(from, _)| from).collect()
    }

    #[must_use]
    pub fn admissions(&self, name: &str) -> BTreeSet<Admission> {
        let port = self.settings.port.get();
        self.routing.callers(name).into_iter().map(|source| Admission { source, protocol: Protocol::Udp, ports: port..=port }).collect()
    }

    // --- [CONNECTIONS]

    #[must_use]
    pub async fn connect(&self) -> BTreeMap<String, MeshError> {
        let (unheard, unjoined) = self.distribute(None).await;
        unheard.into_iter().chain(unjoined).collect()
    }

    pub async fn contacts(&self, name: &str) -> Result<BTreeMap<PublicKey, Contact>, MeshError> { Ok(self.device(self.machine(name)?).contacts().await?) }

    pub async fn unreached(&self, within: Duration) -> BTreeMap<&str, BTreeSet<&str>> {
        let deadline = Deadline::after(within);
        let settle = async || {
            let unreached = self.silent().await;
            Ok(if unreached.is_empty() { ControlFlow::Break(unreached) } else { ControlFlow::Continue(Pending { reason: unreached, after: None }) })
        };
        match self.silent().await {
            unreached if unreached.is_empty() => unreached,
            first => {
                let (Ok(unreached) | Err(unreached)) = deadline.poll(settle, |last| last.unwrap_or(first)).await;
                unreached
            }
        }
    }

    async fn silent(&self) -> BTreeMap<&str, BTreeSet<&str>> {
        let joined = self.members.iter().filter_map(|(name, member)| Some((name.as_str(), member.key?, member.machine.as_ref()?)));
        let read = join_all(joined.map(async |(name, key, machine)| Some((name, (key, self.device(machine).contacts().await.ok()?))))).await;
        let read = read.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let hears = |one: &str, other: &str| read.get(one).zip(read.get(other)).is_none_or(|((_, contacts), (key, _))| contacts.get(key).is_some_and(Contact::is_current));
        let silent = self.routing.dialed().filter(|(from, to)| !hears(from, to) && !hears(to, from)).map(|(from, to)| (to, from));
        silent.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect()
    }

    async fn distribute(&self, leaver: Option<Leaver>) -> (BTreeMap<String, MeshError>, BTreeMap<String, MeshError>) {
        let key = leaver.and_then(|leaver| leaver.key);
        let asked = self.members.iter().filter(|(_, member)| key.is_none() || member.key != key);
        let answers = join_all(asked.map(async |(name, member)| (name.as_str(), member.key, self.registered(name).boxed().await))).await;
        let joined = answers.iter().filter_map(|(name, recorded, answer)| {
            let (request, keys) = match answer {
                Ok(Some((registration, keys))) => (Some(registration.request), *keys),
                Ok(None) => return None,
                Err(_) => (None, Keys { current: (*recorded)?, next: None }),
            };
            let is_leaving = leaver.is_some_and(|leaver| request == Some(leaver.request)) || key == Some(keys.current);
            (!is_leaving).then_some((*name, keys))
        });
        let joined = joined.collect::<BTreeMap<_, _>>();
        let outcomes = answers.into_iter().map(async |(name, _, answer)| match answer {
            Ok(Some(_)) if joined.contains_key(name) => (name, self.configure(name, &joined).boxed().await),
            Ok(Some(_)) => (name, Ok(())),
            Ok(None) => (name, Err(MeshError::Absent { member: name.to_owned() })),
            Err(error) => (name, Err(error)),
        });
        let failures = join_all(outcomes).await.into_iter().filter_map(|(name, outcome)| Some((name.to_owned(), outcome.err()?)));
        failures.partition(|(name, _)| joined.contains_key(name.as_str()))
    }

    async fn registered(&self, name: &str) -> Result<Option<(Registration, Keys)>, MeshError> { Ok(self.device(self.machine(name)?).registered().await?) }

    fn configure<'call>(&'call self, name: &'call str, joined: &'call BTreeMap<&str, Keys>) -> BoxFuture<'call, Result<(), MeshError>> {
        Box::pin(async move {
            let addresses = |member: &str| self.addresses.get(member).filter(|_| joined.contains_key(member)).into_iter().flatten().copied();
            let sections = self.routing.peers(name).into_iter().filter_map(|(peer, route)| Some((joined.get(peer)?, route)));
            let sections = sections.flat_map(|(&Keys { current, next }, Peer { endpoint, carries })| {
                let endpoint = endpoint.and_then(|endpoint| endpoint.address).map(|address| SocketAddr::new(address, self.settings.port.get()));
                let carried = carries.iter().flat_map(|member| addresses(member)).collect();
                let next = next.map(|key| PeerSection { key, endpoint, keeps_alive: false, addresses: BTreeSet::new() });
                iter::once(PeerSection { key: current, endpoint, keeps_alive: endpoint.is_some(), addresses: carried }).chain(next)
            });
            let relayed = self.routing.relayed().filter(|(relay, _)| *relay == name).flat_map(|(_, pair)| pair).flat_map(addresses);
            let connections = Connections { peers: sections.collect(), relayed: relayed.collect() };
            self.device(self.machine(name)?).configure(&self.interface_section(name)?, Some(&connections)).await
        })
    }

    // --- [KEY_CHANGES]

    pub async fn change_key(&self, membership: &Membership) -> Result<KeyChange<'_>, MeshError> {
        let device = self.device(self.machine(&membership.name)?);
        let (_, keys) = device.registered().await?.ok_or_else(|| MeshError::Absent { member: membership.name.clone() })?;
        if PublicKey::try_from(membership) == Ok(keys.current) {
            device.prepare_key().await?;
        }
        let (unheard, _) = self.distribute(None).await;
        Ok(KeyChange { network: self, membership: membership.clone(), unheard })
    }

    // --- [LOOKUPS]

    fn machine(&self, name: &str) -> Result<&Machine, MeshError> {
        let member = self.members.get(name).ok_or_else(|| MeshError::Undeclared { member: name.to_owned() })?;
        member.machine.as_ref().ok_or_else(|| MeshError::Unreachable { member: name.to_owned() })
    }

    fn device(&self, machine: &Machine) -> Device<'_> { Device::new(machine, &self.interface) }

    fn ranges(&self) -> BTreeSet<IpNet> { self.settings.ranges.iter().copied().map(IpNet::from).collect() }

    fn assigned(&self, name: &str) -> Result<&NEBTreeSet<Ipv4Addr>, MeshError> {
        self.addresses.get(name).filter(|_| self.members.contains_key(name)).ok_or_else(|| MeshError::Undeclared { member: name.to_owned() })
    }

    fn interface_section(&self, name: &str) -> Result<InterfaceSection, MeshError> {
        let Settings { ranges, port, mtu, .. } = &self.settings;
        let addresses = self.assigned(name)?.iter().filter_map(|address| {
            let range = ranges.iter().find(|range| range.contains(address))?;
            Some(Ipv4Net::new_assert(*address, range.prefix_len()))
        });
        Ok(InterfaceSection { port: *port, mtu: *mtu, addresses: addresses.collect() })
    }
}

#[async_trait]
impl Driver for Network {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> {
        let relays = self.routing.unconnected().map(|[one, other]| Prerequisite::Unconnected { one: one.to_owned(), other: other.to_owned() });
        Ok(relays.chain(self.routing.unidentified().map(|member| Prerequisite::Egress(member.to_owned()))).collect())
    }

    fn isolation(&self, _: &Membership) -> Isolation { Isolation { interface: self.interface.clone(), addresses: self.ranges(), ranges: BTreeSet::new() } }

    async fn enroll(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let Enrollment { request, name, within } = *enrollment;
        let (device, interface) = (self.device(machine), self.interface_section(name)?);
        machine.ensure_program("wg", "wireguard-tools", within).await?;
        let key = device.register(&Registration { name: name.to_owned(), request }).await?;
        device.configure(&interface, None).await?;
        let addresses = self.assigned(name)?.nonempty_iter().copied().map(IpAddr::V4).collect();
        Ok(Membership { member: reference(key, request), name: name.to_owned(), interface: self.interface.clone(), addresses, ranges: self.ranges() })
    }

    async fn observe(&self, machine: &Machine) -> Result<Presence, MeshError> {
        let Some((Registration { name, request }, keys)) = self.device(machine).registered().await? else { return Ok(Presence::Absent) };
        let interface = Interface::observe(machine).await?.into_iter().find(|interface| interface.name == self.interface);
        let addresses = interface.and_then(|interface| NEBTreeSet::try_from_set(interface.addresses.iter().map(|address| address.network.addr()).collect()));
        let member = reference(keys.current, request);
        Ok(match addresses {
            Some(addresses) => Presence::Attached(Membership { member, name, interface: self.interface.clone(), addresses, ranges: self.ranges() }),
            None => Presence::Detached { member: Some(member), reason: Detachment::Stopped },
        })
    }

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let device = machine.map(|machine| self.device(machine));
        let registered = match &device {
            Some(device) => device.registered().await?.filter(|(registration, _)| registration.request == request),
            None => None,
        };
        let key = match (member, &registered) {
            (Some(member), _) => Some(member.identity.id.parse::<PublicKey>().map_err(|_| MeshError::Undeclared { member: member.identity.id.clone() })?),
            (None, registered) => registered.as_ref().map(|(_, keys)| keys.current),
        };
        let (unheard, _) = self.distribute(Some(Leaver { request, key })).await;
        if let (Some(device), Some(_)) = (device, registered) {
            device.remove().await?;
        }
        Ok(Departure { unheard, ..Departure::default() })
    }
}

// --- [KEY_CHANGES]

#[derive(Debug)]
#[must_use = "the former key stays in use until `complete`"]
pub struct KeyChange<'network> {
    network: &'network Network,
    membership: Membership,
    pub unheard: BTreeMap<String, MeshError>,
}

#[derive(Debug)]
#[must_use]
pub struct ChangedKey {
    pub membership: Membership,
    pub unheard: BTreeMap<String, MeshError>,
}

impl KeyChange<'_> {
    pub async fn complete(self) -> Result<ChangedKey, MeshError> {
        let Self { network, membership, .. } = self;
        let key = network.device(network.machine(&membership.name)?).switch_key().await?;
        let (unheard, _) = network.distribute(None).await;
        let member = ObjectReference { identity: identity(key), ..membership.member };
        Ok(ChangedKey { membership: Membership { member, ..membership }, unheard })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REFERENCES]

fn identity(key: PublicKey) -> Identity { Identity { id: key.to_string(), immutable: key.to_string() } }

fn reference(key: PublicKey, request: Uuid) -> ObjectReference { ObjectReference::new::<crate::peers::Peer>(identity(key), Some(request)) }

// --- [ADDRESSES]

#[must_use]
pub fn free_range(network: Uuid, occupied: &BTreeSet<IpNet>) -> Option<Ipv4Net> {
    const PRIVATE: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(10, 0, 0, 0), 8);
    let ranges = PRIVATE.subnets(24).ok()?;
    let [.., high, low] = network.into_bytes();
    let first = usize::from(u16::from_be_bytes([high, low]));
    let is_free = |range: &Ipv4Net| occupied.iter().all(|other| !other.contains(&IpNet::from(*range)) && !IpNet::from(*range).contains(other));
    ranges.skip(first).chain(ranges.take(first)).find(is_free)
}

fn assign<'name>(range: Ipv4Net, names: impl Iterator<Item = &'name String>, reserved: &BTreeMap<String, NEBTreeSet<Ipv4Addr>>) -> Result<Vec<(&'name String, Ipv4Addr)>, RangeFull> {
    let holders = reserved.iter().flat_map(|(name, addresses)| addresses.iter().map(move |address| (*address, name))).collect::<BTreeMap<_, _>>();
    let mut free = range.hosts().filter(|address| !holders.contains_key(address));
    let numbered = names.map(|name| {
        let current = reserved.get(name).into_iter().flatten().find(|address| range.contains(*address) && holders.get(*address) == Some(&name));
        current.copied().or_else(|| free.next()).map(|address| (name, address)).ok_or_else(|| RangeFull { range, member: name.clone() })
    });
    numbered.collect()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use routing::Peer;
