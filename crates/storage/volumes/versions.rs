use core::mem;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use tokio::io::AsyncRead;
use uuid::Uuid;

use crate::directory::{Capture, Depth, Directory, Restoration};
use crate::errors::VolumeError;
use crate::folders::{Folders, Permissions, RestoredVersion, StoredVersion, VersionFolders};
use crate::manifest::{Manifest, Summary, VersionId};
use crate::trees::Tree;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retention {
    pub versions: BTreeMap<VersionId, StoredVersion>,
    pub expired: BTreeSet<VersionId>,
}

// --- [VOLUMES]

#[derive(Debug, Clone)]
pub struct Versions {
    pub(crate) directory: Directory,
}

impl Versions {
    pub async fn list(&self) -> Result<BTreeMap<VersionId, StoredVersion>, VolumeError> { self.read(|folders| folders.versions).await }

    pub async fn tree(&self, id: VersionId) -> Result<Tree, VolumeError> { self.folder(id).await.map(|folder| self.stored(folder)) }

    pub async fn capture(&self, id: VersionId) -> Result<Capture, VolumeError> {
        let folder = self.folder(id).await?;
        Ok(Capture { machine: self.directory.machine.clone(), path: self.directory.files(folder), snapshot: None })
    }

    pub const fn restoration(&self, id: Uuid) -> Restoration<'_, Self> { Restoration { id, volume: self } }

    pub async fn folder(&self, id: VersionId) -> Result<Uuid, VolumeError> {
        let folder = self.read(|folders| folders.versions.get(&id).map(|stored| stored.folder)).await?;
        folder.ok_or_else(|| self.unknown(id))
    }

    pub async fn renew(&self, id: VersionId) -> Result<Uuid, VolumeError> {
        let folder = self.change(async |folders: &mut VersionFolders| Ok(folders.renew(&id))).await?;
        folder.ok_or_else(|| self.unknown(id))
    }

    fn unknown(&self, id: VersionId) -> VolumeError { VolumeError::UnknownVersion { host: self.directory.machine.host().into_owned(), name: self.directory.name.clone(), id } }

    pub async fn permit(&self, permissions: &Permissions) -> Result<(), VolumeError> {
        let permitting = async |folders: &mut VersionFolders| {
            folders.permissions = permissions.clone();
            Ok(())
        };
        self.change(permitting).await
    }

    async fn read<T>(&self, project: impl FnOnce(VersionFolders) -> T) -> Result<T, VolumeError> { self.directory.read(Folders::try_as_versions, project).await }

    async fn change<T>(&self, work: impl AsyncFnOnce(&mut VersionFolders) -> Result<T, VolumeError>) -> Result<T, VolumeError> { self.directory.change(Folders::try_as_versions_mut, work).await }

    fn received(&self, folder: Uuid) -> Tree { Tree::new(self.directory.machine.clone(), self.directory.files(folder)) }

    fn stored(&self, folder: Uuid) -> Tree { self.received(folder).with_manifest(self.directory.folder(folder)) }

    // --- [PUBLICATION]

    pub async fn publish(&self, source: &Tree, now: Timestamp) -> Result<VersionId, VolumeError> { self.review(source).await?.publish(now).await }

    pub async fn review<'source>(&'source self, source: &'source Tree) -> Result<Publication<'source>, VolumeError> {
        let manifest = source.manifest().await?;
        let id = manifest.id();
        let (is_published, newest) = self.read(|folders| (folders.versions.contains_key(&id), folders.newest())).await?;
        let missing_bytes = match newest {
            _ if is_published => 0,
            Some(folder) => manifest.without(&manifest.shared(&self.stored(folder).manifest().await?)).bytes(),
            None => manifest.bytes(),
        };
        Ok(Publication { summary: manifest.summary(), missing_bytes, is_published, volume: self, source, manifest })
    }

    async fn link(&self, newest: Option<Uuid>, manifest: &Manifest, stage: &Tree) -> Result<Manifest, VolumeError> {
        match newest {
            None => Ok(Manifest::default()),
            Some(folder) => {
                let former = self.stored(folder);
                let shared = manifest.shared(&former.manifest().await?);
                former.link(&shared, stage).await.map(|()| shared)
            }
        }
    }

    async fn complete(&self, folder: Uuid, manifest: &Manifest, permissions: Permissions, now: Timestamp) -> Result<(VersionId, StoredVersion), VolumeError> {
        self.directory.dress(folder, &permissions, Depth::Files).await?;
        self.directory.machine.place(manifest.placements(&self.directory.folder(folder))).await?;
        let Summary { id, files, bytes, .. } = manifest.summary();
        Ok((id, StoredVersion { folder, files, bytes, owner: permissions.owner, published: now, unused_since: None }))
    }

    // --- [RETENTION]

    pub async fn retain(&self, is_needed: impl Fn(&VersionId, &StoredVersion) -> bool, keep: SignedDuration, now: Timestamp) -> Result<Retention, VolumeError> {
        let versions = self.list().await?;
        if versions.iter().all(|(id, stored)| stored.retain(is_needed(id, stored), keep, now).as_ref() == Some(stored)) {
            return Ok(Retention { versions, expired: BTreeSet::new() });
        }
        let retaining = async |folders: &mut VersionFolders| {
            let uses = self.directory.uses(&self.directory.path()).await?;
            let mounted = uses.into_iter().filter_map(|mount| mount.path.iter().next()?.to_str()?.parse().ok()).collect::<BTreeSet<Uuid>>();
            let (versions, expired) = mem::take(&mut folders.versions).into_iter().partition_map(|(id, stored)| {
                let retained = stored.retain(is_needed(&id, &stored) || mounted.contains(&stored.folder), keep, now);
                retained.map_or(Either::Right(id), |stored| Either::Left((id, stored)))
            });
            folders.versions = versions;
            Ok(Retention { versions: folders.versions.clone(), expired })
        };
        let retention = self.change(retaining).await?;
        self.directory.sweep().await.map(|()| retention)
    }
}

// --- [PUBLICATIONS]

#[derive(Debug)]
#[must_use = "a review publishes nothing"]
pub struct Publication<'source> {
    pub summary: Summary,
    pub missing_bytes: u64,
    pub is_published: bool,
    volume: &'source Versions,
    source: &'source Tree,
    manifest: Manifest,
}

impl Publication<'_> {
    pub async fn publish(self, now: Timestamp) -> Result<VersionId, VolumeError> {
        let Self { summary: Summary { id, .. }, volume, source, manifest, .. } = self;
        if volume.change(async |folders: &mut VersionFolders| Ok(folders.renew(&id))).await?.is_some() {
            return Ok(id);
        }
        let receive = async |folder: Uuid| {
            let stage = volume.received(folder);
            let (permissions, newest) = volume.read(|folders| (folders.permissions.clone(), folders.newest())).await?;
            let shared = volume.link(newest, &manifest, &stage).await?;
            let missing = manifest.without(&shared);
            source.send(&missing, &stage).await?;
            (stage.received(&shared, &missing).await? == manifest).ok_or_else(|| source.changed())?;
            volume.complete(folder, &manifest, permissions, now).await
        };
        let admit = |folders: &mut VersionFolders, _, (id, stored)| {
            folders.admit(id, stored);
            Ok(id)
        };
        let published = volume.directory.transfer(Folders::try_as_versions_mut, receive, admit).await;
        drop(volume.directory.sweep().await);
        published
    }
}

// --- [RESTORATIONS]

impl Restoration<'_, Versions> {
    pub async fn stage(&self, archive: impl AsyncRead) -> Result<VersionId, VolumeError> {
        let Self { id: request, volume } = *self;
        let receive = async |folder: Uuid| {
            volume.directory.unpack(folder, archive).await?;
            let manifest = volume.received(folder).manifest().await?;
            let permissions = volume.read(|folders| folders.permissions).await?;
            volume.complete(folder, &manifest, permissions, Timestamp::now()).await
        };
        let admit = |folders: &mut VersionFolders, _, (id, stored)| {
            folders.restorations.insert(request, RestoredVersion::Staged(id, stored));
            Ok(id)
        };
        if let Some(id) = volume.read(|folders| folders.restorations.get(&request).map(RestoredVersion::id)).await? {
            return Ok(id);
        }
        let staged = volume.directory.transfer(Folders::try_as_versions_mut, receive, admit).await;
        drop(volume.directory.sweep().await);
        staged
    }

    pub async fn install(&self, now: Timestamp) -> Result<VersionId, VolumeError> {
        let installing = async |folders: &mut VersionFolders| {
            let restored = folders.restorations.get(&self.id).cloned().ok_or(VolumeError::Unstaged { id: self.id })?;
            let id = restored.id();
            if let RestoredVersion::Staged(_, stored) = restored {
                folders.admit(id, StoredVersion { published: now, ..stored });
                folders.restorations.insert(self.id, RestoredVersion::Installed(id));
            }
            Ok(id)
        };
        self.volume.change(installing).await
    }

    pub async fn discard(&self) -> Result<(), VolumeError> {
        let discarding = async |folders: &mut VersionFolders| {
            folders.restorations.remove(&self.id);
            Ok(())
        };
        self.volume.change(discarding).await?;
        self.volume.directory.sweep().await
    }
}
