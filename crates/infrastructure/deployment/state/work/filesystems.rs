use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana::filesystem::{ExportLocation, Source};
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana_volumes::Export;
use zirbana_volumes::mounts::Mount;

use super::continuity::PausedWriters;
use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[stored]
pub struct HostedFilesystem {
    pub source: Source,
    pub network: Option<Id<{ Kind::Network }>> = None,
}

#[stored]
pub struct FilesystemDetails {
    pub capacity: Option<NonZero<u64>> = None,
    pub exports: Vec<Export> = Vec::new(),
}

#[stored]
pub struct MountTarget {
    pub subnet: SubnetReference,
    pub security_groups: Option<BTreeSet<ProviderName>> = None,
    pub origin: Origin,
}

#[stored]
pub struct MountTargetDetails {
    pub address: IpAddr,
    pub export: Export,
}

#[stored]
pub enum SubnetReference {
    Declared { network: Id<{ Kind::Network }>, cidr: IpNet },
    Existing(ProviderName),
}

// --- [EXPORTS]

#[stored]
pub struct DiskExport {
    pub disk: Id<{ Kind::Disk }>,
    pub on: Id<{ Kind::Machine }>,
    pub clients: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
    pub security: Security,
}

#[stored(Copy)]
pub enum Security {
    Mesh,
    Mutual,
}

#[stored]
pub struct ExportedDisk {
    pub owner: Uuid,
    pub directory: PathBuf,
    pub addresses: BTreeMap<Id<{ Kind::Machine }>, BTreeSet<IpAddr>> = BTreeMap::new(),
    pub identity: Option<TlsIdentity> = None,
}

#[stored]
pub struct Unexport {
    pub disk: Id<{ Kind::Disk }>,
    pub on: Id<{ Kind::Machine }>,
}

#[stored]
pub struct TlsIdentity {
    pub certificate: String,
    pub authorities: String,
}

// --- [MOUNTS]

#[stored]
pub struct FilesystemMount {
    pub on: Id<{ Kind::Machine }>,
    pub server: FilesystemServer,
}

#[stored(strum::EnumTryAs)]
pub enum FilesystemServer {
    Machine(Id<{ Kind::Machine }>),
    Supplier,
    External(ExportLocation),
}

#[stored]
pub struct MountedFilesystem {
    pub mount: Mount,
    pub address: Option<IpAddr> = None,
    pub target: Option<Address> = None,
    pub identity: Option<TlsIdentity> = None,
    pub capacity_bytes: u64,
}

#[stored(stage)]
pub enum MountStage {
    Mounting,
    Stopping(PausedWriters),
    Remounting(PausedWriters),
    Starting { mounted: Box<MountedFilesystem>, paused: PausedWriters },
}

#[stored]
pub struct Unmount {
    pub on: Id<{ Kind::Machine }>,
}

#[stored(stage)]
pub enum UnmountStage {
    Stopping(PausedWriters),
}

zirbana::Rewrite! { Infrastructure: Export }
