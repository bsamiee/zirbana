use serde_json::Value;
use zirbana::machine::assets::{AddressFamily, DiskFilesystem, DiskKind, SnapshotSource};
use zirbana::provider::ProviderName;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, Origin};
use zirbana::volume;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_compute::hardware;
use zirbana_placement::candidates::Assignment;
use zirbana_provisioning::procedure::{Cause, Stage, Undo};
use zirbana_provisioning::record::Request;
use zirbana_volumes::mounts::{self, Format, Mount};

use super::{Infrastructure, stored};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISKS]

#[stored]
pub struct Disk {
    pub scope: Value,
    pub size: Option<Size> = None,
    pub kind: Option<DiskKind> = None,
    pub snapshot: Option<Id<{ Kind::Snapshot }>> = None,
    pub filesystem: Option<DiskFilesystem> = None,
    pub placement: Option<ProviderName> = None,
    pub origin: Origin,
}

#[stored]
pub struct DiskDetails {
    pub bytes: Option<u64> = None,
    pub kind: Option<hardware::DiskKind> = None,
    pub initialization: Option<mounts::DiskFilesystem> = None,
}

// --- [FILESYSTEMS]

#[stored]
pub struct Filesystem {
    pub on: Id<{ Kind::Machine }>,
    pub format: Format,
    pub size: Option<Size> = None,
}

#[stored]
pub struct MountedDisk {
    pub disk: Identity,
    pub machine: Identity,
    pub mount: Mount,
    pub device_bytes: u64,
    pub capacity_bytes: u64,
}

#[stored(flattened)]
pub struct Volume {
    pub on: Assignment,
    #[serde(flatten)]
    pub declared: volume::Volume,
}

// --- [ATTACHMENTS]

#[stored]
pub struct Attachment {
    pub on: Id<{ Kind::Machine }>,
    pub interface: Option<String> = None,
}

#[stored]
pub struct AttachedServer {
    pub machine: Id<{ Kind::Machine }>,
    pub object: ObjectReference,
    pub interface: Option<String> = None,
}

#[stored]
pub struct Detachment {
    pub attachment: AttachedServer,
    pub mount: Option<Mount> = None,
}

#[stored(stage, Copy)]
pub enum DetachmentStage {
    Stopping,
    Detaching,
}

impl Stage<Infrastructure> for DetachmentStage {
    fn undo(self, _: &Request<Infrastructure>, _: Cause<'_, DeploymentError>) -> Undo<Self> {
        match self {
            Self::Stopping => Undo::Nothing,
            Self::Detaching => Undo::Irreversible,
        }
    }
}

// --- [SNAPSHOTS]

#[stored]
pub struct Snapshot {
    pub source: SnapshotSource,
    pub scope: Value,
    pub origin: Origin,
}

#[stored]
pub struct Image {
    pub machine: Id<{ Kind::Machine }>,
    pub scope: Value,
    pub origin: Origin,
}

// --- [ADDRESSES]

#[stored]
pub struct ReservedAddress {
    pub scope: Value,
    pub family: AddressFamily,
    pub resource_group: Option<ProviderName> = None,
    pub origin: Origin,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Format, Mount, hardware::DiskKind, mounts::DiskFilesystem }
