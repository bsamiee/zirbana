use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use rand::distr::{Alphabetic, Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use rustix::io::Errno;
use rustix::net::sockopt::set_socket_reuseaddr;
use rustix::net::{SocketAddrAny, SocketType, bind};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as, skip_serializing_none};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::Owner;
use zirbana::service::ServiceKind;
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{EngineRole, engine_role};
use zirbana_placement::catalog::{Generated, Member, requirements};

use crate::errors::StateFailure;

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

#[derive(Debug, Clone)]
pub struct Placement<'part, Shares> {
    pub name: &'part Name,
    pub category: ServiceKind,
    pub member: Member,
    pub declared: bool,
    pub shares: Shares,
}

impl Record {
    pub fn place<'part, Shares>(mut self, placements: impl IntoIterator<Item = Placement<'part, Shares>>) -> Result<Self, StateFailure>
    where Shares: IntoIterator<Item = (&'part str, &'part Owner)> {
        let requests = placements
            .into_iter()
            .map(|Placement { name, category, member, declared, shares }| {
                let shares = shares.into_iter().map(|(spelling, owner)| (spelling.to_owned(), owner.clone())).collect::<Vec<_>>();
                (name.clone(), (category, member, declared), shares)
            })
            .collect::<Vec<_>>();
        let conflicts = {
            let owners =
                &grouped::<_, _, BTreeSet<_>>(self.instances.iter().flat_map(|(name, stored)| stored.ownership.iter().flat_map(|held| held.shares.values()).map(move |owner| (owner, [name]))));
            let legacy = &grouped::<_, _, BTreeSet<_>>(
                self.instances.iter().filter(|(_, stored)| stored.ownership.is_none()).flat_map(|(name, stored)| stored.shares.keys().map(move |spelling| (spelling.as_str(), [name]))),
            );
            let batch_owners = &grouped::<_, _, BTreeSet<_>>(requests.iter().flat_map(|(name, _, shares)| shares.iter().map(move |(_, owner)| (owner, [name]))));
            let members = &requests.iter().fold(
                self.instances.iter().filter_map(|(name, stored)| stored.ownership.as_deref().map(|held| (name, (held.category, held.member, held.declared)))).collect::<BTreeMap<_, _>>(),
                |mut seen, (name, identity, _)| {
                    seen.entry(name).or_insert(*identity);
                    seen
                },
            );
            let held_shares = &requests.iter().flat_map(|(name, _, shares)| shares.iter().map(move |(spelling, owner)| ((name, spelling.as_str()), owner))).fold(
                self.instances
                    .iter()
                    .flat_map(|(name, stored)| stored.ownership.iter().flat_map(move |held| held.shares.iter().map(move |(spelling, owner)| ((name, spelling.as_str()), owner))))
                    .collect::<BTreeMap<_, _>>(),
                |mut seen, (key, owner)| {
                    seen.entry(key).or_insert(owner);
                    seen
                },
            );
            requests
                .iter()
                .flat_map(|(instance, identity, shares)| {
                    let changed = members.get(instance).filter(|&held| held != identity).map(|&(category, member, declared)| OwnershipConflict::Member {
                        instance: instance.clone(),
                        category,
                        member,
                        declared,
                    });
                    let claimed = shares.iter().flat_map(move |(spelling, owner)| {
                        let taken = held_shares.get(&(instance, spelling.as_str())).filter(|&&held| held != owner).map(|&held| OwnershipConflict::Share {
                            instance: instance.clone(),
                            spelling: spelling.clone(),
                            held: held.clone(),
                            requested: owner.clone(),
                        });
                        let holders = owners.get(owner).map_or_else(
                            || {
                                let prior = legacy.get(spelling.as_str()).filter(|held| !held.contains(instance)).into_iter().flatten().copied();
                                let batch = batch_owners.get(owner).into_iter().flatten().copied().filter(|&other| other != instance);
                                prior.chain(batch).collect()
                            },
                            |held| held.iter().copied().filter(|&other| other != instance).collect::<BTreeSet<_>>(),
                        );
                        let moved = holders.into_iter().map(move |held| OwnershipConflict::Moved { owner: owner.clone(), held: held.clone(), requested: instance.clone() });
                        taken.into_iter().chain(moved)
                    });
                    changed.into_iter().chain(claimed)
                })
                .collect::<Vec<_>>()
        };
        NEVec::try_from_vec(conflicts).map(StateFailure::Ownership).map_or(Ok(()), Err)?;
        requests.into_iter().filter(|(_, (category, member, _), _)| requirements(*category, *member).is_some_and(|service| service.volume.is_some())).for_each(
            |(instance, (category, member, declared), shares)| match &mut self.instances.entry(instance).or_default().ownership {
                Some(recorded) => recorded.shares.extend(shares),
                vacant => *vacant = Some(Box::new(Ownership { category, member, declared, shares: shares.into_iter().collect() })),
            },
        );
        Ok(self)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ownership {
    category: ServiceKind,
    member: Member,
    declared: bool,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    shares: BTreeMap<String, Owner>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum OwnershipConflict {
    #[display("{instance} already belongs to a {} {member} instance of {category}", if *declared { "declared" } else { "derived" })]
    Member { instance: Name, category: ServiceKind, member: Member, declared: bool },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeObservation {
    Missing,
    Present { created_at: Option<Timestamp> },
}

impl Instance {
    #[must_use]
    pub fn volume_conflict(&self, volume: &str, observed: VolumeObservation) -> Option<OwnershipConflict> {
        match (observed, self.volume_created_at) {
            (VolumeObservation::Missing, recorded) => (recorded.is_some() || self.system_identifier.is_some()).then(|| OwnershipConflict::VolumeMissing { volume: volume.to_owned() }),
            (VolumeObservation::Present { created_at: None }, Some(expected)) => Some(OwnershipConflict::VolumeUnobserved { volume: volume.to_owned(), expected }),
            (VolumeObservation::Present { created_at: Some(observed) }, Some(expected)) if observed != expected =>
                Some(OwnershipConflict::VolumeReplaced { volume: volume.to_owned(), expected, observed }),
            (VolumeObservation::Present { .. }, _) => None,
        }
    }

    #[must_use]
    pub fn share_secret(&self, share: &str, field: Generated) -> Option<&SecretString> {
        match (self.shares.get(share), field) {
            (Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }), Generated::Password) => Some(password),
            (Some(ShareCredentials::Key { id, .. }), Generated::AccessKeyId) => Some(id),
            (Some(ShareCredentials::Key { secret, .. }), Generated::SecretAccessKey) => Some(secret),
            (None, Generated::Password) => self.shares.iter().find_map(|(spelling, held)| match held {
                ShareCredentials::Migrated { migrator, .. } if engine_role(spelling, EngineRole::Migrator) == share => Some(migrator),
                _ => None,
            }),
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
        Generated::AccessKeyId => Alphabetic.sample_string(random, LENGTH).to_ascii_uppercase().into(),
    }
}

pub fn draw_secrets<R>(mut record: Record, wanted: &[CredentialRequest<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, NEVec<Lost>>
where R: CryptoRng {
    let lost = wanted.iter().filter_map(|part| {
        let volume = part.volume.filter(|&volume| volumes.contains(volume))?;
        let stored = record.instances.get(&part.instance);
        part.secrets.iter().any(|secret| stored.is_none_or(|held| !held.secrets.contains_key(secret))).then(|| Lost { instance: part.instance.clone(), volume: volume.to_owned() })
    });
    NEVec::try_from_vec(lost.collect()).map_or(Ok(()), Err)?;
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
    asked.into_iter().for_each(|(share, kind)| {
        let held = record.instances.entry(instance.clone()).or_default();
        let mut password = |role: &str| held.share_secret(role, Generated::Password).cloned().unwrap_or_else(|| draw(Generated::Password, &mut random));
        let drawn = match (held.shares.get(share).map(CredentialKind::from), kind) {
            (Some(CredentialKind::Migrated), CredentialKind::Login) => None,
            (Some(stored), requested) if stored == requested => None,
            (_, CredentialKind::Login) => Some(ShareCredentials::Login { password: password(share) }),
            (_, CredentialKind::Migrated) => Some(ShareCredentials::Migrated { password: password(share), migrator: password(&engine_role(share, EngineRole::Migrator)) }),
            (_, CredentialKind::Key) => Some(ShareCredentials::Key { id: draw(Generated::AccessKeyId, &mut random), secret: draw(Generated::SecretAccessKey, &mut random) }),
        };
        held.shares.extend(drawn.map(|credentials| (share.to_owned(), credentials)));
    });
    record
}

pub fn assign_ports<'wanted>(
    mut record: Record,
    wanted: impl IntoIterator<Item = (&'wanted Name, NonZero<u16>)>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
) -> io::Result<(Record, BTreeSet<Replaced>)> {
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
            Some(Replaced { instance: instance.clone(), port, was })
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
