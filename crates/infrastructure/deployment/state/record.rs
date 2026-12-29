use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use bollard::models::{Mount, MountType, Volume};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use rand::distr::{Alphabetic, Alphanumeric, SampleString};
use rand::{CryptoRng, RngExt};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, TryFromInto, serde_as, skip_serializing_none};
use uuid::{Builder, Uuid};
use zirbana::project::{Rename, Renames};
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::values::SettingValue;
use zirbana::{hosting::ServiceKind, names::Name};
use zirbana_docker::{Docker, DockerError, Project, projects::Observation};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Routing, ServiceEngine, interface};
use zirbana_placement::services::NativeNames;
use zirbana_postgres::installation::{Installation, RoleNames};
use zirbana_postgres::roles::IssuedLogin;
use zirbana_provisioning::outputs::Exposed;

use super::clients::Clients;
use crate::{DeploymentError, RecordError, services::postgres::role_names, state::Claim};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVICES]

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

impl Record {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.instances.is_empty() }

    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> { self.instances.values().flat_map(Instance::owners) }

    pub(crate) fn server(&self, address: &Address) -> Option<(&Name, &Instance)> { self.instances.iter().find(|(name, held)| held.address(name) == *address) }

    pub(crate) fn address(&self, name: &Name) -> Address { self.instances.get(name).map_or_else(|| Segment::Instance(name.clone()).into(), |held| held.address(name)) }

    #[must_use]
    pub fn ports(&self) -> BTreeMap<(Name, NonZero<u16>), NonZero<u16>> {
        self.instances.iter().flat_map(|(name, held)| held.ports.iter().map(move |(&port, &native)| ((name.clone(), port), native))).collect()
    }

    pub(crate) fn with_ports(mut self, assigned: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>) -> Self {
        assigned.into_iter().for_each(|((name, port), native)| _ = self.instances.entry(name).or_default().ports.insert(port, native));
        self
    }

    pub(crate) fn replace_administrators(&mut self, instances: &BTreeSet<&Name>, record: &Self) -> bool {
        self.instances
            .iter_mut()
            .filter(|(name, _)| instances.contains(*name))
            .filter_map(|(name, configured)| {
                let held = record.instances.get(name)?;
                configured.credentials.administrator.clone_from(&held.credentials.administrator);
                configured.secrets.iter_mut().filter_map(|(field, saved)| Some((saved, held.secrets.get(field)?))).for_each(|(saved, current)| saved.clone_from(current));
                Some(())
            })
            .count()
            != 0
    }

    pub(crate) fn occupants(&self, volume: &str) -> impl Iterator<Item = Address> {
        self.instances.iter().filter(move |(_, held)| held.volume.as_deref() == Some(volume)).flat_map(|(name, held)| iter::once(held.address(name)).chain(held.owners().cloned()))
    }

    pub(crate) fn storage_conflict<P>(&self, volumes: &Volumes, instance: &zirbana_placement::services::Instance<P>) -> Option<String> {
        let owner = instance.address();
        let requested = instance.volume.as_ref().and_then(|volume| volumes.of(&volume.into()).next().map(|(_, held)| held.volume.as_str()));
        let occupied = requested.and_then(|name| self.occupants(name).find(|held| held.kind() == Kind::Instance && *held != owner));
        let moved = match self.instances.get(instance.name()).and_then(|held| held.volume.as_deref()) {
            Some(earlier) => Some(earlier) != requested,
            None => instance.volume.is_some() && volumes.of(&owner).next().is_some(),
        };
        occupied.map(|held| format!("the volume holds data for {held}")).or_else(|| moved.then(|| format!("changing the data volume of {owner} requires a volume transfer")))
    }

    fn durable(&self) -> impl Iterator<Item = (&Name, &Ownership)> { self.instances.iter().filter(|(_, held)| held.keeps_data()).filter_map(|(name, held)| Some((name, held.ownership.as_deref()?))) }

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
        let retained = self.instances.iter().filter(|(_, held)| !held.clients.is_empty()).filter_map(|(name, held)| Some((name.clone(), held.ownership.as_deref()?.category)));
        NativeNames { instances: instances.collect(), resources: resources.collect(), retained: retained.collect(), ..NativeNames::default() }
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
            let instance_record = self.instances.entry(instance.name().clone()).or_default();
            let has_volume = instance_record.volume.is_some();
            let held = &mut instance_record.ownership;
            let earlier = held.take_if(|held| has_volume || held.keeps_data());
            let ownership = held.insert(earlier.unwrap_or_else(|| Box::new(Ownership { category: instance.category, engine, declared: instance.declared.clone(), shares: BTreeMap::new() })));
            ownership.shares.retain(|_, owner| !instance.shares.iter().any(|share| share.is_read() && share.owner == *owner));
            ownership.shares.extend(instance.shares.iter().filter(|share| !share.is_read()).map(|share| (share.native_name.clone(), share.owner.clone())));
        });
        (self, refused)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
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

impl Rename for Ownership {
    fn renamed(self, renames: &Renames) -> Self { Self { declared: self.declared.renamed(renames), shares: self.shares.renamed(renames), ..self } }
}

impl Rename for Instance {
    fn renamed(self, renames: &Renames) -> Self { Self { clients: self.clients.renamed(renames), ownership: self.ownership.renamed(renames), ..self } }
}

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub secrets: BTreeMap<Generated, SecretString>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    #[schemars(with = "BTreeMap<NonZero<u16>, NonZero<u16>>")]
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, ShareCredentials>,
    #[serde(default, skip_serializing_if = "Credentials::is_empty")]
    #[schemars(skip)]
    pub credentials: Credentials,
    #[serde(default, skip_serializing_if = "Clients::is_empty")]
    #[schemars(skip)]
    pub clients: Clients,
    pub postgres: Option<Box<Installation>>,
    pub system_identifier: Option<u64>,
    pub ownership: Option<Box<Ownership>>,
    pub volume: Option<String>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub startup: BTreeMap<String, SettingValue>,
}

impl Instance {
    pub(crate) fn address(&self, name: &Name) -> Address { self.ownership.as_ref().and_then(|held| held.declared.as_ref()).map_or_else(|| Segment::Instance(name.clone()).into(), Address::from) }

    pub(crate) fn keeps_data(&self) -> bool { self.volume.is_some() || self.ownership.as_ref().is_some_and(|held| held.keeps_data()) }

    pub(crate) fn is_shared(&self) -> bool { self.ownership.as_ref().is_some_and(|held| !held.shares.is_empty()) }

    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> { self.ownership.iter().flat_map(|held| held.shares.values()) }

    pub(crate) fn data(&self, name: &Name) -> BTreeSet<Address> { self.owners().cloned().pad_using(1, |_| self.address(name).child(Segment::Runtime)).collect() }

    pub(crate) fn release(&mut self, share: &str) {
        let roles = self.ownership.as_deref().filter(|held| held.engine == ServiceEngine::Postgres).map(|_| role_names(share));
        self.ownership.iter_mut().for_each(|held| drop(held.shares.remove(share)));
        let remains = |login: &String| login != share && roles.as_ref().is_none_or(|roles| roles.iter().all(|role| role != login));
        self.shares.retain(|login, _| remains(login));
        self.credentials.logins.retain(|login, _| remains(login));
        self.credentials.overlapping_logins.retain(|login, _| remains(login));
        self.credentials.overlapping_keys.retain(|login, _| remains(login));
        self.credentials.generations.retain(|login, _| remains(login));
        self.credentials.data.retain(|login, _| remains(login));
        self.credentials.revoked.retain(remains);
        self.clients.release(share);
    }

    pub(crate) fn database_roles(&self, database: &str) -> RoleNames {
        let mut roles = role_names(database);
        let issued = self.credentials.logins.iter().chain(&self.credentials.overlapping_logins);
        let issued = issued.filter(|(principal, login)| login.object == database && roles.iter().any(|role| role == principal.as_str()));
        let issued = issued.map(|(_, login)| login.user.as_str()).chain(self.clients.users(database)).map(str::to_owned).collect::<Vec<_>>();
        roles.additional.extend(issued);
        roles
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

    #[must_use]
    pub fn login(&self, share: &str) -> Option<(&str, &SecretString)> {
        match self.credentials.logins.get(share) {
            Some(current) => Some((&current.user, &current.password)),
            None => self.shares.get_key_value(share).and_then(|(name, held)| match held {
                ShareCredentials::Login { password } => Some((name.as_str(), password)),
                ShareCredentials::Key { .. } => None,
            }),
        }
    }
}

// --- [VOLUMES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Replica {
    pub owner: Address,
    #[schemars(with = "Option<Id<{ Kind::Machine }>>")]
    #[serde_as(as = "Option<TryFromInto<Id<{ Kind::Machine }>>>")]
    pub machine: Option<Name>,
    pub number: Option<NonZero<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MountPoint {
    pub replica: Replica,
    pub path: String,
}

impl Rename for Replica {
    fn renamed(self, renames: &Renames) -> Self {
        let machine = self.machine.map(|name| renames.name::<{ Kind::Machine }>(name));
        Self { owner: self.owner.renamed(renames), machine, ..self }
    }
}

impl Replica {
    pub(crate) fn selected(&self, address: &Address) -> bool {
        match (self.owner.kind(), address.segments().strip_prefix(self.owner.segments())) {
            (Kind::Volume | Kind::Container | Kind::Process, Some([])) => true,
            (Kind::Process, Some([Segment::Replica(copy)])) => self.number == Some(*copy),
            (Kind::Process, Some([Segment::Machine(on), Segment::Replica(copy)])) => self.machine.as_ref() == Some(on) && self.number == Some(*copy),
            _ => false,
        }
    }
}

impl fmt::Display for Replica {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.owner)?;
        self.number.iter().try_for_each(|number| write!(out, " replica {number}"))?;
        self.machine.iter().try_for_each(|machine| write!(out, " on machine:{machine}"))
    }
}

impl fmt::Display for MountPoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.replica.owner.kind() {
            Kind::Volume => write!(out, "{}", self.replica),
            _ => write!(out, "`{}` of {}", self.path, self.replica),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VolumeIdentity {
    pub owner: Id<{ Kind::Volume }>,
    pub archive: Option<Id<{ Kind::Volume }>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum VolumeStorage {
    Anonymous,
    Machine(VolumeIdentity),
    Disk { identity: VolumeIdentity, disk: Id<{ Kind::Disk }>, directory: Name },
}

impl VolumeStorage {
    pub(crate) const fn directory(&self) -> Option<(&Id<{ Kind::Disk }>, &Name)> {
        match self {
            Self::Disk { disk, directory, .. } => Some((disk, directory)),
            Self::Anonymous | Self::Machine(_) => None,
        }
    }
}

impl Rename for VolumeStorage {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Disk { identity, disk, directory } => Self::Disk { identity, disk: disk.renamed(renames), directory },
            storage @ (Self::Anonymous | Self::Machine(_)) => storage,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Retained {
    pub volume: String,
    #[schemars(with = "Option<String>")]
    pub created: Option<Timestamp>,
    pub storage: VolumeStorage = VolumeStorage::Anonymous,
}

impl Rename for Retained {
    fn renamed(self, renames: &Renames) -> Self { Self { storage: self.storage.renamed(renames), ..self } }
}

impl Retained {
    pub(crate) const fn identity(&self) -> Option<&VolumeIdentity> {
        match &self.storage {
            VolumeStorage::Machine(identity) | VolumeStorage::Disk { identity, .. } => Some(identity),
            VolumeStorage::Anonymous => None,
        }
    }

    pub(crate) fn disk(&self) -> Option<&Id<{ Kind::Disk }>> { self.storage.directory().map(|(disk, _)| disk) }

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
        let lost = self.loss(standing).or_else(|| (point.replica.owner.kind() == Kind::Volume && standing.is_none()).then_some(Loss::Gone));
        lost.map(|loss| match loss {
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Volumes(
    #[schemars(with = "Vec<(MountPoint, Retained)>")]
    #[serde_as(as = "Vec<(_, _)>")]
    pub BTreeMap<MountPoint, Retained>,
);

impl Volumes {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        crate::state::renames::remap(self.0, |point, held| Ok((MountPoint { replica: point.replica.renamed(renames), ..point }, held.renamed(renames)))).map(Self)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(crate) fn of<'held>(&'held self, owner: &Address) -> impl Iterator<Item = (&'held MountPoint, &'held Retained)> { self.0.iter().filter(move |(point, _)| point.replica.owner == *owner) }

    pub(crate) fn named(&self, owner: &Address) -> Result<Option<(&MountPoint, &Retained)>, DeploymentError> {
        self.of(owner).at_most_one().map_err(|_| crate::errors::refused(owner, "more than one retained volume belongs to this name"))
    }

    pub(crate) fn archive_excluded(&self, owner: &Address) -> bool { owner.kind() == Kind::Volume && self.of(owner).any(|(_, held)| held.identity().is_none_or(|identity| identity.archive.is_none())) }

    pub(crate) fn selected<'held>(&'held self, address: &Address) -> impl Iterator<Item = (&'held MountPoint, &'held Retained)> {
        self.0.iter().filter(move |(point, _)| point.replica.selected(address))
    }

    pub(crate) fn on<'held>(&'held self, machine: &Name) -> impl Iterator<Item = &'held Address> {
        self.0.keys().map(|point| &point.replica).filter(move |replica| replica.machine.as_ref() == Some(machine)).map(|replica| &replica.owner)
    }

    pub(crate) fn owner(&self, volume: &str) -> Option<&Address> { self.0.iter().find(|(_, held)| held.volume == volume).map(|(point, _)| &point.replica.owner) }

    pub(crate) fn require_exclusive(&self, owner: &Address, volume: &str, storage: &VolumeStorage) -> Result<(), RecordError> {
        let is_shared = |held: &Retained| held.volume == volume || storage.directory().is_some_and(|directory| held.storage.directory() == Some(directory));
        let conflict = self.0.iter().find(|(point, held)| point.replica.owner != *owner && is_shared(held));
        RecordError::retained(conflict.map(|(other, _)| format!("{volume} would reuse storage held by {other}")))
    }

    pub(crate) fn mount(&mut self, project: &Project, replica: &Replica, paths: impl IntoIterator<Item = String>) -> Vec<Mount> {
        let mounted = paths.into_iter().map(|path| {
            let point = MountPoint { replica: replica.clone(), path: path.clone() };
            let held = self.0.entry(point).or_insert_with(|| Retained { volume: project.container_name(Uuid::new_v4().simple()), created: None, .. });
            Mount { typ: Some(MountType::VOLUME), source: Some(held.volume.clone()), target: Some(path), ..Mount::default() }
        });
        mounted.collect()
    }

    pub(crate) fn unplaced<'held>(&'held self, placed: &'held BTreeSet<Replica>) -> impl Iterator<Item = (&'held MountPoint, &'held Retained)> {
        self.0.iter().filter(move |(point, _)| !placed.contains(&point.replica))
    }

    pub(crate) fn stranded<'held>(&'held self, placed: &'held BTreeSet<Replica>, runs: impl Fn(&Replica) -> bool) -> impl Iterator<Item = (&'held Address, String)> {
        let is_empty = |replica: &&Replica| !self.0.keys().any(|point| point.replica == **replica);
        let running = self.unplaced(placed).filter(move |(point, held)| held.disk().is_none() && runs(&point.replica)).unique_by(|(point, _)| &point.replica.owner);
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
            let reason = held.refusal(point, standing).filter(|_| held.disk().is_none() && (standing.is_some() || observed.volumes_complete))?;
            Some((&point.replica, reason))
        })
    }
}

// --- [CREDENTIALS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct InstanceRecord<'record> {
    pub(crate) name: &'record Name,
    pub(crate) instance: &'record Instance,
}

impl<'record> InstanceRecord<'record> {
    pub(crate) fn ownership(self) -> Result<&'record Ownership, PlanError> { self.instance.ownership.as_deref().ok_or_else(|| PlanError::unrecorded(self.name)) }

    pub(crate) fn port(self, port: NonZero<u16>) -> Result<NonZero<u16>, RecordError> { self.instance.ports.get(&port).copied().ok_or_else(|| self.missing(format!("loopback port for port {port}"))) }

    pub(crate) fn secret(self, word: Generated) -> Result<&'record SecretString, RecordError> { self.instance.secrets.get(&word).ok_or_else(|| self.missing(word.to_string())) }

    pub(crate) fn administrator(self, bootstrap: &'static str) -> Result<(&'record str, &'record SecretString), RecordError> {
        Ok((self.instance.credentials.administrator.as_deref().unwrap_or(bootstrap), self.secret(Generated::Password)?))
    }

    pub(crate) fn login(self, share: &str) -> Result<(&'record str, &'record SecretString), RecordError> { self.instance.login(share).ok_or_else(|| self.missing(format!("login of `{share}`"))) }

    pub(crate) fn credential(self, share: &str, word: Generated) -> Result<&'record SecretString, RecordError> {
        self.instance.share_secret(share, word).ok_or_else(|| self.missing(format!("{word} of `{share}`")))
    }

    fn missing(self, field: String) -> RecordError { RecordError::Missing { instance: self.name.clone(), field } }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, strum::EnumDiscriminants, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[strum_discriminants(name(CredentialKind))]
pub enum ShareCredentials {
    Login {
        #[serde_as(serialize_as = "Exposed")]
        #[schemars(with = "String")]
        password: SecretString,
    },
    Key {
        #[serde_as(serialize_as = "Exposed")]
        #[schemars(with = "String")]
        id: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        #[schemars(with = "String")]
        secret: SecretString,
    },
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Credentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) administrator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) former_administrator: Option<Authority>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) logins: BTreeMap<String, Login>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) overlapping_logins: BTreeMap<String, Login>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    pub(crate) overlapping_keys: BTreeMap<String, SecretString>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) generations: BTreeMap<String, Uuid>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) data: BTreeMap<String, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) revoked: BTreeSet<String>,
}

impl Credentials {
    pub(crate) fn sign_in_as(&mut self, role: &str, login: &Login) {
        drop(match Some(login).filter(|login| login.user != role) {
            Some(login) => self.logins.insert(role.to_owned(), login.clone()),
            None => self.logins.remove(role),
        });
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.administrator.is_none()
            && self.former_administrator.is_none()
            && self.logins.is_empty()
            && self.overlapping_logins.is_empty()
            && self.overlapping_keys.is_empty()
            && self.generations.is_empty()
            && self.data.is_empty()
            && self.revoked.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Authority {
    Login(Login),
    Bucket(BucketKey),
}

impl Authority {
    pub(crate) fn login(&self) -> Option<(&str, &SecretString)> {
        match self {
            Self::Login(login) => Some((&login.user, &login.password)),
            Self::Bucket(_) => None,
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BucketKey {
    #[serde_as(serialize_as = "Exposed")]
    pub(crate) id: SecretString,
    #[serde_as(serialize_as = "Exposed")]
    pub(crate) secret: SecretString,
}

impl BucketKey {
    pub(crate) fn generate(random: &mut impl CryptoRng) -> Self { Self { id: draw(Generated::AccessKeyId, random), secret: draw(Generated::SecretAccessKey, random) } }

    pub(crate) fn access(&self) -> zirbana_accounts::aws_sdk::AccessKey<'_> {
        use secrecy::ExposeSecret;
        zirbana_accounts::aws_sdk::AccessKey { id: self.id.expose_secret(), secret: self.secret.expose_secret(), session_token: None }
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Login {
    pub(crate) user: String,
    pub(crate) object: String,
    #[serde_as(serialize_as = "Exposed")]
    pub(crate) password: SecretString,
}

impl Login {
    pub(crate) fn generate(object: &str) -> Self {
        Self { user: format!("login_{}", Uuid::new_v4().simple()), object: object.to_owned(), password: draw(Generated::Password, &mut rand::rand_core::UnwrapErr(rand::rngs::SysRng)) }
    }

    pub(crate) fn issued<'login>(&'login self, principal: &'login str) -> IssuedLogin<'login> { IssuedLogin { user: &self.user, principal, password: &self.password, database: &self.object, .. } }
}

#[derive(Debug)]
pub struct CredentialRequest<'part> {
    pub instance: Name,
    pub volume: Option<&'part str>,
    pub secrets: &'part [Generated],
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VOLUMES]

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

// --- [CREDENTIALS]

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
    let Instance { shares, credentials, .. } = record.instances.entry(instance.clone()).or_default();
    asked.into_iter().for_each(|(share, kind)| {
        credentials.revoked.remove(share);
        let held = shares.remove(share).filter(|held| CredentialKind::from(held) == kind);
        let credential = held.unwrap_or_else(|| {
            credentials.data.insert(share.to_owned(), Builder::from_random_bytes(random.random()).into_uuid());
            match kind {
                CredentialKind::Login => ShareCredentials::Login { password: draw(Generated::Password, &mut random) },
                CredentialKind::Key => {
                    let BucketKey { id, secret } = BucketKey::generate(&mut random);
                    ShareCredentials::Key { id, secret }
                }
            }
        });
        shares.insert(share.to_owned(), credential);
    });
    record
}

// --- [PORTS]

pub async fn assign_ports<Slot: Ord + Clone, Reservation, E>(
    recorded: &BTreeMap<Slot, NonZero<u16>>,
    wanted: impl IntoIterator<Item = Slot>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
    candidates: impl IntoIterator<Item = NonZero<u16>>,
    reserve: impl AsyncFn(NonZero<u16>) -> Result<Option<Reservation>, E>,
) -> Result<(BTreeMap<Slot, NonZero<u16>>, Vec<Reservation>), E> {
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let unavailable = recorded.values().chain(published).chain(refused).copied().collect::<BTreeSet<_>>();
    let usable = wanted.iter().filter_map(|slot| recorded.get_key_value(slot)).filter(|(_, port)| !refused.contains(*port)).unique_by(|&(_, port)| *port);
    let keeping = usable.map(async |(slot, &port)| {
        let reserved = if published.contains(&port) { Some(None) } else { reserve(port).await?.map(Some) };
        Ok::<_, E>(reserved.map(|reservation| ((slot.clone(), port), reservation)))
    });
    let (kept, held): (BTreeMap<_, _>, Vec<_>) = join_all(keeping).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, E>>()?.into_iter().unzip();
    let missing = wanted.into_iter().filter(|slot| !kept.contains_key(slot)).collect::<Vec<_>>();
    let candidates = stream::iter(candidates.into_iter().filter(|port| !unavailable.contains(port)).map(Ok::<_, E>));
    let free = candidates.try_filter_map(async |port| Ok(reserve(port).await?.map(|reservation| (port, reservation))));
    let (drawn, reservations): (Vec<_>, Vec<_>) = free.take(missing.len()).try_collect::<Vec<_>>().await?.into_iter().unzip();
    let assigned = kept.into_iter().chain(iter::zip(missing, drawn)).collect();
    Ok((assigned, held.into_iter().flatten().chain(reservations).collect()))
}
