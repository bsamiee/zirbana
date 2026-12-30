use core::net::IpAddr;
use core::num::NonZero;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zirbana::file::{FileMode, FileOwner};
use zirbana::machine::assets::{AddressFamily, DiskFilesystem, DiskKind, DiskPlacement, SnapshotSource};
use zirbana::names::{Name, VariableName};
use zirbana::provider::{ProviderLocation, ProviderName, incus};
use zirbana::quantities::Size;
use zirbana::reference::{ComputeTarget, Id, Kind, Origin};
use zirbana::volume::{Access, Storage};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_compute::{disks, hardware};
use zirbana_volumes::mounts::{self, Format, Mount, Source};

use super::{Rewrite, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOCATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderScope {
    pub credential: Option<VariableName>,
    pub location: Location,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Location {
    Aws { region: String, zone: Option<String> },
    Azure { subscription: String, region: String, zone: Option<String> },
    Digitalocean { region: Option<String> },
    Google { project: String, zone: Option<String> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: incus::Endpoint, project: String },
}

impl From<ProviderLocation<'_>> for Location {
    fn from(location: ProviderLocation<'_>) -> Self {
        let owned = |zone: Option<&str>| zone.map(str::to_owned);
        match location {
            ProviderLocation::Aws { region, zone } => Self::Aws { region: region.to_owned(), zone: owned(zone) },
            ProviderLocation::Azure { subscription, region, zone } => Self::Azure { subscription: subscription.to_owned(), region: region.to_owned(), zone: owned(zone) },
            ProviderLocation::Digitalocean { region } => Self::Digitalocean { region: owned(region) },
            ProviderLocation::Google { project, zone } => Self::Google { project: project.to_owned(), zone: owned(zone) },
            ProviderLocation::Hostinger { data_center } => Self::Hostinger { data_center },
            ProviderLocation::Incus { endpoint, project } => Self::Incus { endpoint: endpoint.clone(), project: project.to_owned() },
        }
    }
}

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Disk {
    pub scope: ProviderScope,
    pub size: Option<Size>,
    pub kind: Option<DiskKind>,
    pub snapshot: Option<Id<{ Kind::Snapshot }>>,
    pub filesystem: Option<DiskFilesystem>,
    pub placement: Option<DiskPlacement>,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiskDetails {
    pub bytes: Option<u64>,
    pub kind: Option<hardware::DiskKind>,
    pub initialization: Option<mounts::DiskFilesystem>,
}

// --- [FILESYSTEMS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Filesystem {
    pub on: Id<{ Kind::Machine }>,
    pub format: Format,
    pub size: Option<Size>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiskMount {
    pub path: PathBuf,
    pub filesystem: mounts::DiskFilesystem,
}

impl From<DiskMount> for Mount {
    fn from(DiskMount { path, filesystem }: DiskMount) -> Self { Self { path, source: Source::Device(filesystem) } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountedDisk {
    pub disk: Identity,
    pub machine: Identity,
    pub mount: DiskMount,
    pub device_bytes: u64,
    pub capacity_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Volume {
    pub on: Option<ComputeTarget>,
    pub storage: Option<Storage>,
    pub access: Access,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    pub owner: Option<FileOwner>,
    pub mode: Option<FileMode>,
}

// --- [ATTACHMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attachment {
    pub machine: Id<{ Kind::Machine }>,
    pub interface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachedServer {
    pub machine: Id<{ Kind::Machine }>,
    pub object: ObjectReference,
    pub interface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Detachment {
    pub attachment: AttachedServer,
    pub mount: Option<DiskMount>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum DetachmentStage {
    Stopping,
    Detaching,
}

impl Staged for DetachmentStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub source: SnapshotSource,
    pub scope: ProviderScope,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotDetails {
    pub observed: disks::Snapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Image {
    pub machine: Id<{ Kind::Machine }>,
    pub scope: ProviderScope,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageDetails {
    pub observed: disks::Image,
}

// --- [ADDRESSES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReservedAddress {
    pub scope: ProviderScope,
    pub family: AddressFamily,
    pub resource_group: Option<ProviderName>,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddressDetails {
    pub ip: Option<IpAddr>,
}
