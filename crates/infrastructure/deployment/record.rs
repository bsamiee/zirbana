use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bollard::models::{Mount, MountType, Volume};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use rand::distr::{Alphabetic, Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, TryFromInto, serde_as, skip_serializing_none};
use uuid::Uuid;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Routing, ServiceEngine, interface};
use zirbana_placement::services::NativeNames;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Exposed;

use crate::services::postgres::role_names;
use crate::state::Claim;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub(crate) fn server(&self, address: &Address) -> Option<(&Name, &Instance)> { self.instances.iter().find(|(name, held)| held.address(name) == *address) }

    pub(crate) fn address(&self, name: &Name) -> Address { self.instances.get(name).map_or_else(|| Segment::Instance(name.clone()).into(), |held| held.address(name)) }

    fn durable(&self) -> impl Iterator<Item = (&Name, &Ownership)> { self.instances.iter().filter_map(|(name, held)| Some((name, held.ownership.as_deref().filter(|held| held.keeps_data())?))) }

    pub(crate) fn home(&self, owner: &Address) -> Option<(&Name, &str)> {
        self.instances.iter().find_map(|(name, held)| Some((name, held.ownership.as_deref()?.shares.iter().find(|(_, share)| *share == owner)?.0.as_str())))
    }

    pub(crate) fn stored_in(&self, owner: &Address) -> Option<&Name> { self.home(owner).map(|(name, _)| name).filter(|name| self.instances.get(*name).is_some_and(Instance::keeps_data)) }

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
        let stored = self.durable().collect::<BTreeMap<_, _>>();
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
            let earlier = held.take_if(|held| held.keeps_data());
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
    pub(crate) category: ServiceKind,
    pub(crate) engine: ServiceEngine,
    declared: Option<Id<{ Kind::Instance }>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub(crate) shares: BTreeMap<String, Address>,
}

impl Ownership {
    fn keeps_data(&self) -> bool { interface(self.category).keeps_data }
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
    pub ownership: Option<Box<Ownership>>,
}

impl Instance {
    pub(crate) fn address(&self, name: &Name) -> Address { self.ownership.as_ref().and_then(|held| held.declared.as_ref()).map_or_else(|| Segment::Instance(name.clone()).into(), Address::from) }

    pub(crate) fn keeps_data(&self) -> bool { self.ownership.as_ref().is_some_and(|held| held.keeps_data()) }

    pub(crate) fn is_shared(&self) -> bool { self.ownership.as_ref().is_some_and(|held| !held.shares.is_empty()) }

    pub(crate) fn data(&self, name: &Name) -> BTreeSet<Address> {
        let shares = self.ownership.iter().flat_map(|held| held.shares.values()).cloned().collect::<BTreeSet<_>>();
        if shares.is_empty() { BTreeSet::from([self.address(name).child(Segment::Runtime)]) } else { shares }
    }

    pub(crate) fn release(&mut self, share: &str) {
        let roles = role_names(share);
        self.ownership.iter_mut().for_each(|held| drop(held.shares.remove(share)));
        self.shares.retain(|login, _| login != share && roles.iter().all(|role| role != login));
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

// --- [VOLUMES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replica {
    pub owner: Address,
    #[serde_as(as = "Option<TryFromInto<Id<{ Kind::Machine }>>>")]
    pub machine: Option<Name>,
    pub number: Option<NonZero<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountPoint {
    pub replica: Replica,
    pub path: String,
}

impl fmt::Display for MountPoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { replica: Replica { owner, machine, number }, path } = self;
        write!(out, "`{path}` of {owner}")?;
        number.iter().try_for_each(|number| write!(out, " replica {number}"))?;
        machine.iter().try_for_each(|machine| write!(out, " on machine:{machine}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retained {
    pub volume: String,
    pub created: Option<Timestamp>,
}

impl Retained {
    #[must_use]
    pub fn loss(&self, standing: Option<&Volume>) -> Option<Loss> {
        match (standing.map(created), self.created) {
            (None, Some(_)) => Some(Loss::Gone),
            (Some(made), Some(expected)) if made != Some(expected) => Some(Loss::Remade { made, expected }),
            (None, None) | (Some(_), _) => None,
        }
    }

    pub(crate) fn refusal(&self, point: &MountPoint, standing: Option<&Volume>) -> Option<String> {
        let volume = &self.volume;
        self.loss(standing).map(|loss| match loss {
            Loss::Gone => format!("retained volume {volume} is missing, which held {point}"),
            Loss::Remade { made: Some(made), expected } => format!("retained volume {volume} was created at {made}, expected {expected}, so it is not the one that held {point}"),
            Loss::Remade { made: None, expected } => format!("retained volume {volume} held {point}, and has no creation timestamp to match {expected}"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loss {
    Gone,
    Remade { made: Option<Timestamp>, expected: Timestamp },
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Volumes(#[serde_as(as = "Vec<(_, _)>")] pub BTreeMap<MountPoint, Retained>);

impl Volumes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(crate) fn of<'held>(&'held self, owner: &Address) -> impl Iterator<Item = (&'held MountPoint, &'held Retained)> { self.0.iter().filter(move |(point, _)| point.replica.owner == *owner) }

    pub(crate) fn on<'held>(&'held self, machine: &Name) -> impl Iterator<Item = &'held Address> {
        self.0.keys().map(|point| &point.replica).filter(move |replica| replica.machine.as_ref() == Some(machine)).map(|replica| &replica.owner)
    }

    pub(crate) fn owner(&self, volume: &str) -> Option<&Address> { self.0.iter().find(|(_, held)| held.volume == volume).map(|(point, _)| &point.replica.owner) }

    pub(crate) fn mount(&mut self, project: &Project, replica: &Replica, paths: impl IntoIterator<Item = String>) -> Vec<Mount> {
        let mounted = paths.into_iter().map(|path| {
            let point = MountPoint { replica: replica.clone(), path: path.clone() };
            let held = self.0.entry(point).or_insert_with(|| Retained { volume: project.container_name(Uuid::new_v4().simple()), created: None });
            Mount { typ: Some(MountType::VOLUME), source: Some(held.volume.clone()), target: Some(path), ..Mount::default() }
        });
        mounted.collect()
    }

    pub(crate) fn unplaced<'held>(&'held self, placed: &'held BTreeSet<Replica>) -> impl Iterator<Item = (&'held MountPoint, &'held Retained)> {
        self.0.iter().filter(move |(point, _)| !placed.contains(&point.replica))
    }

    pub(crate) fn stranded<'held>(&'held self, placed: &'held BTreeSet<Replica>, runs: impl Fn(&Replica) -> bool) -> impl Iterator<Item = (&'held Address, String)> {
        let is_empty = |replica: &&Replica| !self.0.keys().any(|point| point.replica == **replica);
        let running = self.unplaced(placed).filter(move |(point, _)| runs(&point.replica)).unique_by(|(point, _)| &point.replica.owner);
        running.filter_map(move |(point, held)| {
            let owner = &point.replica.owner;
            let to = placed.iter().filter(|replica| replica.owner == *owner).find(is_empty)?.machine.as_ref()?;
            Some((owner, format!("volume {} holds {point}. Moving it to machine:{to} requires a volume transfer", held.volume)))
        })
    }

    pub(crate) fn lost<'held>(&'held self, observed: &'held Observation, machine: Option<&'held Name>) -> impl Iterator<Item = (&'held Replica, String)> {
        let here = self.0.iter().filter(move |(point, _)| point.replica.machine.as_ref() == machine);
        here.filter_map(move |(point, held)| {
            let standing = observed.volumes.iter().find(|standing| standing.name == held.volume);
            let reason = held.refusal(point, standing).filter(|_| standing.is_some() || observed.volumes_complete)?;
            Some((&point.replica, reason))
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InstanceRecord<'record> {
    pub(crate) name: &'record Name,
    pub(crate) instance: &'record Instance,
}

impl<'record> InstanceRecord<'record> {
    pub(crate) fn ownership(self) -> Result<&'record Ownership, PlanError> { self.instance.ownership.as_deref().ok_or_else(|| PlanError::unrecorded(self.name)) }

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

pub(crate) fn created(volume: &Volume) -> Option<Timestamp> { volume.created_at.as_deref()?.parse().ok() }

pub(crate) async fn stamp(claim: &Claim, docker: &Docker, machine: Option<&Name>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let unseen = state.volumes.0.iter().filter(|(MountPoint { replica, .. }, held)| replica.machine.as_ref() == machine && held.created.is_none() && claim.writes(&replica.owner));
    let read = join_all(unseen.map(async |(point, held)| Ok::<_, DockerError>((point, docker.volume(&held.volume).await?.as_ref().and_then(created))))).await;
    let made = read.into_iter().filter_map_ok(|(point, made)| Some((point, made?))).collect::<Result<Vec<_>, _>>()?;
    let stamping = (!made.is_empty()).then(|| {
        claim.update(|next| {
            made.into_iter().for_each(|(point, made)| next.volumes.0.get_mut(point).into_iter().for_each(|held| held.created = Some(made)));
            Ok(())
        })
    });
    OptionFuture::from(stamping).await.unwrap_or(Ok(()))
}

pub(crate) fn draw<R>(secret: Generated, random: &mut R) -> SecretString
where R: CryptoRng {
    const LENGTH: usize = 32;
    match secret {
        Generated::KeyEncryptionKey => STANDARD.encode(random.random::<[u8; LENGTH]>()).into(),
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
    for (share, kind) in asked {
        let mut draw = |secret| draw(secret, &mut random);
        let held = shares.remove(share).filter(|held| CredentialKind::from(held) == kind);
        let credential = held.unwrap_or_else(|| match kind {
            CredentialKind::Login => ShareCredentials::Login { password: draw(Generated::Password) },
            CredentialKind::Key => ShareCredentials::Key { id: draw(Generated::AccessKeyId), secret: draw(Generated::SecretAccessKey) },
        });
        shares.insert(share.to_owned(), credential);
    }
    record
}

pub async fn assign_ports<'wanted, Reservation, E>(
    mut record: Record,
    wanted: impl IntoIterator<Item = (&'wanted Name, NonZero<u16>)>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
    reserve: impl AsyncFn(Option<NonZero<u16>>) -> Result<Option<(NonZero<u16>, Reservation)>, E>,
) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, Vec<Reservation>), E> {
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let unavailable = record.instances.values().flat_map(|held| held.ports.values()).chain(published).chain(refused).copied().collect::<BTreeSet<_>>();
    let recorded = wanted.iter().filter_map(|&(name, port)| Some(((name, port), *record.instances.get(name)?.ports.get(&port)?)));
    let keeping = recorded.filter(|(_, native)| !refused.contains(native)).unique_by(|&(_, native)| native).map(async |(slot, native)| {
        let reserved = if published.contains(&native) { Some(None) } else { reserve(Some(native)).await?.map(|(_, reservation)| Some(reservation)) };
        Ok::<_, E>(reserved.map(|reservation| (slot, reservation)))
    });
    let kept = join_all(keeping).await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeMap<_, _>, E>>()?;
    let drawing = wanted.iter().filter(|slot| !kept.contains_key(*slot)).map(async |&slot| {
        let mut reservations = Vec::new();
        let native = loop {
            let Some((native, reservation)) = reserve(None).await? else { break None };
            reservations.push(reservation);
            if !unavailable.contains(&native) {
                break Some(native);
            }
        };
        Ok::<_, E>(((slot, native), reservations))
    });
    let (drawn, reservations): (Vec<_>, Vec<_>) = join_all(drawing).await.into_iter().collect::<Result<Vec<_>, E>>()?.into_iter().unzip();
    let replaced = drawn.into_iter().filter_map(|((name, port), native)| {
        let native = native?;
        let earlier = record.instances.entry(name.clone()).or_default().ports.insert(port, native)?;
        Some(((name.clone(), port), earlier))
    });
    let replaced = replaced.collect();
    Ok((record, replaced, kept.into_values().flatten().chain(reservations.into_iter().flatten()).collect()))
}
