use crate::decoding::is_undeclared;
use crate::errors::{Refusal, Site};
use crate::file::{FileMode, FileOwner};
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind, ResourceOptions};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(rename = "Volume", description = "Named storage that outlives the workloads mounting it.", transform = builder(&["id"]))]
#[serde(bound(deserialize = "M: Default", serialize = "M: serde::Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Defaults are independent of the assignment type")]
pub struct Volume<M = ()> {
    pub id: Id<{ Kind::Volume }>,
    #[schemars(description = "Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster.")]
    pub storage: Option<Storage> = None,
    #[schemars(description = "Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`.")]
    pub access: Access = Access::SingleMachine,
    #[schemars(description = "Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you \
        raise it. Docker sets no limit on a machine. Leave it out beside `storage`.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays.")]
    pub owner: Option<FileOwner> = None,
    #[schemars(description = "Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays.")]
    pub mode: Option<FileMode> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(default = "<()>::default")]
    #[serde(skip_deserializing, skip_serializing_if = "is_undeclared")]
    pub on: M,
}

impl<M> Volume<M> {
    #[must_use]
    pub fn disk(&self) -> Option<&Id<{ Kind::Disk }>> { self.storage.as_ref()?.try_as_disk_ref() }

    #[must_use]
    pub fn shared_filesystem(&self) -> Option<&Id<{ Kind::SharedFilesystem }>> { self.storage.as_ref()?.try_as_filesystem_ref() }

    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        let storage = self.size.and(self.storage.as_ref())?;
        Some(at.key("size").refuse(format!("`{storage}` says how much fits into `{}`. Leave out `size`", self.id)))
    }
}

#[record(strum::EnumTryAs, derive_more::Display, derive_more::From)]
#[serde(untagged, expecting = "expected a declared disk or shared filesystem")]
#[schemars(rename = "VolumeStorage", description = "Disk or shared filesystem that holds a volume.")]
pub enum Storage {
    Disk(Id<{ Kind::Disk }>),
    Filesystem(Id<{ Kind::SharedFilesystem }>),
}

#[record(Copy)]
#[schemars(rename = "VolumeAccess", description = "Machines that can mount a volume at one time.")]
pub enum Access {
    #[schemars(description = "Keep the programs that mount the volume on one machine.")]
    #[serde(rename = "single-machine")]
    SingleMachine,
    #[schemars(description = "Let programs on several machines read and write.")]
    Shared,
    #[schemars(description = "Let programs on several machines read one published version. Programs change to another version one copy after the other.")]
    Versions(Versions),
}

#[record(Copy)]
#[schemars(rename = "VolumeVersions", description = "Published versions of a volume. Programs read them, and none writes to them.")]
pub struct Versions {
    #[schemars(description = "Time to keep a version after its last use, such as `30d`.")]
    pub keep: Duration,
}
