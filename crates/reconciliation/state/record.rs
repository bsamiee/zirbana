use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use rustix::io::Errno;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use socket2::{Domain, Socket, Type};
use zirbana_document::catalog::postgres::{EngineRole, engine_role};
use zirbana_document::catalog::postgres::installation::Installation;
use zirbana_document::catalog::{Member, form};
use zirbana_document::category::Category;
use zirbana_document::error::grouped;
use zirbana_document::identity::Owner;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;

use crate::error::StateError;

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

#[derive(Debug, Clone)]
pub struct Placement<'a, Shares> {
    pub name: &'a Name,
    pub category: Category,
    pub member: Member,
    pub declared: bool,
    pub shares: Shares,
}

impl Record {
    pub fn place<'a, Shares>(mut self, instances: impl IntoIterator<Item = Placement<'a, Shares>>) -> Result<Self, StateError>
    where Shares: Clone + IntoIterator<Item = (&'a str, &'a Owner)> {
        let instances = instances.into_iter().collect::<Vec<_>>();
        let locations =
            &grouped::<_, _, BTreeSet<_>>(self.instances.iter().flat_map(|(name, stored)| stored.ownership.iter().flat_map(|volume| volume.shares.values()).map(move |owner| (owner, [name]))));
        let legacy =
            &grouped::<_, _, BTreeSet<_>>(self.instances.iter().filter(|(_, stored)| stored.ownership.is_none()).flat_map(|(name, stored)| stored.shares.keys().map(move |role| (role.as_str(), [name]))));
        let conflicts = instances.iter().flat_map(|part| {
            let name = part.name;
            let prior = self.instances.get(name).and_then(|stored| stored.ownership.as_ref());
            let changed = prior.filter(|volume| (volume.category, volume.member, volume.declared) != (part.category, part.member, part.declared)).map(|volume| OwnershipConflict::Member {
                instance: name.clone(),
                category: volume.category,
                member: volume.member,
                declared: volume.declared,
            });
            let moved = part.shares.clone().into_iter().flat_map(move |(spelling, requested)| {
                let occupied = prior.and_then(|volume| volume.shares.get(spelling)).filter(|owner| *owner != requested).map(|owner| OwnershipConflict::Share {
                    instance: name.clone(),
                    spelling: spelling.to_owned(),
                    held: owner.clone(),
                    requested: requested.clone(),
                });
                let previous = locations
                    .get(requested)
                    .or_else(|| legacy.get(spelling))
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(move |prior| *prior != name)
                    .map(move |prior| OwnershipConflict::Moved { owner: requested.clone(), held: prior.clone(), requested: name.clone() });
                occupied.into_iter().chain(previous)
            });
            changed.into_iter().chain(moved)
        });
        NEVec::try_from_vec(conflicts.collect()).map_or(Ok(()), |conflicts| Err(StateError::Ownership(conflicts)))?;
        instances.into_iter().filter(|part| form(part.category, part.member).and_then(|service| service.volume()).is_some()).for_each(|part| {
            let held = self.instances.entry(part.name.clone()).or_default();
            let volume = held.ownership.get_or_insert_with(|| Box::new(Ownership { category: part.category, member: part.member, declared: part.declared, shares: BTreeMap::new() }));
            volume.shares.extend(part.shares.into_iter().map(|(spelling, owner)| (spelling.to_owned(), owner.clone())));
        });
        Ok(self)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ownership {
    category: Category,
    member: Member,
    declared: bool,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    shares: BTreeMap<String, Owner>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum OwnershipConflict {
    #[display("{instance} already belongs to a {} {member} instance of {category}", origin(*declared))]
    Member { instance: Name, category: Category, member: Member, declared: bool },
    #[display("{instance}/{spelling} belongs to {held}, requested by {requested}")]
    Share { instance: Name, spelling: String, held: Owner, requested: Owner },
    #[display("{owner} is stored on {held}, requested on {requested}")]
    Moved { owner: Owner, held: Name, requested: Name },
    #[display("retained volume {volume} is missing")]
    VolumeMissing { volume: String },
    #[display("retained volume {volume} has no creation timestamp to match {expected}")]
    VolumeUnobserved { volume: String, expected: Timestamp },
    #[display("retained volume {volume} was created at {observed}, expected {expected}")]
    VolumeReplaced { volume: String, expected: Timestamp, observed: Timestamp },
}

const fn origin(declared: bool) -> &'static str {
    match declared {
        true => "declared",
        false => "derived",
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<Generated, SecretString>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, ShareCredentials>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres: Option<Box<Installation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_identifier: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_created_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership: Option<Box<Ownership>>,
}

impl Instance {
    #[must_use]
    pub fn volume_conflict(&self, volume: &str, observed: Option<Option<Timestamp>>) -> Option<OwnershipConflict> {
        match (observed, self.volume_created_at, self.system_identifier) {
            (None, Some(_), _) | (None, None, Some(_)) => Some(OwnershipConflict::VolumeMissing { volume: volume.to_owned() }),
            (Some(None), Some(expected), _) => Some(OwnershipConflict::VolumeUnobserved { volume: volume.to_owned(), expected }),
            (Some(Some(observed)), Some(expected), _) if observed != expected => Some(OwnershipConflict::VolumeReplaced { volume: volume.to_owned(), expected, observed }),
            _ => None,
        }
    }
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
    Migrated {
        #[serde_as(serialize_as = "Exposed")]
        password: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        migrator: SecretString,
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

#[derive(Debug, PartialEq, Eq, derive_more::Display)]
#[display("the store lacks a secret `{instance}` reads, and its volume `{volume}` may hold data written under it")]
pub struct Lost {
    pub instance: Name,
    pub volume: String,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Replaced {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub was: NonZero<u16>,
}

// --- [CODECS] --------------------------------------------------------------------------

pub(crate) struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn draw<R>(secret: Generated, random: &mut R) -> SecretString
where R: CryptoRng {
    const LENGTH: usize = 32;
    match secret {
        Generated::KeyEncryptionKey => hex::encode(random.random::<[u8; LENGTH]>()).into(),
        Generated::Password | Generated::SecretAccessKey => Alphanumeric.sample_string(random, LENGTH).into(),
        Generated::AccessKeyId => random.sample_iter(Alphanumeric).filter(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()).take(LENGTH).map(char::from).collect::<String>().into(),
    }
}

pub fn draw_secrets<R>(record: Record, wanted: &[CredentialRequest<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, NEVec<Lost>>
where R: CryptoRng {
    let lacks = |part: &&CredentialRequest<'_>| part.secrets.iter().any(|secret| record.instances.get(&part.instance).is_none_or(|held| !held.secrets.contains_key(secret)));
    let lost = wanted.iter().filter(lacks).filter_map(|part| part.volume.filter(|&volume| volumes.contains(volume)).map(|volume| Lost { instance: part.instance.clone(), volume: volume.to_owned() }));
    NEVec::try_from_vec(lost.collect()).map_or(Ok(()), Err)?;
    let mut instances = record.instances;
    wanted.iter().for_each(|part| {
        let held = &mut instances.entry(part.instance.clone()).or_default().secrets;
        part.secrets.iter().for_each(|&secret| {
            held.entry(secret).or_insert_with(|| draw(secret, &mut random));
        });
    });
    Ok(Record { instances })
}

pub fn draw_credentials<'asked, R>(mut record: Record, instance: &Name, asked: impl IntoIterator<Item = (&'asked str, CredentialKind)>, mut random: R) -> Record
where R: CryptoRng {
    let mut drawing = |secret: Generated| draw(secret, &mut random);
    let mut asked = asked.into_iter().peekable();
    if asked.peek().is_none() {
        return record;
    }
    let shares = &mut record.instances.entry(instance.clone()).or_default().shares;
    let legacy = shares
        .iter()
        .filter_map(|(name, held)| match held {
            ShareCredentials::Migrated { password: _, migrator } => Some((engine_role(name, EngineRole::Migrator), migrator.clone())),
            ShareCredentials::Login { .. } | ShareCredentials::Key { .. } => None,
        })
        .collect::<BTreeMap<_, _>>();
    asked.for_each(|(spelling, holds)| {
        let previous = shares.remove(spelling).or_else(|| legacy.get(spelling).map(|password| ShareCredentials::Login { password: password.clone() }));
        let next = match (previous, holds) {
            (Some(ShareCredentials::Login { password }), CredentialKind::Migrated) => ShareCredentials::Migrated { password, migrator: drawing(Generated::Password) },
            (Some(held @ (ShareCredentials::Login { password: _ } | ShareCredentials::Migrated { password: _, migrator: _ })), CredentialKind::Login)
            | (Some(held @ ShareCredentials::Migrated { password: _, migrator: _ }), CredentialKind::Migrated)
            | (Some(held @ ShareCredentials::Key { id: _, secret: _ }), CredentialKind::Key) => held,
            (None | Some(ShareCredentials::Key { id: _, secret: _ }), CredentialKind::Login) => ShareCredentials::Login { password: drawing(Generated::Password) },
            (None | Some(ShareCredentials::Key { id: _, secret: _ }), CredentialKind::Migrated) =>
                ShareCredentials::Migrated { password: drawing(Generated::Password), migrator: drawing(Generated::Password) },
            (None | Some(ShareCredentials::Login { password: _ } | ShareCredentials::Migrated { password: _, migrator: _ }), CredentialKind::Key) =>
                ShareCredentials::Key { id: drawing(Generated::AccessKeyId), secret: drawing(Generated::SecretAccessKey) },
        };
        shares.insert(spelling.to_owned(), next);
    });
    record
}

pub fn assign_ports<'wanted>(
    record: Record,
    wanted: impl IntoIterator<Item = (&'wanted Name, NonZero<u16>)>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
) -> io::Result<(Record, BTreeSet<Replaced>)> {
    let retained = grouped::<_, _, BTreeSet<_>>(record.instances.iter().flat_map(|(name, instance)| instance.ports.iter().map(move |(&port, &native)| (native, [(name, port)]))));
    let kept = &retained.keys().copied().collect::<BTreeSet<_>>() | refused;
    let overlapping = retained.into_values().flat_map(|owners| owners.into_iter().skip(1)).map(|(name, port)| (name.clone(), port)).collect::<BTreeSet<_>>();
    let rebind = |port: NonZero<u16>| TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).and_then(|four| Ok((four, loopback_v6(port)?)));
    let free = |listeners: &mut Vec<(TcpListener, Option<Socket>)>| {
        iter::repeat_with(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
            .map(|bound| {
                let four = bound?;
                let port = NonZero::new(four.local_addr()?.port());
                let (six, available) = match port.map(loopback_v6).transpose() {
                    Err(source) if source.kind() == io::ErrorKind::AddrInUse => (None, None),
                    other => (other?.flatten(), port),
                };
                listeners.extend(port.map(|_| (four, six)));
                Ok::<_, io::Error>(available.filter(|candidate| !kept.contains(candidate)))
            })
            .find_map(Result::transpose)
            .ok_or(io::ErrorKind::AddrNotAvailable)?
    };
    let start = (record, BTreeSet::new(), Vec::new());
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let (ported, replaced, _listeners) = wanted.into_iter().try_fold(start, |(mut ported, mut replaced, mut listeners), (instance, port)| {
        let loopback = ported.instances.get(instance).and_then(|held| held.ports.get(&port)).copied();
        let assigned = !overlapping.contains(&(instance.clone(), port));
        let available = |kept_port: NonZero<u16>| assigned && !refused.contains(&kept_port);
        let rebound = loopback.filter(|&kept_port| available(kept_port) && !published.contains(&kept_port)).map(rebind);
        let now = match (loopback, rebound) {
            (Some(was), None) if available(was) => Ok(was),
            (Some(was), Some(Ok(bound))) => {
                listeners.push(bound);
                Ok(was)
            }
            (Some(_), Some(Err(source))) if source.kind() != io::ErrorKind::AddrInUse => Err(source),
            (Some(was), None | Some(Err(io::Error { .. }))) => {
                replaced.insert(Replaced { instance: instance.clone(), port, was });
                free(&mut listeners)
            }
            (None, _) => free(&mut listeners),
        }?;
        ported.instances.entry(instance.clone()).or_default().ports.insert(port, now);
        Ok::<_, io::Error>((ported, replaced, listeners))
    })?;
    Ok((ported, replaced))
}

fn loopback_v6(port: NonZero<u16>) -> io::Result<Option<Socket>> {
    let socket = match Socket::new(Domain::IPV6, Type::STREAM, None) {
        Err(source) if source.raw_os_error() == Some(Errno::AFNOSUPPORT.raw_os_error()) => return Ok(None),
        opened => opened?,
    };
    socket.set_only_v6(true)?;
    match socket.bind(&SocketAddrV6::new(Ipv6Addr::LOCALHOST, port.get(), 0, 0).into()) {
        Err(source) if source.kind() == io::ErrorKind::AddrNotAvailable => Ok(None),
        bound => bound.map(|()| Some(socket)),
    }
}
