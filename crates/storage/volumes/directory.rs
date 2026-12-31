use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use zirbana_machine::facts::storage::{MountInfo, mount_table, mounts_of_all_namespaces};

use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::Record;
use crate::ledger::{Directory, Page};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Use {
    pub path: PathBuf,
    pub mount_point: PathBuf,
    pub program: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Directory {
    pub(crate) async fn uses(&self, path: &Path) -> Result<BTreeSet<Use>, VolumeError> {
        let table = mount_table(&self.machine).await?;
        let place = path.ancestors().find_map(|folder| {
            let (filesystem, root) = origin(table.get(folder)?);
            Some((filesystem, root.join(path.strip_prefix(folder).ok()?)))
        });
        let uses = mounts_of_all_namespaces(&self.machine).await?.into_iter().filter_map(|(program, mount)| {
            let ((filesystem, root), (own, place)) = (origin(&mount), place.as_ref()?);
            let path = root.strip_prefix(place).ok().filter(|_| filesystem == *own)?.to_owned();
            Some(Use { path, mount_point: mount.mount_point, program })
        });
        Ok(uses.collect())
    }

    pub(crate) async fn require_unused(&self, path: &Path) -> Result<(), VolumeError> {
        let mounts = self.uses(path).await?.into_iter().map(|mount| mount.mount_point).collect::<BTreeSet<_>>();
        mounts.is_empty().ok_or_else(|| VolumeRefusal::InUse(mounts).at(&self.machine, path.to_owned()))
    }

    pub(crate) async fn removable(&self, page: &Page) -> Result<Option<Record>, VolumeError> {
        match &page.record {
            Err(VolumeRefusal::Vacant) => Ok(None),
            Err(refusal) => Err(self.refused(refusal.clone())),
            Ok(_) if !page.transfers.is_empty() => Err(self.refused(VolumeRefusal::Busy)),
            Ok(record) => self.require_unused(&self.path()).await.map(|()| Some(record.clone())),
        }
    }
}

fn origin(mount: &MountInfo) -> (String, PathBuf) {
    match mount.mount_source.as_deref() {
        Some(source) if mount.fs_type.starts_with("nfs") => (String::new(), source.into()),
        Some(_) | None => (mount.majmin.clone(), mount.root.as_str().into()),
    }
}
