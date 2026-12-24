use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;

use bollard::models::Volume;
use itertools::Itertools;
use jiff::Timestamp;
use rand::distr::{Alphabetic, Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use rustix::io::Errno;
use rustix::net::sockopt::set_socket_reuseaddr;
use rustix::net::{SocketAddrAny, SocketType, bind};
use secrecy::SecretString;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as, skip_serializing_none};
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::machine::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Route;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Routing, ServiceEngine, interface, requirements};
use zirbana_placement::services::NativeNames;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::record::Record as Requests;

use crate::RecordError;
use crate::development::checkouts::Checkout;
use crate::state::Exposed;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Identified<const KIND: Kind>;

impl<const KIND: Kind> SerializeAs<Name> for Identified<KIND> {
    fn serialize_as<S: Serializer>(source: &Name, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&format_args!("{KIND}:{source}")) }
}

impl<'de, const KIND: Kind> DeserializeAs<'de, Name> for Identified<KIND> {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Name, D::Error> { Id::<KIND>::deserialize(deserializer).map(|id| id.name().clone()) }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Deployed {
    #[serde_as(as = "MapPreventDuplicates<Identified<{ Kind::Machine }>, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, Identified<{ Kind::Machine }>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub volumes: BTreeMap<Name, Name>,
    #[serde(skip_serializing_if = "Record::is_empty")]
    pub record: Record,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Box<Environment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout: Option<Checkout>,
}

impl Deployed {
    pub(crate) fn split(self) -> BTreeMap<Address, Self> {
        let Self { hosts, volumes, record, declared, checkout } = self;
        let hosts = hosts.into_iter().map(|(name, held)| (Segment::Machine(name.clone()).into(), Self { hosts: BTreeMap::from([(name, held)]), ..Self::default() }));
        let volumes = volumes.into_iter().map(|(name, held)| (record.address(&name), Self { volumes: BTreeMap::from([(name, held)]), ..Self::default() })).collect::<Vec<_>>();
        let instances = record.instances.into_iter().map(|(name, held)| (held.address(&name), Self { record: Record { instances: BTreeMap::from([(name, held)]) }, ..Self::default() }));
        let environment = Self { declared, checkout, ..Self::default() };
        hosts.chain(volumes).chain(instances).chain([(Segment::Release.into(), environment)]).fold(BTreeMap::new(), |mut parts, (target, part)| {
            parts.entry(target).or_insert_with(Self::default).join(part);
            parts
        })
    }

    pub(crate) fn join(&mut self, Self { hosts, volumes, record, declared, checkout }: Self) {
        self.hosts.extend(hosts);
        self.volumes.extend(volumes);
        self.record.instances.extend(record.instances);
        self.declared = declared.or_else(|| self.declared.take());
        self.checkout = checkout.or_else(|| self.checkout.take());
    }

    pub(crate) fn declaration(&self, records: &BTreeMap<Address, Requests<Address>>, current: &Environment) -> Environment {
        let live = |address: &Address| records.get(address).is_some_and(|record| !record.is_vacant());
        let prior = self.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(current.id.clone()));
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<Vec<_>>();
        let held = |asset: Asset<'_>| current.assets().all(|stated| stated.address() != asset.address()) && (live(&asset.address()) || sources.contains(&asset.address()));
        let assets = prior.assets().filter(|asset| held(*asset)).collect::<Vec<_>>();
        let needed = |id: &Id<{ Kind::Machine }>| live(&id.into()) || self.hosts.contains_key(id.name()) || assets.iter().any(|asset| asset.machine() == Some(id));
        let machines = prior.machines.iter().filter(|machine| needed(&machine.id) && current.machines.iter().all(|stated| stated.id != machine.id));
        let networks = prior.networks.iter().filter(|network| live(&(&network.id).into()) && current.networks.iter().all(|stated| stated.id != network.id));
        let zoned = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        let zone = current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into())));
        let published = records.iter().any(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel]));
        let routes = prior.routes.iter().filter(|route| published && zoned.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge))).cloned().collect::<Vec<_>>();
        Environment {
            networks: current.networks.iter().chain(networks).cloned().collect(),
            machines: current.machines.iter().chain(machines).cloned().collect(),
            disks: current.disks.iter().chain(prior.disks.iter().filter(|disk| held(Asset::Disk(disk)))).cloned().collect(),
            snapshots: current.snapshots.iter().chain(prior.snapshots.iter().filter(|snapshot| held(Asset::Snapshot(snapshot)))).cloned().collect(),
            addresses: current.addresses.iter().chain(prior.addresses.iter().filter(|address| held(Asset::Address(address)))).cloned().collect(),
            images: current.images.iter().chain(prior.images.iter().filter(|image| held(Asset::Image(image)))).cloned().collect(),
            routes: zoned.into_iter().chain(routes).collect(),
            zone,
            ..Environment::new(current.id.clone())
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

impl Record {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.instances.is_empty() }

    pub(crate) fn address(&self, name: &Name) -> Address { self.instances.get(name).map_or_else(|| Segment::Instance(name.clone()).into(), |held| held.address(name)) }

    pub(crate) fn home(&self, owner: &Address) -> Option<(&Name, &str)> {
        self.instances.iter().find_map(|(name, held)| {
            let ownership = held.ownership.as_deref().filter(|held| is_durable(held.category, held.engine))?;
            Some((name, ownership.shares.iter().find(|(_, share)| *share == owner)?.0.as_str()))
        })
    }

    pub(crate) fn proxied(&self) -> impl Iterator<Item = &Name> {
        self.instances.iter().filter(|(_, held)| held.ownership.as_ref().is_some_and(|held| interface(held.category).routing == Routing::Proxied)).map(|(name, _)| name)
    }

    pub(crate) fn native(&self) -> NativeNames {
        let owned = self.instances.iter().filter_map(|(name, held)| Some((name, held.ownership.as_deref()?)));
        let instances = owned.clone().flat_map(|(name, held)| match &held.declared {
            Some(id) => vec![(id.into(), name.clone())],
            None => held.shares.values().map(|owner| (owner.clone(), name.clone())).collect(),
        });
        let resources = owned.flat_map(|(_, held)| held.shares.iter().map(|(native, owner)| (owner.clone(), native.clone())));
        NativeNames { instances: instances.collect(), resources: resources.collect() }
    }

    pub(crate) fn stored<'record>(&'record self, name: &'record Name) -> Result<InstanceRecord<'record>, PlanError> {
        self.instances.get(name).map(|instance| InstanceRecord { name, instance }).ok_or_else(|| PlanError::unrecorded(name))
    }

    pub(crate) fn place<'part, P: 'part>(mut self, placed: impl IntoIterator<Item = (&'part zirbana_placement::services::Instance<P>, ServiceEngine)>) -> (Self, Vec<(Address, RecordError)>) {
        let placed = placed.into_iter().collect::<Vec<_>>();
        let stored = self.instances.iter().filter_map(|(name, held)| Some((name, held.ownership.as_deref().filter(|held| is_durable(held.category, held.engine))?))).collect::<BTreeMap<_, _>>();
        let holders = stored.iter().flat_map(|(&name, held)| held.shares.iter().map(move |(native, owner)| (owner, (name, native.as_str())))).collect::<BTreeMap<_, _>>();
        let refused = placed.iter().filter_map(|&(instance, requested)| {
            let (name, held) = (instance.name(), stored.get(instance.name()).copied());
            let changed = held
                .filter(|held| (held.category, held.engine, held.declared.as_ref()) != (instance.category, requested, instance.declared.as_ref()))
                .map(|Ownership { category, engine, declared, .. }| format!("{name} already belongs to a {} {engine} instance of {category}", if declared.is_some() { "declared" } else { "derived" }));
            let claimed = instance.shares.iter().flat_map(|share| {
                let (native_name, owner) = (&share.native_name, &share.owner);
                let taken = held.and_then(|held| held.shares.get(native_name)).filter(|&held| held != owner).map(|held| format!("{name}/{native_name} belongs to {held}, requested by {owner}"));
                let moved = holders.get(owner).filter(|&&(holder, _)| holder != name).map(|(holder, _)| format!("{owner} is stored on {holder}, requested on {name}"));
                let other = holders.get(owner).filter(|&&(holder, native)| holder == name && native != share.object());
                let other = other.map(|(_, native)| format!("{owner} holds {native}, which this environment manages, and the declaration states {}. Delete the data at {owner} first", share.object()));
                [taken.filter(|_| !share.is_read()), moved, other].into_iter().flatten()
            });
            Some((instance.address(), RecordError::retained(changed.into_iter().chain(claimed)).err()?))
        });
        let refused = refused.collect::<Vec<_>>();
        let accepted = placed.into_iter().filter(|(instance, _)| refused.iter().all(|(address, _)| *address != instance.address()));
        accepted.for_each(|(instance, engine)| {
            let held = &mut self.instances.entry(instance.name().clone()).or_default().ownership;
            let earlier = held.take_if(|held| is_durable(held.category, held.engine));
            let ownership = held.insert(earlier.unwrap_or_else(|| Box::new(Ownership { category: instance.category, engine, declared: instance.declared.clone(), shares: BTreeMap::new() })));
            ownership.shares.retain(|_, owner| !instance.shares.iter().any(|share| share.is_read() && share.owner == *owner));
            ownership.shares.extend(instance.shares.iter().filter(|share| !share.is_read()).map(|share| (share.native_name.clone(), share.owner.clone())));
        });
        (self, refused)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ownership {
    category: ServiceKind,
    pub(crate) engine: ServiceEngine,
    declared: Option<Id<{ Kind::Instance }>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub(crate) shares: BTreeMap<String, Address>,
}

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<Generated, SecretString>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, ShareCredentials>,
    pub postgres: Option<Box<Installation>>,
    pub system_identifier: Option<u64>,
    pub volume_created_at: Option<Timestamp>,
    pub ownership: Option<Box<Ownership>>,
}

impl Instance {
    fn address(&self, name: &Name) -> Address { self.ownership.as_ref().and_then(|held| held.declared.as_ref()).map_or_else(|| Segment::Instance(name.clone()).into(), Address::from) }

    #[must_use]
    pub fn volume_conflict(&self, volume: &str, observed: Option<&Volume>) -> Option<String> {
        match (observed.map(created), self.volume_created_at) {
            (None, recorded) => (recorded.is_some() || self.system_identifier.is_some()).then(|| format!("retained volume {volume} is missing")),
            (Some(None), Some(expected)) => Some(format!("retained volume {volume} has no creation timestamp to match {expected}")),
            (Some(Some(observed)), Some(expected)) if observed != expected => Some(format!("retained volume {volume} was created at {observed}, expected {expected}")),
            (Some(_), _) => None,
        }
    }

    #[must_use]
    pub fn share_secret(&self, share: &str, field: Generated) -> Option<&SecretString> {
        match (self.shares.get(share)?, field) {
            (ShareCredentials::Login { password }, Generated::Password) => Some(password),
            (ShareCredentials::Key { id, .. }, Generated::AccessKeyId) => Some(id),
            (ShareCredentials::Key { secret, .. }, Generated::SecretAccessKey) => Some(secret),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InstanceRecord<'record> {
    pub(crate) name: &'record Name,
    pub(crate) instance: &'record Instance,
}

impl<'record> InstanceRecord<'record> {
    pub(crate) fn port(self, port: NonZero<u16>) -> Result<NonZero<u16>, RecordError> { self.instance.ports.get(&port).copied().ok_or_else(|| self.missing(format!("loopback port for port {port}"))) }

    pub(crate) fn secret(self, word: Generated) -> Result<&'record SecretString, RecordError> { self.instance.secrets.get(&word).ok_or_else(|| self.missing(word.to_string())) }

    pub(crate) fn credential(self, share: &str, word: Generated) -> Result<&'record SecretString, RecordError> {
        self.instance.share_secret(share, word).ok_or_else(|| self.missing(format!("{word} of `{share}`")))
    }

    fn missing(self, field: String) -> RecordError { RecordError::Missing { instance: self.name.clone(), field } }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, strum::EnumDiscriminants)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[strum_discriminants(name(CredentialKind))]
pub enum ShareCredentials {
    Login {
        #[serde_as(serialize_as = "Exposed")]
        password: SecretString,
    },
    Key {
        #[serde_as(serialize_as = "Exposed")]
        id: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        secret: SecretString,
    },
}

#[derive(Debug)]
pub struct CredentialRequest<'part> {
    pub instance: Name,
    pub volume: Option<&'part str>,
    pub secrets: &'part [Generated],
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_durable(category: ServiceKind, engine: ServiceEngine) -> bool { requirements(category, engine).is_some_and(|service| service.volume.is_some()) }

pub(crate) fn created(volume: &Volume) -> Option<Timestamp> { volume.created_at.as_deref()?.parse().ok() }

pub(crate) fn draw<R>(secret: Generated, random: &mut R) -> SecretString
where R: CryptoRng {
    const LENGTH: usize = 32;
    match secret {
        Generated::KeyEncryptionKey => hex::encode(random.random::<[u8; LENGTH]>()).into(),
        Generated::Password | Generated::SecretAccessKey => Alphanumeric.sample_string(random, LENGTH).into(),
        Generated::AccessKeyId => Alphabetic.sample_string(random, LENGTH).to_ascii_uppercase().into(),
    }
}

pub fn draw_secrets<R>(mut record: Record, wanted: &[CredentialRequest<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, RecordError>
where R: CryptoRng {
    RecordError::retained(wanted.iter().filter_map(|CredentialRequest { instance, volume, secrets }| {
        let volume = volume.filter(|&volume| volumes.contains(volume))?;
        let stored = record.instances.get(instance);
        let lacks = secrets.iter().any(|secret| stored.is_none_or(|held| !held.secrets.contains_key(secret)));
        lacks.then(|| format!("the store lacks a secret `{instance}` reads, and its volume `{volume}` may hold data written under it"))
    }))?;
    wanted.iter().for_each(|part| {
        let held = &mut record.instances.entry(part.instance.clone()).or_default().secrets;
        part.secrets.iter().for_each(|&secret| {
            held.entry(secret).or_insert_with(|| draw(secret, &mut random));
        });
    });
    Ok(record)
}

pub fn draw_credentials<'asked, R>(mut record: Record, instance: &Name, asked: impl IntoIterator<Item = (&'asked str, CredentialKind)>, mut random: R) -> Record
where R: CryptoRng {
    let shares = &mut record.instances.entry(instance.clone()).or_default().shares;
    asked.into_iter().filter(|(share, kind)| shares.get(*share).map(CredentialKind::from) != Some(*kind)).collect::<Vec<_>>().into_iter().for_each(|(share, kind)| {
        let mut draw = |secret| draw(secret, &mut random);
        let drawn = match kind {
            CredentialKind::Login => ShareCredentials::Login { password: draw(Generated::Password) },
            CredentialKind::Key => ShareCredentials::Key { id: draw(Generated::AccessKeyId), secret: draw(Generated::SecretAccessKey) },
        };
        shares.insert(share.to_owned(), drawn);
    });
    record
}

pub fn assign_ports<'wanted>(
    mut record: Record,
    wanted: impl IntoIterator<Item = (&'wanted Name, NonZero<u16>)>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
) -> io::Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>)> {
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let owners = record.instances.iter().flat_map(|(name, held)| held.ports.iter().map(move |(&port, &native)| (native, (name, port)))).into_grouping_map().min();
    let unavailable = owners.keys().chain(published).chain(refused).copied().collect::<BTreeSet<_>>();
    let kept = owners
        .into_iter()
        .filter(|(native, owner)| wanted.contains(owner) && !refused.contains(native))
        .filter_map(|(native, owner)| match (!published.contains(&native)).then(|| reserve(native)).transpose() {
            Err(source) if source.kind() == io::ErrorKind::AddrInUse => None,
            reserved => Some(reserved.map(|listener| (owner, listener))),
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let mut rejected = Vec::new();
    let assigned = wanted.into_iter().filter(|owner| !kept.contains_key(owner)).map(|owner| Ok((owner, search(&unavailable, &mut rejected)?))).collect::<io::Result<Vec<_>>>()?;
    let replaced = assigned
        .into_iter()
        .filter_map(|((instance, port), (native, _))| {
            let was = record.instances.entry(instance.clone()).or_default().ports.insert(port, native)?;
            Some(((instance.clone(), port), was))
        })
        .collect();
    Ok((record, replaced))
}

fn reserve(port: NonZero<u16>) -> io::Result<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port.get()))?;
    exclusive(port)?;
    Ok(listener)
}

fn search(unavailable: &BTreeSet<NonZero<u16>>, rejected: &mut Vec<TcpListener>) -> io::Result<(NonZero<u16>, TcpListener)> {
    loop {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = NonZero::new(listener.local_addr()?.port()).filter(|port| !unavailable.contains(port));
        match port.map(|port| (port, exclusive(port))) {
            Some((port, Ok(()))) => break Ok((port, listener)),
            None | Some((_, Err(Errno::ADDRINUSE))) => rejected.push(listener),
            Some((_, Err(source))) => break Err(source.into()),
        }
    }
}

fn exclusive(port: NonZero<u16>) -> rustix::io::Result<()> {
    let addresses = cfg_select! {
        target_vendor = "apple" => [IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V4(Ipv4Addr::UNSPECIFIED)],
        _ => [IpAddr::V6(Ipv6Addr::LOCALHOST)],
    };
    addresses.into_iter().map(|address| SocketAddrAny::from(SocketAddr::new(address, port.get()))).try_for_each(|address| {
        let opened = cfg_select! {
            target_vendor = "apple" =>
                rustix::net::socket(address.address_family(), SocketType::STREAM, None).and_then(|socket| rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC).map(|()| socket)),
            _ => rustix::net::socket_with(address.address_family(), SocketType::STREAM, rustix::net::SocketFlags::CLOEXEC, None),
        };
        match opened.and_then(|socket| set_socket_reuseaddr(&socket, true).and_then(|()| bind(&socket, &address))) {
            Err(Errno::AFNOSUPPORT | Errno::ADDRNOTAVAIL) => Ok(()),
            outcome => outcome,
        }
    })
}
