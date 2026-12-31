use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_with::{hex::Hex, serde_as};
use uuid::Uuid;
use zirbana::daemon::{self, Supervision};
use zirbana::file::{FileMode, FilePath};
use zirbana::machine::upkeep::{KernelSetting, KernelValue, Maintenance, Package};
use zirbana::machine::{BootDisk, Capacity, Machine, ServerConnection};
use zirbana::names::PrivateText;
use zirbana::reference::{Origin, RecordedAddress};
use zirbana_firewall::Policy;
use zirbana_placement::candidates::Assignment;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_state::exchange::Receipt;

use super::registration::Registration;
use super::workloads::{Generation, Program};
use super::{Infrastructure, Rewrite, stored};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[stored]
pub struct MachineOrder {
    pub capacity: Capacity,
    pub origin: Origin,
    pub login: Option<ServerConnection> = None,
    pub boot: Option<BootDisk> = None,
}

impl From<&Machine> for MachineOrder {
    fn from(machine: &Machine) -> Self { Self { capacity: machine.capacity.clone(), origin: machine.origin.clone(), login: machine.server(), boot: machine.boot.clone() } }
}

#[stored]
pub struct HostKey {
    pub key: Option<String> = None,
}

// --- [HOSTS]

#[stored]
pub struct Runtime {
    pub engine: Engine,
    pub upkeep: Option<HostUpkeep> = None,
}

#[stored]
pub enum Engine {
    Unread,
    Missing { release: String },
    Running { id: Option<String>, registries: BTreeSet<String> },
}

#[stored]
pub struct HostUpkeep {
    pub packages: BTreeSet<Package> = BTreeSet::new(),
    pub files: BTreeMap<FilePath, HostFile> = BTreeMap::new(),
    pub sysctls: BTreeMap<KernelSetting, KernelValue> = BTreeMap::new(),
    pub firewall: bool = false,
    pub maintenance: Option<Maintenance> = None,
}

#[stored]
pub struct HostFile {
    pub mode: FileMode,
    pub sha256: PrivateText,
}

#[stored(Default)]
pub struct HostRuntime {
    pub engine: Option<String> = None,
    pub firewall: Option<Policy> = None,
}

#[stored]
pub(crate) struct InstalledRules {
    pub owner: Uuid,
    pub host_key: String,
    pub policy: Policy,
}

// --- [DAEMONS]

#[stored(flattened)]
pub struct Daemon {
    pub on: Assignment,
    #[serde(flatten)]
    pub declared: daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>,
    pub platform: Option<String> = None,
    #[serde_as(as = "Option<Hex>")]
    pub binary_sha256: Option<[u8; 32]> = None,
    pub program: Program,
    pub credentials: BTreeSet<Generation> = BTreeSet::new(),
    pub imports: BTreeMap<RecordedAddress, Receipt> = BTreeMap::new(),
}

#[stored]
pub struct Unit {
    pub settings: BTreeMap<String, Vec<String>> = BTreeMap::new(),
    pub enabled: bool = false,
    pub process: Option<Activity> = None,
}

#[stored(Copy)]
pub enum Activity {
    Running,
    Stopped,
}

#[serde_as]
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, Rewrite, derive_more::Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnitSecrets {
    #[debug("{:?}", variables.keys())]
    #[serde_as(as = "BTreeMap<_, Hex>")]
    pub variables: BTreeMap<String, [u8; 32]>,
    pub registration: Option<Registration>,
}

zirbana::Rewrite! { Infrastructure: Policy }
