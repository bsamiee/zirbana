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
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as, skip_serializing_none};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::machine::{Asset, AssetKey, Assets};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Owner};
use zirbana::route::Route;
use zirbana_accounts::Observation;
use zirbana_compute::machines::Receipt;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine, requirements};
use zirbana_placement::postgres::Installation;
use zirbana_provisioning::claim::{Rules, Shared, requests};
use zirbana_provisioning::journal::{Policy, Provisioning, Refusal};
use zirbana_provisioning::reconciler::History;
use zirbana_state::environment::{Claim, Exposed, Snapshot};
use zirbana_state::journal::{Journal, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::{DeploymentError, RecordError};

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Deployed {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub servers: BTreeMap<Name, Allocation>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, DisplayFromStr>")]
    pub volumes: BTreeMap<Name, Name>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub service_containers: BTreeMap<String, String>,
    pub record: Record,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Box<Environment>>,
}

impl Deployed {
    fn removed(state: &mut Snapshot<Self>, target: &OperationTarget) -> Vec<OperationTarget> {
        match target {
            OperationTarget::Machine(machine) => {
                state.contents.servers.remove(machine.name());
                state.contents.hosts.remove(machine.name());
                Vec::new()
            }
            OperationTarget::ManagedDatabase(name) if !state.contents.volumes.contains_key(name) => {
                state.contents.record.instances.remove(name);
                Vec::new()
            }
            OperationTarget::VirtualNetwork(parent) => {
                let journal = state.journal();
                let contained = journal.iter().map(|(id, _)| &id.target).filter(|held| match held {
                    OperationTarget::InternetAccess(network) | OperationTarget::Subnet { network, .. } => network == parent && journal.current(held).is_some(),
                    _ => false,
                });
                contained.unique_by(ToString::to_string).cloned().collect()
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn declaration(&self, journal: &Journal, current: &Environment) -> Environment {
        let live = |target: OperationTarget| journal.current(&target).is_some();
        let prior = self.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(current.id.clone()));
        let sources = prior.machine_assets.0.iter().filter(|asset| live(asset.key().into())).filter_map(Asset::dependency).collect::<Vec<_>>();
        let missing = |key: &AssetKey| current.machine_assets.0.iter().all(|asset| asset.key() != *key);
        let assets = prior.machine_assets.0.into_iter().filter(|asset| missing(&asset.key()) && (live(asset.key().into()) || sources.contains(&asset.key()))).collect::<Vec<_>>();
        let needed = |id: &Id<{ Kind::Machine }>| {
            live(OperationTarget::Machine(id.clone()))
                || self.hosts.contains_key(id.name())
                || self.servers.contains_key(id.name())
                || assets.iter().any(|asset| asset.scope() == Some(id) || asset.attachment() == Some(id))
        };
        let machines = prior.machines.into_iter().filter(|machine| needed(&machine.id) && current.machines.iter().all(|held| held.id != machine.id)).collect::<Vec<_>>();
        let networks = prior.networks.into_iter().filter(|network| live(OperationTarget::VirtualNetwork(network.name.clone())) && current.networks.iter().all(|held| held.name != network.name));
        let zoned = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        let published = journal.iter().any(|(id, _)| matches!(id.target, OperationTarget::Route(_) | OperationTarget::Tunnel { .. }) && live(id.target.clone()));
        let routes = prior.routes.into_iter().filter(|route| published && zoned.iter().all(|held| (&held.zone, &held.edge) != (&route.zone, &route.edge))).collect::<Vec<_>>();
        Environment {
            networks: current.networks.iter().cloned().chain(networks).collect(),
            machines: current.machines.iter().cloned().chain(machines).collect(),
            machine_assets: Assets(current.machine_assets.0.iter().cloned().chain(assets).collect()),
            routes: zoned.into_iter().chain(routes).collect(),
            ..Environment::new(current.id.clone())
        }
    }
}

pub(crate) fn provisioning<'claim, 'store>(claim: &'claim mut Claim<'store, Deployed>, revision: Revision, deadline: Option<Instant>) -> Provisioning<Shared<'claim, 'store, Deployed>> {
    let machine = |target: &OperationTarget, inputs: &Value| match target {
        OperationTarget::Machine(machine) | OperationTarget::Retirement(machine) | OperationTarget::Gateway(machine) | OperationTarget::GuestForwarding(machine) => Some(machine.clone()),
        _ => inputs.get("machine").and_then(|machine| Id::deserialize(machine).ok()),
    };
    Provisioning { journal: Shared::new(claim, revision, Rules { machine, removed: Deployed::removed }), policy: if deadline.is_some() { Policy::Submit } else { Policy::Observe }, deadline }
}

pub(crate) fn history(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<History, DeploymentError> { Ok(History::read(&requests(state, target)?)?) }

pub(crate) fn identified<T: Serialize>(held: &History, target: &OperationTarget, found: Option<&Observation<T>>) -> Result<(), DeploymentError> {
    held.check(found).map_err(|fault| Refusal { address: target.clone(), fault }.into())
}

pub(crate) fn origin<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    let journal = state.journal();
    let removed = journal.latest_where(target, |id, held| id.action == OperationAction::Retire && held.outcome() == Some(&OperationOutcome::Applied)).map(|(_, held)| held.sequence());
    let standing = journal.iter().filter(|(id, held)| id.target == *target && !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })));
    let acquired =
        standing.filter(|(id, held)| matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Capture) && removed.is_none_or(|removed| held.sequence() > removed));
    acquired.min_by_key(|(_, held)| held.sequence())
}

pub(crate) fn recorded<T: DeserializeOwned>(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<T>, DeploymentError> { Ok(history(state, target)?.resource()?) }

#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub request: String,
    pub launch: Option<String>,
    pub dispatch: Option<Dispatch>,
    #[serialize_always]
    pub id: Option<String>,
    pub immutable_id: Option<String>,
    pub scope: Option<Value>,
    pub operation: Option<OperationId>,
    pub receipt: Option<Receipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dispatch {
    Prepared,
    Sending,
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

impl Record {
    pub(crate) fn stored<'record>(&'record self, name: &'record Name) -> Result<InstanceRecord<'record>, PlanError> {
        self.instances.get(name).map(|instance| InstanceRecord { name, instance }).ok_or_else(|| PlanError::unrecorded(name))
    }

    pub(crate) fn place<'part, P: 'part>(mut self, placed: impl IntoIterator<Item = (&'part zirbana_placement::services::Instance<P>, ServiceEngine)>) -> Result<Self, RecordError> {
        let placed = placed.into_iter().collect::<Vec<_>>();
        let stored = self.instances.iter().filter_map(|(name, held)| Some((name, held.ownership.as_deref()?))).collect::<BTreeMap<_, _>>();
        let holders = stored.iter().flat_map(|(&name, held)| held.shares.values().map(move |owner| (owner, name))).collect::<BTreeMap<_, _>>();
        RecordError::retained(placed.iter().flat_map(|&(instance, requested)| {
            let (name, held) = (instance.name(), stored.get(instance.name()).copied());
            let identity = (instance.category, requested, instance.declared().is_some());
            let changed = held
                .filter(|held| (held.category, held.engine, held.declared) != identity)
                .map(|Ownership { category, engine, declared, .. }| format!("{name} already belongs to a {} {engine} instance of {category}", if *declared { "declared" } else { "derived" }));
            let claimed = instance.shares.iter().flat_map(|share| {
                let (native_name, owner) = (&share.native_name, &share.owner);
                let taken = held.and_then(|held| held.shares.get(native_name)).filter(|&held| held != owner).map(|held| format!("{name}/{native_name} belongs to {held}, requested by {owner}"));
                let moved = holders.get(owner).filter(|&&holder| holder != name).map(|holder| format!("{owner} is stored on {holder}, requested on {name}"));
                [taken, moved].into_iter().flatten()
            });
            changed.into_iter().chain(claimed).collect::<Vec<_>>()
        }))?;
        placed.into_iter().filter(|(instance, engine)| requirements(instance.category, *engine).is_some_and(|service| service.volume.is_some())).for_each(|(instance, engine)| {
            let ownership = self
                .instances
                .entry(instance.name().clone())
                .or_default()
                .ownership
                .get_or_insert_with(|| Box::new(Ownership { category: instance.category, engine, declared: instance.declared().is_some(), shares: BTreeMap::new() }));
            ownership.shares.extend(instance.shares.iter().map(|share| (share.native_name.clone(), share.owner.clone())));
        });
        Ok(self)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ownership {
    category: ServiceKind,
    engine: ServiceEngine,
    declared: bool,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    shares: BTreeMap<String, Owner>,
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
    pub(crate) fn share_owner(&self, share: &str) -> Option<&Owner> { self.ownership.as_ref()?.shares.get(share) }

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

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Replaced {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub was: NonZero<u16>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
