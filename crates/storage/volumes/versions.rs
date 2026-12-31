use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use tokio::io::AsyncRead;
use uuid::Uuid;
use zirbana_machine::files::Content;

use crate::catalog::Volume;
use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::{Dataset, Direction, Record, StoredVersion};
use crate::ledger::Directory;
use crate::manifest::{Manifest, Summary, VersionId};
use crate::trees::{Depth, Tree};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "manifest";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "a review publishes nothing"]
pub struct Publication<'source> {
    pub summary: Summary,
    pub missing_bytes: u64,
    volume: &'source mut Volume<Dataset>,
    source: &'source Tree,
    manifest: Manifest,
}

impl Publication<'_> {
    pub async fn publish(self, now: Timestamp) -> Result<VersionId, VolumeError> {
        let Self { summary: Summary { id, .. }, volume, source, manifest, .. } = self;
        let copying = async |volume: &Volume<Dataset>, stage: &Tree| {
            let (former, shared, missing) = volume.compare(&id, &manifest).await?;
            if let Some(former) = former {
                former.link(&shared, stage).await?;
            }
            source.send(&missing, stage).await?;
            (stage.scan(shared).await? == manifest).then_some(manifest).ok_or_else(|| source.refused(VolumeRefusal::Changed))
        };
        volume.add(id, now, copying).await.map(|()| id)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Volume<Dataset> {
    pub fn folder(&self, id: VersionId) -> Result<Uuid, VolumeError> {
        self.contents.versions.get(&id).map(|stored| stored.folder).ok_or_else(|| self.directory.refused(VolumeRefusal::UnknownVersion(id)))
    }

    pub fn tree(&self, id: VersionId) -> Result<Tree, VolumeError> { self.folder(id).map(|folder| self.stored(folder)) }

    pub async fn renew(&mut self, id: VersionId) -> Result<Uuid, VolumeError> { self.change(|record| record.contents.renew(&id).ok_or(VolumeRefusal::UnknownVersion(id))).await }

    fn stored(&self, folder: Uuid) -> Tree {
        let files = self.directory.tree(folder);
        Tree { manifest: Some(files.path.with_file_name(MANIFEST)), ..files }
    }

    async fn compare(&self, id: &VersionId, manifest: &Manifest) -> Result<(Option<Tree>, Manifest, Manifest), VolumeError> {
        let former = self.contents.nearest(id).map(|folder| self.stored(folder));
        let present = match &former {
            Some(former) => former.manifest().await?,
            None => Manifest::default(),
        };
        let (shared, missing) = manifest.clone().split(&present);
        Ok((former, shared, missing))
    }

    // --- [PUBLICATION]

    pub async fn publish(&mut self, source: &Tree, now: Timestamp) -> Result<VersionId, VolumeError> { self.review(source).await?.publish(now).await }

    pub async fn review<'source>(&'source mut self, source: &'source Tree) -> Result<Publication<'source>, VolumeError> {
        let manifest = source.manifest().await?;
        let summary = manifest.summary();
        self.read().await?;
        let (_, _, missing) = self.compare(&summary.id, &manifest).await?;
        Ok(Publication { summary, missing_bytes: missing.summary().bytes, volume: self, source, manifest })
    }

    pub async fn unpack(&mut self, id: VersionId, archive: impl AsyncRead, now: Timestamp) -> Result<(), VolumeError> {
        let unpacking = async |volume: &Self, stage: &Tree| {
            stage.unpack(archive).await?;
            let manifest = stage.manifest().await?;
            let found = manifest.summary().id;
            (found == id).then_some(manifest).ok_or_else(|| volume.directory.refused(VolumeRefusal::OtherVersion { expected: id, found }))
        };
        self.add(id, now, unpacking).await
    }

    async fn add(&mut self, id: VersionId, now: Timestamp, fill: impl AsyncFnOnce(&Self, &Tree) -> Result<Manifest, VolumeError>) -> Result<(), VolumeError> {
        let receiving = async |volume: &mut Self, folder: Uuid| {
            let (stage, permissions) = (volume.directory.tree(folder), &volume.contents.permissions);
            let manifest = fill(volume, &stage).await?;
            stage.dress(permissions, Depth::Files).await?;
            stage.machine.place([(stage.path.with_file_name(MANIFEST), Content::file(manifest.encode(), 0o600))]).await?;
            let Summary { files, bytes, .. } = manifest.summary();
            Ok(StoredVersion { folder, files, bytes, owner: permissions.owner.clone(), published: now, unused_since: None })
        };
        let admit = |dataset: &mut Dataset, _, stored| {
            dataset.versions.insert(id, stored);
        };
        self.read().await?;
        self.transfer(Direction::Inbound, |dataset| dataset.renew(&id).map(drop), receiving, admit).await
    }

    // --- [RETENTION]

    pub async fn retain(&mut self, is_needed: impl Fn(&VersionId, &StoredVersion) -> bool, keep: SignedDuration, now: Timestamp) -> Result<BTreeSet<VersionId>, VolumeError> {
        let retaining = async |directory: &Directory, record: &mut Record<Dataset>| {
            let uses = directory.uses(&directory.path()).await?;
            let mounted = uses.into_iter().filter_map(|mount| mount.path.iter().next()?.to_str()?.parse().ok()).collect::<BTreeSet<Uuid>>();
            let is_expired = |id: &VersionId, stored: &mut StoredVersion| !stored.retain(is_needed(id, stored) || mounted.contains(&stored.folder), keep, now);
            Ok::<_, VolumeError>(record.contents.versions.extract_if(.., is_expired).map(|(id, _)| id).collect::<BTreeSet<_>>())
        };
        let (expired, unnamed) = self.edit(retaining).await?;
        self.directory.delete(&unnamed).await.map(|()| expired)
    }
}
