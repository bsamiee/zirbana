use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::filesystem::ExportLocation;
use zirbana::names::Name;
use zirbana::provider::ProviderName;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana_volumes::Export;
use zirbana_volumes::filesystems::{Redundancy, Throughput};
use zirbana_volumes::mounts::Mount;

use super::continuity::PausedWriters;
use super::storage::ProviderScope;
use super::{Rewrite, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostedFilesystem {
    pub scope: ProviderScope,
    pub redundancy: Redundancy,
    pub service: Service,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Service {
    AzureFiles { resource_group: ProviderName, size: Option<Size>, iops: Option<NonZero<u32>>, throughput: Option<NonZero<u32>> },
    Efs { throughput: Throughput, automatic_backups: Option<bool> },
    Filestore { region: Option<ProviderName>, size: Option<Size>, iops: Option<NonZero<u32>>, tier: Option<ProviderName>, network: Option<NetworkReference>, reserved_range: Option<ProviderName> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilesystemDetails {
    pub capacity: Option<NonZero<u64>>,
    pub exports: Vec<Export>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountTarget {
    pub subnet: SubnetReference,
    pub security_groups: Option<BTreeSet<ProviderName>>,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountTargetDetails {
    pub address: IpAddr,
    pub export: Export,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum NetworkReference {
    Declared(Id<{ Kind::Network }>),
    Existing(ProviderName),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SubnetReference {
    Declared { network: Id<{ Kind::Network }>, cidr: IpNet },
    Existing(ProviderName),
}

// --- [EXPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiskExport {
    pub disk: Id<{ Kind::Disk }>,
    pub on: Id<{ Kind::Machine }>,
    pub clients: BTreeSet<Id<{ Kind::Machine }>>,
    pub security: Security,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Security {
    Mesh,
    Mutual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportedDisk {
    pub owner: Uuid,
    pub directory: PathBuf,
    pub addresses: BTreeMap<Id<{ Kind::Machine }>, BTreeSet<IpAddr>>,
    pub identity: Option<TlsIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Unexport {
    pub disk: Id<{ Kind::Disk }>,
    pub from: Id<{ Kind::Machine }>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TlsIdentity {
    pub certificate: String,
    pub authorities: String,
}

// --- [MOUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilesystemMount {
    pub on: Id<{ Kind::Machine }>,
    pub server: FilesystemServer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum FilesystemServer {
    Machine(Id<{ Kind::Machine }>),
    Supplier,
    External(ExportLocation),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountedFilesystem {
    pub mount: Mount,
    pub address: Option<IpAddr>,
    pub target: Option<Address>,
    pub identity: Option<TlsIdentity>,
    pub capacity_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum MountStage {
    Mounting,
    Stopping(PausedWriters),
    Remounting(PausedWriters),
    Starting { mounted: Box<MountedFilesystem>, paused: PausedWriters },
}

impl Staged for MountStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Unmount {
    pub on: Id<{ Kind::Machine }>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(transparent)]
pub struct StoppingWriters(pub PausedWriters);

impl Staged for StoppingWriters {
    fn stage(&self) -> &'static str { "stopping" }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnmountedFilesystem {
    pub paused: PausedWriters,
}
