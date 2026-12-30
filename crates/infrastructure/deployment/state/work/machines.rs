use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_with::{hex::Hex, serde_as};
use zirbana::app::process::Liveness;
use zirbana::daemon::{CommandLine, Readiness, WorkingDirectory};
use zirbana::file::{FileMode, FilePath};
use zirbana::machine::upkeep::{KernelSetting, KernelValue, Maintenance, Package};
use zirbana::machine::{BootDisk, Capacity, Machine, ServerConnection};
use zirbana::names::{PrivateText, UserName};
use zirbana::quantities::{Duration, Size};
use zirbana::reference::{Address, Id, Kind, Origin, RecordedAddress};
use zirbana::schedule::Schedule;
use zirbana_accounts::ObjectReference;
use zirbana_firewall::Policy;
use zirbana_service_manager::supervision::{Attempts, Limits, Logs, Restart, Scope, ServiceReload, Start, Stop};
use zirbana_state::exchange::Receipt;

use super::Rewrite;
use super::registration::Registration;
use super::workloads::{Generation, Program};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MachineOrder {
    pub capacity: Capacity,
    pub origin: Origin,
    pub login: Option<ServerConnection>,
    pub boot: Option<BootDisk>,
}

impl From<&Machine> for MachineOrder {
    fn from(machine: &Machine) -> Self { Self { capacity: machine.capacity.clone(), origin: machine.origin.clone(), login: machine.server(), boot: machine.boot.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostKey {
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetiredMachine {
    pub object: Option<ObjectReference>,
}

// --- [HOSTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Runtime {
    pub engine: Engine,
    pub upkeep: Option<HostUpkeep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Engine {
    Unread,
    Missing { release: String },
    Running { id: Option<String>, registries: BTreeSet<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostUpkeep {
    pub packages: BTreeSet<Package>,
    pub files: BTreeMap<FilePath, HostFile>,
    pub sysctls: BTreeMap<KernelSetting, KernelValue>,
    pub firewall: bool,
    pub maintenance: Option<Maintenance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostFile {
    pub mode: FileMode,
    pub sha256: PrivateText,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostRuntime {
    pub engine: Option<String>,
    pub firewall: Option<BTreeSet<Policy>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstalledRules {
    pub host_key: String,
    pub policies: BTreeSet<Policy>,
}

// --- [DAEMONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Daemon {
    pub on: Option<Id<{ Kind::Machine }>>,
    pub platform: Option<String>,
    pub command: CommandLine,
    pub binary: Binary,
    pub scope: Scope,
    pub cwd: Option<WorkingDirectory>,
    pub user: Option<UserName>,
    pub limits: Limits<Size>,
    pub after: BTreeSet<Address>,
    pub logs: Option<Logs<Size>>,
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    pub ready: Option<Readiness<NonZero<u16>>>,
    pub live: Option<Liveness<NonZero<u16>>>,
    pub reload: Option<ServiceReload>,
    pub stop: Stop<Duration>,
    pub schedule: Option<Schedule>,
    pub timeout: Option<Duration>,
    pub program: Program,
    pub credentials: BTreeSet<Generation>,
    pub imports: BTreeMap<RecordedAddress, Receipt>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Binary {
    Installed,
    Uploaded {
        file: PathBuf,
        #[serde_as(as = "Option<Hex>")]
        sha256: Option<[u8; 32]>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Unit {
    pub settings: BTreeMap<String, Vec<String>>,
    pub enabled: bool,
    pub process: Option<Activity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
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
