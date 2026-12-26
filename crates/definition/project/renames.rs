use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::app::process::Process;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::{ArchiveDeletion, Backups, Environment, Override};
use crate::hosting::{Instance, Place, Workload};
use crate::machine::assets::{Disk, DiskSnapshot, Image, ReservedAddress, SnapshotSource};
use crate::machine::{Connection, Machine, Retirement};
use crate::monitoring::{Monitoring, Objective, Rehearsals};
use crate::names::Name;
use crate::network::{StaticRoute, Subnet, Vpc};
use crate::project::{Declaration, invalid_alias};
use crate::reference::{Address, Id, Kind, ProcessReference, Segment};
use crate::resource::Request;
use crate::route::{Ingress, Route, Target};
use crate::telemetry::{Collection, ObservationStore};
use crate::values::ProgramValue;
use crate::volume::Volume;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Rename: Sized {
    #[must_use]
    fn renamed(self, renames: &Renames) -> Self;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Renames {
    aliases: BTreeMap<Address, Option<Address>>,
    #[serde(skip)]
    applied: Option<Arc<Mutex<BTreeMap<Address, Address>>>>,
}

impl Renames {
    pub(crate) fn new(declarations: &[Declaration<'_>]) -> Self {
        let aliases = declarations.iter().flat_map(|declaration| declaration.aliases().iter().map(|former| (former, &declaration.address)));
        let mut renames = Self::default();
        for (former, current) in aliases.sorted_by_key(|(former, _)| former.segments().len()) {
            let address = renames.rewrite_ancestors(former);
            if invalid_alias(current, former).is_some() || address != *current && declarations.iter().any(|declaration| declaration.address == address) {
                renames.aliases.insert(address, None);
            } else if address != *current {
                renames.aliases.entry(address).and_modify(|held| *held = held.take().filter(|target| target == current)).or_insert_with(|| Some(current.clone()));
            }
        }
        renames
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.aliases.is_empty() }

    #[must_use]
    pub fn affects(&self, kinds: &[Kind]) -> bool { self.aliases.keys().any(|address| kinds.contains(&address.kind())) }

    #[must_use]
    pub fn conflict(&self) -> Option<&Address> { self.aliases.iter().find_map(|(former, target)| target.as_ref().is_none_or(|current| self.current(current) != *current).then_some(former)) }

    #[must_use]
    pub fn name<const KIND: Kind>(&self, name: Name) -> Name
    where Id<KIND>: Rename {
        Id::<KIND>::try_from(name.clone()).map_or(name, |id| id.renamed(self).into())
    }

    #[must_use]
    pub fn current(&self, recorded: &Address) -> Address {
        let relocated = self.rewrite_ancestors(recorded);
        let Some(Some(current)) = self.aliases.get(&relocated) else { return relocated };
        self.applied.iter().for_each(|applied| drop(applied.lock().insert(recorded.clone(), current.clone())));
        current.clone()
    }

    pub fn apply<T, E>(&self, change: impl FnOnce(&Self) -> Result<T, E>) -> Result<(T, BTreeMap<Address, Address>), E> {
        let applied = Arc::new(Mutex::default());
        let changed = change(&Self { aliases: self.aliases.clone(), applied: Some(Arc::clone(&applied)) })?;
        Ok((changed, core::mem::take(&mut *applied.lock())))
    }

    pub(crate) fn rewrite_ancestors(&self, address: &Address) -> Address {
        let Some(parent) = address.parent() else { return address.clone() };
        let current = self.current(&parent);
        match (current.root(), address.segments()) {
            (_, [.., Segment::Machine(machine)]) => current.child(Segment::Machine(self.name::<{ Kind::Machine }>(machine.clone()))),
            (Segment::Network(local), [_, Segment::Peering(peer)]) => Address::peering(local, &self.name::<{ Kind::Network }>(peer.clone())),
            _ => address.moved(&parent, &current).unwrap_or_else(|| address.clone()),
        }
    }
}

// --- [REFERENCES] ----------------------------------------------------------------------

impl Rename for Address {
    fn renamed(self, renames: &Renames) -> Self { renames.current(&self) }
}

impl<const KIND: Kind> Rename for Id<KIND>
where
    for<'id> Address: From<&'id Self>,
    for<'address> Self: TryFrom<&'address Address>,
{
    fn renamed(self, renames: &Renames) -> Self { Self::try_from(&renames.current(&Address::from(&self))).unwrap_or(self) }
}

impl<T: Rename> Rename for Option<T> {
    fn renamed(self, renames: &Renames) -> Self { self.map(|value| value.renamed(renames)) }
}

impl<T: Rename> Rename for Box<T> {
    fn renamed(self, renames: &Renames) -> Self { Self::new((*self).renamed(renames)) }
}

impl<K: Ord, T: Rename> Rename for BTreeMap<K, T> {
    fn renamed(self, renames: &Renames) -> Self { self.into_iter().map(|(key, value)| (key, value.renamed(renames))).collect() }
}

impl<T: Rename> Rename for Vec<T> {
    fn renamed(self, renames: &Renames) -> Self { self.into_iter().map(|value| value.renamed(renames)).collect() }
}

impl<T: Rename> Rename for NEVec<T> {
    fn renamed(self, renames: &Renames) -> Self { self.into_nonempty_iter().map(|value| value.renamed(renames)).collect() }
}

impl<T: Rename + Ord> Rename for BTreeSet<T> {
    fn renamed(self, renames: &Renames) -> Self { self.into_iter().map(|value| value.renamed(renames)).collect() }
}

macro_rules! references {
    ($($item:ty { $($field:ident),+ }),+ $(,)?) => {
        $(impl Rename for $item {
            fn renamed(self, renames: &Renames) -> Self { Self { $($field: self.$field.renamed(renames),)+ ..self } }
        })+
    };
}

references! {
    App { id, resources, env, processes },
    Process { mounts, env },
    ProcessReference { app },
    Container { id, mounts, env },
    Daemon { id, after, env },
    Environment {
        machines, disks, volumes, snapshots, addresses, images, retire_machines, networks, backup, instances, apps, place,
        routes, ingress, collection, objectives, monitoring, overrides, containers, daemons
    },
    Machine { id, connection },
    Connection { jump },
    Disk { id, on, snapshot },
    Volume { id, disk },
    DiskSnapshot { id, source },
    ReservedAddress { id, on },
    Image { id, machine },
    Retirement { machine },
    Vpc { id, peers, subnets },
    Subnet { machines, routes },
    StaticRoute { via },
    Backups { deletion },
    ArchiveDeletion { on },
    Instance { id, serves, volume },
    Place { workload, on },
    Route { target },
    Ingress { machine },
    Collection { store },
    ObservationStore { on },
    Objective { on },
    Monitoring { on, probe_from, rehearsals },
    Rehearsals { on },
    Override { app },
}

impl Rename for Request {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Process(process) => Self::Process(process.renamed(renames)),
            Self::Postgres(_) | Self::Bucket(_) | Self::Cache(_) | Self::Kv(_) | Self::Stream(_) | Self::Queue(_) | Self::Receive(_) | Self::Identity(_) => self,
        }
    }
}

impl Rename for ProgramValue {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::ConnectionField { app, key, field } => Self::ConnectionField { app: app.renamed(renames), key, field },
            Self::AppSetting { app, key } => Self::AppSetting { app: app.renamed(renames), key },
            Self::MachineAddress { machine, local } => Self::MachineAddress { machine: machine.renamed(renames), local },
            Self::Join { parts } => Self::Join { parts: parts.renamed(renames) },
            Self::PublicUrl { domain, local } => {
                let destination = renames.current(&Segment::Route(domain.clone()).into());
                let domain = destination.root().try_as_route_ref().cloned().unwrap_or(domain);
                Self::PublicUrl { domain, local }
            }
            Self::NamedSecret { .. } | Self::Text(_) => self,
        }
    }
}

impl Rename for SnapshotSource {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Disk(disk) => Self::Disk(disk.renamed(renames)),
            Self::Machine(machine) => Self::Machine(machine.renamed(renames)),
        }
    }
}

impl Rename for Workload {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Declared(address) => Self::Declared(renames.current(&address)),
            Self::Service(_) => self,
        }
    }
}

impl Rename for Target {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::Declared(address) => Self::Declared(renames.current(&address)),
            Self::Identity => self,
        }
    }
}
