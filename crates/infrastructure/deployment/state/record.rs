use core::{fmt, iter, mem, num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, MapPreventDuplicates, SerializeDisplay, serde_as, skip_serializing_none};
use zirbana::errors::InvalidValue;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, FormerAddress, Id, Kind, RecordedName, Rewrite, Rewriter, Segment};
use zirbana::values::SettingValue;
use zirbana::{hosting::ServiceKind, names::Name};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::services::{Hosting, NativeNames, ServicePlacement, Share};
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, POOLER_PORT};
use zirbana_provisioning::outputs::Secret;
use zirbana_state::records::Fingerprint;

use super::logins::{self, Credential, Login, MemberCredentials, PasswordLogin};
use super::volumes::{VolumeSource, Volumes};
use super::work::{Infrastructure, Rewrite, stored};
use crate::definition::disclosure::Disclose;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVICES]

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<RecordedName, Instance>,
}

impl Record {
    pub const fn is_empty(&self) -> bool { self.instances.is_empty() }

    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> { self.instances.values().flat_map(Instance::owners) }

    pub(crate) fn server(&self, address: &Address) -> Option<(&Name, &Instance)> { self.instances.iter().find(|(name, held)| held.address(name) == *address).map(|(name, held)| (&name.0, held)) }

    pub(crate) fn address(&self, name: &Name) -> Address { self.instances.get(name).map_or_else(|| Segment::Instance(name.clone()).into(), |held| held.address(name)) }

    // --- [MEMBERS]

    pub(crate) fn members<'record>(&'record self, name: &Name) -> impl Iterator<Item = MemberRecord<'record>> + use<'record> {
        self.instances.get_key_value(name).into_iter().flat_map(|(name, instance)| {
            let stored = InstanceRecord { name, instance };
            instance.members.iter().map(move |(location, member)| MemberRecord { stored, machine: location.machine(), member })
        })
    }

    pub(crate) fn member<'record>(&'record self, name: &Name, machine: Option<&Name>) -> Result<MemberRecord<'record>, PlanError> {
        self.members(name).find(|server| server.machine.map(Id::name) == machine).ok_or_else(|| PlanError::unrecorded(name))
    }

    pub(crate) fn servers_on<'record>(&'record self, machine: Option<&Name>) -> impl Iterator<Item = MemberRecord<'record>> {
        self.instances.keys().flat_map(|name| self.members(name)).filter(move |server| server.machine.map(Id::name) == machine)
    }

    pub(crate) fn pooled_on(&self, machine: &Name) -> impl Iterator<Item = Address> {
        self.instances.iter().filter(move |(_, held)| held.poolers.keys().filter_map(Location::machine).any(|on| on.name() == machine)).map(|(name, held)| held.address(name))
    }

    pub(crate) fn published(&self, name: &Name, machine: Option<&Id<{ Kind::Machine }>>) -> BTreeMap<NonZero<u16>, NonZero<u16>> {
        let pooler = self.instances.get(name).and_then(|held| held.poolers.get(&Location::from(machine))).map(|pooler| (POOLER_PORT, pooler.port));
        let server = self.member(name, machine.map(Id::name)).into_iter().flat_map(|server| server.member.ports.clone());
        server.chain(pooler).collect()
    }

    pub(crate) fn has_data(&self, name: &Name, on: &Name) -> bool { self.member(name, Some(on)).is_ok_and(|server| server.member.slot.is_some()) }

    pub(crate) fn has_certificate(&self, name: &Name) -> bool { self.members(name).any(|server| server.member.has_certificate) }

    pub(crate) fn only<'record>(&'record self, name: &Name) -> Result<MemberRecord<'record>, PlanError> { self.members(name).exactly_one().map_err(|_| PlanError::unrecorded(name)) }

    pub(crate) fn leave(&mut self, placed: &zirbana_placement::services::Instance<Hosting>) {
        let held = self.instances.get_mut(placed.name()).filter(|held| !held.keeps_data());
        held.into_iter().for_each(|held| held.members.retain(|location, _| location.machine().is_none_or(|machine| placed.hosting.runs_on(machine.name()))));
    }

    pub fn ports(&self, machine: Option<&Name>) -> BTreeMap<(Name, ListeningPort), NonZero<u16>> {
        let servers = self.servers_on(machine).flat_map(|server| server.member.listening().map(move |(listening, native)| ((server.name.clone(), listening), native)));
        let poolers = self.instances.iter().flat_map(|(name, held)| held.poolers.iter().map(move |(location, pooler)| (name, location.machine().map(Id::name), pooler.port)));
        servers.chain(poolers.filter(|(_, on, _)| *on == machine).map(|(name, _, native)| ((name.0.clone(), ListeningPort::Pooler), native))).collect()
    }

    pub(crate) fn record_ports(&mut self, machine: Option<&Id<{ Kind::Machine }>>, assigned: BTreeMap<(Name, ListeningPort), NonZero<u16>>) {
        assigned.into_iter().for_each(|((name, listening), native)| {
            let Instance { members, poolers, .. } = self.instances.entry(name.into()).or_default();
            _ = match listening {
                ListeningPort::Server(port) => members.entry(machine.into()).or_default().ports.insert(port, native),
                ListeningPort::Front(process) => members.entry(machine.into()).or_default().fronts.insert(process, native),
                ListeningPort::Pooler => {
                    let pooler = poolers.entry(machine.into()).or_insert_with(|| Pooler { port: native, .. });
                    let former = mem::replace(&mut pooler.port, native);
                    pooler.container = pooler.container.take().filter(|_| former == native);
                    Some(former)
                }
            };
        });
    }

    pub(crate) fn proxy<'record>(&'record self, machine: &Id<{ Kind::Machine }>) -> Option<MemberRecord<'record>> {
        self.servers_on(Some(machine.name())).find(|server| matches!(server.instance.engine(), Some(Engine::ReverseProxy)))
    }

    pub(crate) fn fronting(&self, process: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, NonZero<u16>)> {
        self.instances.values().flat_map(|held| &held.members).filter_map(move |(location, member)| Some((location.machine()?, *member.fronts.get(process)?)))
    }

    pub(crate) fn is_replicated(&self) -> bool { self.instances.values().any(|held| held.members.len() > 1) }

    // --- [INSTANCES]

    pub(crate) fn occupants(&self, volume: &str) -> impl Iterator<Item = Address> {
        self.instances.iter().filter(move |(_, held)| held.volumes().any(|held| held == volume)).flat_map(|(name, held)| iter::once(held.address(name)).chain(held.owners().cloned()))
    }

    pub(crate) fn storage_conflict<P>(&self, volumes: &Volumes, instance: &zirbana_placement::services::Instance<P>) -> Option<String> {
        let owner = instance.address();
        let requested = instance.volume.as_ref().and_then(|volume| volumes.declared(volume)).map(|recorded| recorded.volume.as_str());
        let occupied = requested.and_then(|name| self.occupants(name).find(|held| held.kind() == Kind::Instance && *held != owner));
        let earlier = self.instances.get(instance.name()).into_iter().flat_map(Instance::volumes).collect::<Vec<_>>();
        let moved = match earlier.as_slice() {
            [] => instance.volume.is_some() && volumes.mounted_by(&owner).next().is_some(),
            earlier => requested.is_none_or(|requested| !earlier.contains(&requested)),
        };
        occupied.map(|held| format!("the volume holds data for {held}")).or_else(|| moved.then(|| format!("changing the data volume of {owner} requires a volume transfer")))
    }

    pub(crate) fn is_passing<P>(&self, instance: &zirbana_placement::services::Instance<P>) -> bool {
        self.instances.get(instance.name()).is_some_and(|held| held.logins.values().any(Login::is_passing) || instance.shares.iter().any(|share| held.passes(share)))
    }

    fn durable(&self) -> impl Iterator<Item = (&Name, &Ownership)> {
        self.instances.iter().filter(|(_, held)| held.keeps_data()).filter_map(|(name, held)| Some((&name.0, held.ownership.as_deref()?)))
    }

    pub(crate) fn home(&self, owner: &Address) -> Option<(&Name, &str)> {
        self.instances.iter().find_map(|(name, held)| Some((&name.0, held.ownership.as_deref()?.shares.iter().find(|(_, share)| *share == owner)?.0.as_str())))
    }

    pub(crate) fn readers(&self, owner: &Address) -> impl Iterator<Item = &Address> {
        let object = move |held: &Ownership| held.shares.iter().find(|(_, holder)| *holder == owner).map(|(native, _)| native.clone());
        let held = self.instances.values().filter_map(|held| held.ownership.as_deref()).filter_map(move |held| Some((object(held)?, held)));
        held.flat_map(|(object, held)| held.readers.values().filter(move |reader| reader.object == object).map(|reader| &reader.owner))
    }

    pub(crate) fn stored_in(&self, owner: &Address) -> Option<&Name> { self.home(owner).map(|(name, _)| name).filter(|name| self.instances.get(*name).is_some_and(Instance::keeps_data)) }

    pub(crate) fn proxied(&self) -> impl Iterator<Item = &Name> {
        self.instances.iter().filter(|(_, held)| held.ownership.as_ref().is_some_and(|held| interface(held.category).is_proxied)).map(|(name, _)| &name.0)
    }

    pub(crate) fn native(&self) -> NativeNames {
        let owned = self.instances.iter().filter_map(|(name, held)| Some((&name.0, held.ownership.as_deref()?)));
        let instances = owned.clone().flat_map(|(name, held)| match &held.declared {
            Some(id) => vec![(id.into(), name.clone())],
            None => held.shares.values().map(|owner| (owner.clone(), name.clone())).collect(),
        });
        let resources = owned.flat_map(|(_, held)| held.shares.iter().map(|(native, owner)| (owner.clone(), native.clone())));
        NativeNames { instances: instances.collect(), resources: resources.collect(), ..NativeNames::default() }
    }

    pub(crate) fn stored<'record>(&'record self, name: &'record Name) -> Result<InstanceRecord<'record>, PlanError> {
        self.instances.get(name).map(|instance| InstanceRecord { name, instance }).ok_or_else(|| PlanError::unrecorded(name))
    }

    pub(crate) fn place<'part, P: ServicePlacement + 'part>(&mut self, instances: impl IntoIterator<Item = &'part zirbana_placement::services::Instance<P>>) -> Vec<(Address, DeploymentError)> {
        let placed = instances.into_iter().map(|instance| (instance, instance.hosting.engine().unwrap_or(ServiceEngine::Postgres))).collect::<Vec<_>>();
        let stored = self.durable().collect::<BTreeMap<_, _>>();
        let holders = stored.iter().flat_map(|(&name, held)| held.shares.iter().map(move |(native, owner)| (owner, (name, native.as_str())))).collect::<BTreeMap<_, _>>();
        let refused = placed.iter().filter_map(|&(instance, requested)| {
            let (name, held) = (instance.name(), stored.get(instance.name()).copied());
            let changed = held.filter(|held| !held.is_of(instance, Some(requested))).map(|Ownership { category, engine, declared, shares, .. }| match (declared, &instance.declared) {
                (Some(former), Some(next)) if former != next => {
                    let data = shares.values().map(ToString::to_string).pad_using(1, |_| "other data".to_owned()).join(", ");
                    format!("{name} is the server of {former} and holds {data}. List {former} in the `aliases` of {next} if you renamed it")
                }
                _ => format!("{name} already belongs to a {} {engine} instance of {category}", if declared.is_some() { "declared" } else { "derived" }),
            });
            let claimed = instance.shares.iter().flat_map(|share| {
                let (native_name, owner) = (&share.native_name, &share.owner);
                let taken = held.and_then(|held| held.shares.get(native_name)).filter(|&held| held != owner).map(|held| format!("{name}/{native_name} belongs to {held}, requested by {owner}"));
                let mismatch = holders.get(owner).and_then(|&(holder, native)| {
                    if holder == name {
                        let other = || format!("{owner} holds {native}, which this environment manages, and the declaration states {}. Delete the data at {owner} first", share.object());
                        (native != share.object()).then(other)
                    } else {
                        (!is_exchanged(owner)).then(|| format!("{owner} is stored on {}, requested on {}", self.address(holder), instance.address()))
                    }
                });
                let renewing = self.instances.get(name).filter(|held| held.passes(share) && held.is_renewing(native_name));
                let renewing = renewing.map(|_| {
                    format!("the login `{native_name}` already gets a successor. Finish that first, with `apply` where the login passes to another app, or with `rotate` where a rotation is open")
                });
                [taken.filter(|_| !share.is_read()), mismatch, renewing].into_iter().flatten()
            });
            Some((instance.address(), DeploymentError::retained(changed.into_iter().chain(claimed)).err()?))
        });
        let refused = refused.collect::<Vec<_>>();
        let accepted = placed.into_iter().filter(|(instance, _)| refused.iter().all(|(address, _)| *address != instance.address()));
        let accepted = accepted.filter_map(|(instance, engine)| Some((instance, Engine::of(engine)?)));
        accepted.for_each(|(instance, engine)| {
            let instance_record = self.instances.entry(instance.name().clone().into()).or_default();
            for share in &instance.shares {
                if instance_record.passes(share) {
                    instance_record.pass(share);
                }
            }
            let has_volume = instance_record.volumes().next().is_some();
            let held = &mut instance_record.ownership;
            let earlier = held.take_if(|held| has_volume || held.keeps_data());
            let ownership = held.insert(earlier.unwrap_or_else(|| Box::new(Ownership { category: instance.category, engine, declared: instance.declared.clone(), .. })));
            ownership.shares.retain(|_, owner| !instance.shares.iter().any(|share| share.is_read() && share.owner == *owner));
            ownership.shares.extend(instance.shares.iter().filter(|share| !share.is_read()).map(|share| (share.native_name.clone(), share.owner.clone())));
            let readers = instance.shares.iter().filter(|share| share.is_read());
            ownership.readers = readers.map(|share| (share.native_name.clone(), Reader { owner: share.owner.clone(), object: share.object().to_owned() })).collect();
            let exchanged = instance.shares.iter().map(|share| &share.owner).filter(|owner| is_exchanged(owner)).collect::<BTreeSet<_>>();
            let others = self.instances.iter_mut().filter(|(name, _)| name.0 != *instance.name()).filter_map(|(_, held)| held.ownership.as_mut());
            others.for_each(|held| held.shares.retain(|_, owner| !exchanged.contains(owner)));
        });
        refused
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ownership {
    pub category: ServiceKind,
    pub engine: Engine,
    pub declared: Option<Id<{ Kind::Instance }>> = None,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, Address> = BTreeMap::new(),
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub readers: BTreeMap<String, Reader> = BTreeMap::new(),
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub former: BTreeMap<String, FormerAddress> = BTreeMap::new(),
}

impl Rewrite<Infrastructure> for Ownership {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        let passed = self.logins().filter(|(_, owner)| rewriter.changes_owner(owner)).map(|(login, owner)| (login.clone(), owner.clone().into())).collect::<Vec<_>>();
        let Self { category, engine, declared, shares, readers, former } = self;
        let former = passed.into_iter().chain(former).collect();
        Self {
            category,
            engine: Rewrite::<Infrastructure>::rewritten(engine, rewriter),
            declared: Rewrite::<Infrastructure>::rewritten(declared, rewriter),
            shares: Rewrite::<Infrastructure>::rewritten(shares, rewriter),
            readers: Rewrite::<Infrastructure>::rewritten(readers, rewriter),
            former,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "kebab-case")]
pub enum Engine {
    Postgres(Option<Cluster>),
    KeyValue(zirbana_valkey::Engine),
    ObjectStorage(zirbana_object_storage::servers::Engine),
    ReverseProxy,
}

impl Engine {
    pub(crate) const fn of(engine: ServiceEngine) -> Option<Self> {
        match engine {
            ServiceEngine::Postgres => Some(Self::Postgres(None)),
            ServiceEngine::Valkey => Some(Self::KeyValue(zirbana_valkey::Engine::Valkey)),
            ServiceEngine::Redis => Some(Self::KeyValue(zirbana_valkey::Engine::Redis)),
            ServiceEngine::Seaweedfs => Some(Self::ObjectStorage(zirbana_object_storage::servers::Engine::Seaweedfs)),
            ServiceEngine::Rustfs => Some(Self::ObjectStorage(zirbana_object_storage::servers::Engine::Rustfs)),
            ServiceEngine::Traefik => Some(Self::ReverseProxy),
            ServiceEngine::Zitadel | ServiceEngine::Cloudflared => None,
        }
    }

    pub(crate) const fn administrator(&self) -> Option<&'static str> {
        match self {
            Self::Postgres(_) => Some(ADMINISTRATOR),
            Self::KeyValue(_) => Some(zirbana_valkey::ADMINISTRATOR),
            Self::ObjectStorage(_) | Self::ReverseProxy => None,
        }
    }
}

impl From<&Engine> for ServiceEngine {
    fn from(engine: &Engine) -> Self {
        match engine {
            Engine::Postgres(_) => Self::Postgres,
            Engine::KeyValue(zirbana_valkey::Engine::Valkey) => Self::Valkey,
            Engine::KeyValue(zirbana_valkey::Engine::Redis) => Self::Redis,
            Engine::ObjectStorage(zirbana_object_storage::servers::Engine::Seaweedfs) => Self::Seaweedfs,
            Engine::ObjectStorage(zirbana_object_storage::servers::Engine::Rustfs) => Self::Rustfs,
            Engine::ReverseProxy => Self::Traefik,
        }
    }
}

impl fmt::Display for Engine {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { ServiceEngine::from(self).fmt(out) }
}

#[stored(Default, schemars::JsonSchema)]
pub struct Cluster {
    pub installation: Installation,
    pub system: Option<u64> = None,
}

impl Ownership {
    pub(crate) fn is_of<P>(&self, instance: &zirbana_placement::services::Instance<P>, engine: Option<ServiceEngine>) -> bool {
        (Some(ServiceEngine::from(&self.engine)), self.category, self.declared.as_ref()) == (engine, instance.category, instance.declared.as_ref())
    }

    fn keeps_data(&self) -> bool { interface(self.category).keeps_data }

    pub(crate) fn logins(&self) -> impl Iterator<Item = (&String, &Address)> { iter::chain(&self.shares, self.readers.iter().map(|(login, reader)| (login, &reader.owner))) }

    fn holder(&self, login: &str) -> Option<&Address> { self.shares.get(login).or_else(|| self.readers.get(login).map(|reader| &reader.owner)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Reader {
    pub owner: Address,
    pub object: String,
}

impl Disclose for Instance {
    fn disclosed(self) -> Self { Self { administrator: None, encryption_key: None, member_logins: None, logins: BTreeMap::new(), ..self } }
}

impl Disclose for Record {
    fn disclosed(self) -> Self { Self { instances: self.instances.into_iter().map(|(name, instance)| (name, instance.disclosed())).collect() } }
}

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[schemars(skip)]
    pub administrator: Option<Login> = None,
    #[schemars(skip)]
    pub encryption_key: Option<Secret> = None,
    #[schemars(skip)]
    pub member_logins: Option<MemberCredentials> = None,
    #[schemars(skip)]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub logins: BTreeMap<String, Login> = BTreeMap::new(),
    pub ownership: Option<Box<Ownership>> = None,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[schemars(with = "BTreeMap<String, Member>")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<Location, Member> = BTreeMap::new(),
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[schemars(with = "BTreeMap<String, Pooler>")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub poolers: BTreeMap<Location, Pooler> = BTreeMap::new(),
    pub memory: Option<Size> = None,
    pub cpus: Option<Cpus> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub startup: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub copies: BTreeMap<Address, usize> = BTreeMap::new(),
}

impl Instance {
    pub(crate) fn address(&self, name: &Name) -> Address { self.ownership.as_ref().and_then(|held| held.declared.as_ref()).map_or_else(|| Segment::Instance(name.clone()).into(), Address::from) }

    pub(crate) fn leads_from(&self, on: &Id<{ Kind::Machine }>) -> bool { self.poolers.get(&Location::from(Some(on))).is_some_and(Pooler::is_ready) }

    pub(crate) fn engine(&self) -> Option<&Engine> { self.ownership.as_deref().map(|held| &held.engine) }

    pub(crate) fn cluster(&self) -> Option<&Cluster> { if let Engine::Postgres(cluster) = self.engine()? { cluster.as_ref() } else { None } }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &str> { self.members.values().filter_map(|member| Some(member.volume.as_ref()?.volume.as_str())).unique() }

    pub(crate) fn keeps_data(&self) -> bool { self.volumes().next().is_some() || self.ownership.as_ref().is_some_and(|held| held.keeps_data()) }

    pub(crate) fn is_shared(&self) -> bool { self.ownership.as_ref().is_some_and(|held| !held.shares.is_empty()) }

    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> { self.ownership.iter().flat_map(|held| held.shares.values()) }

    pub(crate) fn data(&self, name: &Name) -> BTreeSet<Address> { self.owners().cloned().pad_using(1, |_| self.address(name).child(Segment::Runtime)).collect() }

    pub(crate) fn passes(&self, share: &Share) -> bool {
        let Some(ownership) = self.ownership.as_deref().filter(|_| self.logins.contains_key(&share.native_name)) else { return false };
        let holder = ownership.holder(&share.native_name);
        ownership.former.contains_key(&share.native_name) || holder.map_or(!share.is_read(), |holder| *holder != share.owner)
    }

    pub fn require_secret(&self, engine: &Engine, volume: Option<&str>) -> Result<(), DeploymentError> {
        let filled = volume.filter(|_| !(self.is_initialized(engine) || matches!(engine, Engine::KeyValue(_))));
        DeploymentError::retained(filled.map(|volume| format!("the store lacks a secret its server reads, and volume `{volume}` may hold data written under it")))
    }

    pub fn initialize(&mut self, engine: &Engine) {
        let drawn = || Some(Login::new(Credential::Password(PasswordLogin::generate(engine.administrator()?.to_owned()))));
        self.administrator = self.administrator.take().or_else(drawn);
        if let Engine::ObjectStorage(_) = engine {
            self.encryption_key.get_or_insert_with(logins::encryption_key);
        }
    }

    pub(crate) const fn is_initialized(&self, engine: &Engine) -> bool {
        match engine {
            Engine::Postgres(_) | Engine::KeyValue(_) => self.administrator.is_some(),
            Engine::ObjectStorage(_) => self.encryption_key.is_some(),
            Engine::ReverseProxy => true,
        }
    }
}

// --- [MEMBERS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, derive_more::Display, Rewrite)]
pub enum Location {
    #[display("local")]
    Local,
    #[display("{_0}")]
    Machine(Id<{ Kind::Machine }>),
}

impl Location {
    pub const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Local => None,
            Self::Machine(machine) => Some(machine),
        }
    }
}

impl From<Option<&Id<{ Kind::Machine }>>> for Location {
    fn from(machine: Option<&Id<{ Kind::Machine }>>) -> Self { machine.map_or(Self::Local, |machine| Self::Machine(machine.clone())) }
}

impl FromStr for Location {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> { if text == "local" { Ok(Self::Local) } else { text.parse().map(Self::Machine) } }
}

#[stored(schemars::JsonSchema)]
pub struct Pooler {
    pub port: NonZero<u16>,
    pub container: Option<String> = None,
}

impl Pooler {
    pub(crate) const fn is_ready(&self) -> bool { self.container.is_some() }
}

#[stored(Default, schemars::JsonSchema)]
pub struct Member {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    #[schemars(with = "BTreeMap<NonZero<u16>, NonZero<u16>>")]
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>> = BTreeMap::new(),
    pub fronts: BTreeMap<Address, NonZero<u16>> = BTreeMap::new(),
    pub volume: Option<VolumeSource> = None,
    pub directory: Option<String> = None,
    pub slot: Option<String> = None,
    pub duty: Option<MemberDuty> = None,
    pub has_certificate: bool = false,
}

#[stored(schemars::JsonSchema)]
pub struct MemberDuty {
    pub settings: Fingerprint,
    pub engine: String,
}

impl Member {
    pub(crate) fn listening(&self) -> impl Iterator<Item = (ListeningPort, NonZero<u16>)> {
        let servers = self.ports.iter().map(|(&port, &native)| (ListeningPort::Server(port), native));
        servers.chain(self.fronts.iter().map(|(process, &native)| (ListeningPort::Front(process.clone()), native)))
    }

    pub(crate) fn forget_data(&mut self) { *self = Self { ports: mem::take(&mut self.ports), fronts: mem::take(&mut self.fronts), ..Self::default() }; }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum ListeningPort {
    #[display("port {_0}")]
    Server(NonZero<u16>),
    #[display("the port of {_0}")]
    Front(Address),
    #[display("the port of its pooler")]
    Pooler,
}

// --- [READING]

#[derive(Debug, Clone, Copy)]
pub(crate) struct InstanceRecord<'record> {
    pub(crate) name: &'record Name,
    pub(crate) instance: &'record Instance,
}

impl<'record> InstanceRecord<'record> {
    pub(crate) fn ownership(self) -> Result<&'record Ownership, PlanError> { self.instance.ownership.as_deref().ok_or_else(|| PlanError::unrecorded(self.name)) }

    pub(crate) fn administrator(self) -> Result<&'record PasswordLogin, DeploymentError> { self.instance.administrator().ok_or_else(|| self.missing("administrator")) }

    pub(crate) fn encryption_key(self) -> Result<&'record Secret, DeploymentError> { self.instance.encryption_key.as_ref().ok_or_else(|| self.missing("encryption key")) }

    pub(crate) fn member_logins(self) -> Result<&'record MemberCredentials, DeploymentError> { self.instance.member_logins.as_ref().ok_or_else(|| self.missing("logins of its members")) }

    pub(crate) fn login(self, role: &str) -> Result<&'record PasswordLogin, DeploymentError> { self.instance.login(role).ok_or_else(|| self.missing(format_args!("login of `{role}`"))) }

    pub(crate) fn missing(self, field: impl fmt::Display) -> DeploymentError { DeploymentError::reported(FailureClass::Refused, format!("the store's record of `{}` holds no {field}", self.name)) }
}

#[derive(Debug, Clone, Copy, derive_more::Deref)]
pub(crate) struct MemberRecord<'record> {
    #[deref]
    pub(crate) stored: InstanceRecord<'record>,
    pub(crate) machine: Option<&'record Id<{ Kind::Machine }>>,
    pub(crate) member: &'record Member,
}

impl MemberRecord<'_> {
    pub(crate) fn administered(self) -> Instance {
        let Instance { administrator, ownership, .. } = self.instance;
        let members = BTreeMap::from([(Location::from(self.machine), Member { ports: self.member.ports.clone(), ..Member::default() })]);
        Instance { administrator: administrator.as_ref().map(Login::settled), ownership: ownership.clone(), members, .. }
    }

    pub(crate) fn port(self, port: NonZero<u16>) -> Result<NonZero<u16>, DeploymentError> {
        self.member.ports.get(&port).copied().ok_or_else(|| self.missing(format_args!("loopback port for port {port}")))
    }
}

zirbana::Rewrite! { Infrastructure: Installation, zirbana_object_storage::servers::Engine }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_exchanged(owner: &Address) -> bool { matches!(owner.kind(), Kind::Queue | Kind::Stream) }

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
