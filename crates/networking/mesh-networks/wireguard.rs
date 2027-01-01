use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::{BoxFuture, FutureExt, join_all};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, ObjectReference, Pending};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::Interface;
use zirbana_reachability::networks::Host;
use zirbana_reachability::rules::overlap;

use self::device::{Device, Registration};
use self::routing::Routes;
use crate::isolation::Isolation;
use crate::mesh::{Departure, Detachment, Driver, Enrollment, Membership, MeshError, Prerequisite};

// --- [MODULES] -------------------------------------------------------------------------

mod device;
mod routing;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERS]

#[derive(Debug, Clone)]
pub struct Member {
    pub host: Host<String>,
    pub identity: Option<Identity>,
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
    pub fn is_current(&self) -> bool {
        const REJECT_AFTER: Duration = Duration::from_secs(180);
        self.last_handshake.is_some_and(|age| age < REJECT_AFTER)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence<'network> {
    pub outdated: BTreeSet<&'network str>,
    pub unreached: BTreeMap<&'network str, BTreeSet<&'network str>>,
}

// --- [SETTINGS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub id: Uuid,
    pub ranges: NEBTreeSet<Ipv4Net>,
    pub port: NonZero<u16> = NonZero::new(51820).unwrap(),
    pub mtu: NonZero<u16> = NonZero::new(1280).unwrap(),
}

impl Settings {
    pub fn assign<'name>(&self, members: impl IntoIterator<Item = &'name str>, reserved: &BTreeMap<Ipv4Addr, String>) -> Result<BTreeMap<Ipv4Addr, String>, RangeFull> {
        let members = members.into_iter().collect::<BTreeSet<_>>();
        let assigned = self.ranges.iter().map(|&range| {
            let held = reserved.iter().rev().filter(|(address, _)| range.contains(*address)).map(|(address, member)| (member.as_str(), *address)).collect::<BTreeMap<_, _>>();
            let mut free = range.hosts().filter(|address| !reserved.contains_key(address));
            let numbered = members.iter().map(|&member| {
                let address = held.get(member).copied().or_else(|| free.next());
                address.map(|address| (address, member.to_owned())).ok_or_else(|| RangeFull { range, member: member.to_owned() })
            });
            numbered.collect::<Result<Vec<_>, _>>()
        });
        let assigned = assigned.flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let others = reserved.iter().filter(|(_, holder)| !members.contains(holder.as_str()));
        Ok(others.map(|(address, holder)| (*address, holder.clone())).chain(assigned).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{range}` has no free address for `{member}`")]
pub struct RangeFull {
    pub range: Ipv4Net,
    pub member: String,
}

// --- [NETWORKS]

#[derive(Debug, Clone)]
pub struct Network {
    settings: Settings,
    interface: String,
    members: BTreeMap<String, Member>,
    addresses: BTreeMap<Ipv4Addr, String>,
    routes: Routes,
}

impl Network {
    pub fn new(settings: Settings, members: impl IntoIterator<Item = Member>, reserved: &BTreeMap<Ipv4Addr, String>) -> Result<Self, RangeFull> {
        let members = members.into_iter().map(|member| (member.host.id.clone(), member)).collect::<BTreeMap<_, _>>();
        let addresses = settings.assign(members.keys().map(String::as_str), reserved)?;
        let (interface, routes) = (format!("wg{:012x}", settings.id.as_u128() & 0xFFFF_FFFF_FFFF), routing::routes(&members));
        Ok(Self { settings, interface, members, addresses, routes })
    }

    pub const fn addresses(&self) -> &BTreeMap<Ipv4Addr, String> { &self.addresses }

    pub fn member(&self, name: &str) -> Option<&Member> { self.members.get(name) }

    pub async fn connect(&self) -> BTreeMap<String, MeshError> {
        let (unheard, unjoined) = self.distribute(None, None).await;
        unheard.into_iter().chain(unjoined).collect()
    }

    pub async fn contacts(&self, name: &str) -> Result<BTreeMap<Identity, Contact>, MeshError> { Ok(self.device(name)?.contacts().await?) }

    pub async fn evidence(&self, within: Duration) -> Evidence<'_> {
        let deadline = Deadline::after(within);
        let first = self.current_evidence().await;
        let settle = async || {
            let evidence = self.current_evidence().await;
            Ok(if evidence.unreached.is_empty() { ControlFlow::Break(evidence) } else { ControlFlow::Continue(Pending { reason: evidence, after: None }) })
        };
        let (Ok(evidence) | Err(evidence)) = if first.unreached.is_empty() { Ok(first) } else { deadline.poll(settle, |last| last.unwrap_or(first)).await };
        evidence
    }

    pub async fn change_key(&self, membership: &Membership) -> Result<KeyChange<'_>, MeshError> {
        let device = self.device(&membership.name)?;
        let Registration { keys, .. } = device.registered().await?.ok_or_else(|| MeshError::detached(&membership.name, None, Detachment::Absent))?;
        if membership.member.identity == *keys.first() {
            device.prepare_key().await?;
        }
        let (unheard, _) = self.distribute(None, None).await;
        Ok(KeyChange { network: self, membership: membership.clone(), unheard })
    }

    fn ranges(&self) -> BTreeSet<IpNet> { self.settings.ranges.iter().copied().map(IpNet::from).collect() }

    fn device(&self, name: &str) -> Result<Device<'_>, MeshError> {
        let member = self.members.get(name).ok_or_else(|| MeshError::Undeclared { host: name.to_owned() })?;
        let machine = member.machine.as_ref().ok_or_else(|| MeshError::Unreachable { host: name.to_owned() })?;
        Ok(Device::new(machine, &self.interface))
    }

    fn configuration(&self, name: &str) -> Result<Vec<String>, MeshError> {
        let Settings { ranges, port, mtu, .. } = &self.settings;
        self.members.contains_key(name).ok_or_else(|| MeshError::Undeclared { host: name.to_owned() })?;
        let assigned = self.addresses.iter().filter(|(_, holder)| *holder == name);
        let assigned = assigned.filter_map(|(address, _)| Some(format!("{address}/{}", ranges.iter().find(|range| range.contains(address))?.prefix_len())));
        Ok([port.to_string(), mtu.to_string()].into_iter().chain(assigned).collect())
    }

    async fn registered(&self, name: &str) -> Result<Option<Registration>, MeshError> { Ok(self.device(name)?.registered().await?) }

    async fn current_evidence(&self) -> Evidence<'_> {
        let joined = self.members.iter().filter_map(|(name, member)| Some((name.as_str(), member.identity.as_ref()?, member.machine.as_ref()?)));
        let read = join_all(joined.map(async |(name, key, machine)| (name, (key, Device::new(machine, &self.interface).contacts().await.ok())))).await;
        let read = read.into_iter().collect::<BTreeMap<_, _>>();
        let contacts = |name: &str| read.get(name).and_then(|(_, contacts)| contacts.as_ref());
        let is_current = |name: &str| {
            let expected = self.peers(name).keys().filter_map(|peer| self.members.get(*peer)?.identity.as_ref()).collect::<BTreeSet<_>>();
            contacts(name).is_some_and(|contacts| contacts.keys().eq(expected))
        };
        let hears = |one: &str, other: &str| {
            let known = contacts(one).zip(read.get(other).filter(|(_, contacts)| contacts.is_some()));
            known.is_none_or(|(contacts, (key, _))| contacts.get(*key).is_some_and(Contact::is_current))
        };
        let silent = self.dialed().filter(|(from, to)| !hears(from, to) && !hears(to, from)).map(|(from, to)| (to, from));
        Evidence { outdated: read.keys().copied().filter(|name| !is_current(name)).collect(), unreached: silent.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect() }
    }

    async fn distribute(&self, leaving: Option<Uuid>, key: Option<&Identity>) -> (BTreeMap<String, MeshError>, BTreeMap<String, MeshError>) {
        let asked = self.members.iter().filter(|(_, member)| key.is_none() || member.identity.as_ref() != key);
        let answers = join_all(asked.map(async |(name, member)| (name.as_str(), member.identity.clone(), self.registered(name).boxed().await))).await;
        let joined = answers.iter().filter_map(|(name, recorded, answer)| {
            let keys = match answer {
                Ok(Some(Registration { request, keys, .. })) => (leaving != Some(*request)).then(|| keys.clone()),
                Ok(None) => None,
                Err(_) => recorded.clone().map(NEVec::new),
            }?;
            (key != Some(keys.first())).then_some((*name, keys))
        });
        let joined = joined.collect::<BTreeMap<_, _>>();
        let outcomes = answers.into_iter().map(async |(name, _, answer)| match answer {
            Ok(Some(_)) if joined.contains_key(name) => (name, self.configure(name, &joined).await),
            Ok(Some(_)) => (name, Ok(())),
            Ok(None) => (name, Err(MeshError::detached(name, None, Detachment::Absent))),
            Err(error) => (name, Err(error)),
        });
        let failures = join_all(outcomes).await.into_iter().filter_map(|(name, outcome)| Some((name.to_owned(), outcome.err()?)));
        failures.partition(|(name, _)| joined.contains_key(name.as_str()))
    }

    fn configure<'call>(&'call self, name: &'call str, joined: &'call BTreeMap<&str, NEVec<Identity>>) -> BoxFuture<'call, Result<(), MeshError>> {
        const KEEPALIVE_SECONDS: u16 = 25;
        let holders = self.addresses.iter().map(|(address, holder)| (holder.as_str(), *address)).filter(|(holder, _)| joined.contains_key(holder)).into_group_map();
        let addresses = |member: &str| holders.get(member).into_iter().flatten().copied();
        let sections = self.peers(name).into_iter().filter_map(|(peer, route)| Some((joined.get(peer)?, route))).map(|(keys, Peer { endpoint, carries })| {
            let endpoint = endpoint.map(|address| SocketAddr::new(address, self.settings.port.get()));
            let dialed = endpoint.map_or_default(|endpoint| format!("Endpoint = {endpoint}\n"));
            let kept = endpoint.map_or_default(|_| format!("PersistentKeepalive = {KEEPALIVE_SECONDS}\n"));
            let carried = carries.iter().flat_map(|member| addresses(member)).format_with("", |address, line| line(&format_args!("AllowedIPs = {address}/32\n"))).to_string();
            let next = keys.iter().skip(1).format_with("", |key, line| line(&format_args!("\n[Peer]\nPublicKey = {}\n{dialed}", key.id)));
            format!("\n[Peer]\nPublicKey = {}\n{carried}{dialed}{kept}{next}", keys.first().id)
        });
        let peers = sections.format("").to_string();
        let relayed = self.relayed().filter(|(relay, _)| *relay == name).flat_map(|(_, pair)| pair).flat_map(addresses).collect::<BTreeSet<_>>();
        Box::pin(async move {
            let device = self.device(name)?;
            device.start(self.configuration(name)?, [("peers", peers), ("relay.nft", device.relay(&relayed))]).await
        })
    }
}

#[async_trait]
impl Driver for Network {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> {
        let unconnected = self.unconnected().map(|[one, other]| Prerequisite::Unconnected { one: one.to_owned(), other: other.to_owned() });
        let unidentified = self.routes.iter().filter(|(_, reached)| reached.values().any(|route| route.from.is_none()));
        Ok(unconnected.chain(unidentified.map(|(member, _)| Prerequisite::Egress(member.clone()))).collect())
    }

    async fn enroll(&self, machine: &Machine, Enrollment { request, name, within }: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let (device, interface) = (Device::new(machine, &self.interface), self.configuration(name)?);
        machine.ensure_program("wg", "wireguard-tools", *within).await?;
        device.register(name, *request).await?;
        device.start(interface, []).await?;
        self.observe(machine).await
    }

    async fn observe(&self, machine: &Machine) -> Result<Membership, MeshError> {
        let detached = |member, reason| MeshError::detached(machine.host(), member, reason);
        let Registration { name, request, keys } = Device::new(machine, &self.interface).registered().await?.ok_or_else(|| detached(None, Detachment::Absent))?;
        let member = ObjectReference::new::<crate::peers::Peer>(keys.first().clone(), Some(request));
        let interface = Interface::observe(machine).await?.into_iter().find(|interface| interface.name == self.interface);
        match interface.and_then(|interface| NEBTreeSet::try_from_set(interface.addresses.iter().map(|address| address.ip).collect())) {
            Some(addresses) => Ok(Membership { member, name, interface: self.interface.clone(), addresses, ranges: self.ranges() }),
            None => Err(detached(Some(member), Detachment::Stopped)),
        }
    }

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let device = machine.map(|machine| Device::new(machine, &self.interface));
        let registered = match &device {
            Some(device) => device.registered().await?.filter(|registration| registration.request == request),
            None => None,
        };
        let key = member.map(|member| &member.identity).or_else(|| registered.as_ref().map(|registration| registration.keys.first()));
        let (unheard, _) = self.distribute(Some(request), key).await;
        if let Some(device) = device.filter(|_| registered.is_some()) {
            device.remove().await?;
        }
        Ok(Departure { unheard, ..Departure::default() })
    }

    fn isolation(&self, _: &Membership) -> Isolation { Isolation { interface: self.interface.clone(), addresses: self.ranges(), ranges: BTreeSet::new() } }
}

#[derive(Debug)]
#[must_use = "the former key stays in use until `complete`"]
pub struct KeyChange<'network> {
    network: &'network Network,
    pub membership: Membership,
    pub unheard: BTreeMap<String, MeshError>,
}

impl KeyChange<'_> {
    pub async fn complete(self) -> Result<Self, MeshError> {
        let Self { network, membership, .. } = self;
        let identity = network.device(&membership.name)?.switch_key().await?;
        let (unheard, _) = network.distribute(None, None).await;
        let member = ObjectReference { identity, ..membership.member };
        Ok(Self { network, membership: Membership { member, ..membership }, unheard })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn free_range(network: Uuid, occupied: &BTreeSet<IpNet>) -> Option<Ipv4Net> {
    const PRIVATE: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(10, 0, 0, 0), 8);
    let ranges = PRIVATE.subnets(24).ok()?;
    let [.., high, low] = network.into_bytes();
    let first = usize::from(u16::from_be_bytes([high, low]));
    let is_free = |range: &Ipv4Net| !occupied.iter().any(|other| overlap(other, &IpNet::from(*range)));
    ranges.skip(first).chain(ranges.take(first)).find(is_free)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use routing::Peer;
