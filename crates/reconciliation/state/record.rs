use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;
use std::os::fd::OwnedFd;

use nonempty_collections::NEVec;
use rand::distr::slice::Choose;
use rand::distr::{Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketType, bind, socket, sockopt};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use zirbana_document::postgres::{EngineRole, Installation, engine_role};
use zirbana_document::{Category, Generated, Member, Name, Owner, form};

use crate::StateError;

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

impl Record {
    pub fn place<'service>(mut self, instances: impl IntoIterator<Item = &'service zirbana_plan::Instance>) -> Result<Self, StateError> {
        let durable = instances.into_iter().filter(|part| form(part.category, part.placed).and_then(|service| service.volume()).is_some()).collect::<Vec<_>>();
        let locations = &self.instances.iter().flat_map(|(name, stored)| stored.ownership.iter().flat_map(|volume| volume.shares.values()).map(move |owner| (owner, name))).collect::<BTreeMap<_, _>>();
        let legacy = &self.instances.iter().filter(|(_, stored)| stored.ownership.is_none()).flat_map(|(name, stored)| stored.shares.keys().map(move |role| (role, name))).collect::<BTreeMap<_, _>>();
        let conflicts = durable.iter().flat_map(|part| {
            let name = part.name();
            let prior = self.instances.get(name).and_then(|stored| stored.ownership.as_ref());
            let changed = prior
                .filter(|volume| (volume.category, volume.member, volume.declared) != (part.category, part.placed, part.declared().is_some()))
                .map(|volume| format!("{name} already belongs to a {} {} instance of {}", volume.origin(), volume.member, volume.category));
            let moved = part.shares.iter().filter_map(move |share| {
                let occupied = prior.and_then(|volume| volume.shares.get(&share.spelling)).filter(|owner| **owner != share.owner);
                let location = locations.get(&share.owner).or_else(|| legacy.get(&share.spelling)).filter(|previous| **previous != name);
                match (occupied, location) {
                    (Some(owner), _) => Some(format!("{name}/{} belongs to {owner}, requested by {}", share.spelling, share.owner)),
                    (None, Some(previous)) => Some(format!("{} is stored on {previous}, requested on {name}", share.owner)),
                    (None, None) => None,
                }
            });
            changed.into_iter().chain(moved)
        });
        NEVec::try_from_vec(conflicts.collect()).map_or(Ok(()), |conflicts| Err(StateError::Ownership(conflicts)))?;
        durable.into_iter().for_each(|part| {
            let held = self.instances.entry(part.name().clone()).or_default();
            let volume = held.ownership.get_or_insert_with(|| Box::new(Ownership { category: part.category, member: part.placed, declared: part.declared().is_some(), shares: BTreeMap::new() }));
            volume.shares.extend(part.shares.iter().map(|share| (share.spelling.clone(), share.owner.clone())));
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

impl Ownership {
    const fn origin(&self) -> &'static str { if self.declared { "declared" } else { "derived" } }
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
    pub volume_created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership: Option<Box<Ownership>>,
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

struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn draw<R>(secret: Generated, random: &mut R) -> SecretString
where R: CryptoRng {
    match secret {
        Generated::KeyEncryptionKey => hex::encode(random.random::<[u8; 32]>()).into(),
        Generated::Password | Generated::SecretAccessKey => Alphanumeric.sample_string(random, 32).into(),
        Generated::AccessKeyId => {
            #[expect(clippy::expect_used, reason = "The alphabet holds 36 characters")]
            let upper = Choose::new(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ").expect("an alphabet of 36 characters");
            random.sample_iter(upper).take(32).map(|&drawn| char::from(drawn)).collect::<String>().into()
        }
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
    let kept = &record.instances.values().flat_map(|instance| instance.ports.values().copied()).collect::<BTreeSet<_>>() | refused;
    let six = |port: NonZero<u16>| -> rustix::io::Result<Option<OwnedFd>> {
        match socket(AddressFamily::INET6, SocketType::STREAM, None) {
            Err(Errno::AFNOSUPPORT) => Ok(None),
            made => {
                let socket = made?;
                fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
                sockopt::set_ipv6_v6only(&socket, true)?;
                match bind(&socket, &SocketAddrV6::new(Ipv6Addr::LOCALHOST, port.get(), 0, 0)) {
                    Err(Errno::ADDRNOTAVAIL) => Ok(None),
                    bound => {
                        bound?;
                        Ok(Some(socket))
                    }
                }
            }
        }
    };
    let rebind = |port: NonZero<u16>| TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).and_then(|four| Ok((four, six(port)?)));
    let free = |listeners: &mut Vec<(TcpListener, Option<OwnedFd>)>| {
        let mut attempts = iter::repeat_with(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).map(|bound| {
            let four = bound?;
            let port = NonZero::new(four.local_addr()?.port());
            let (sixth, available) = match port.map(six).transpose() {
                Err(Errno::ADDRINUSE) => (None, None),
                other => (other?.flatten(), port),
            };
            listeners.extend(port.map(|_| (four, sixth)));
            Ok::<_, io::Error>(available.filter(|candidate| !kept.contains(candidate)))
        });
        attempts.find_map(Result::transpose).ok_or(io::ErrorKind::AddrNotAvailable)?
    };
    let start = (record, BTreeSet::new(), Vec::new());
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let (ported, replaced, _listeners) = wanted.into_iter().try_fold(start, |(mut ported, mut replaced, mut listeners), (instance, port)| {
        let loopback = ported.instances.get(instance).and_then(|held| held.ports.get(&port)).copied();
        let rebound = loopback.filter(|kept_port| !published.contains(kept_port) && !refused.contains(kept_port)).map(rebind);
        let now = match (loopback, rebound) {
            (Some(was), None) if !refused.contains(&was) => Ok(was),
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
