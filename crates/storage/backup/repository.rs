use core::{cmp::Reverse, future::ready, num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::io::{self, Seek};
use std::sync::Arc;
use std::{error::Report, fs::File};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_object_storage::transfers::Uploaded;

use crate::archives::{Archive, ArchiveFormat, Capture, Defect, Subject, Unread};
use crate::stores::{ArchiveUpload, Hold, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) is missing")]
    Missing { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) already holds other contents, another capture time or another description")]
    Conflict { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) is damaged. Its contents have SHA-256 {found}, and {expected} was saved")]
    Damaged { subject: Subject, id: Uuid, expected: String, found: String },
    #[error("cannot read or write the description of the archive for `{subject}` ({id})")]
    Description { subject: Subject, id: Uuid, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(
        "{}",
        .left.iter().map(|(subject, id, source)| format!("cannot remove the archive or upload for `{subject}` ({id}): {}", Report::new(source)))
            .chain(unsettled.iter().map(|(subject, id, source)| format!("removed the archive for `{subject}` ({id}) but could not finish its markers: {}", Report::new(source)))).join("; "))]
    Unremoved { removed: Vec<Archive>, left: Vec<(Subject, Uuid, ProviderError)>, unsettled: Vec<(Subject, Uuid, ProviderError)>, unread: Vec<Unread> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}

#[derive(Debug, Clone)]
pub struct Repository {
    store: Arc<dyn Store>,
    prefix: String,
    format: ArchiveFormat,
}

impl Repository {
    #[must_use]
    pub const fn new(store: Arc<dyn Store>, prefix: String, format: ArchiveFormat) -> Self { Self { store, prefix, format } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{}{id}", self.prefix, subject.object_prefix()) }

    fn parse_key(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    pub async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.store.has_object_lock().await }

    #[must_use]
    pub fn can_discard_unfinished(&self) -> bool { self.store.can_discard_unfinished() }

    pub async fn rehearsed(&self, archive: &Archive) -> Result<(), RepositoryError> { self.protect(archive, None).await }

    pub async fn reserve(&self, archive: &Archive, request: Uuid) -> Result<(), RepositoryError> { self.protect(archive, Some(request)).await }

    async fn protect(&self, archive: &Archive, request: Option<Uuid>) -> Result<(), RepositoryError> {
        let revision = archive.revision();
        let marker = match request {
            Some(request) => format!(".reserved/{}/{revision}/{request}", archive.id),
            None => format!(".rehearsed/{revision}"),
        };
        self.mark(&archive.subject, &marker).await?;
        let prefix = format!("{}{}", self.prefix, archive.subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        let marks = markers(&prefix, &listed);
        let refused = |reason| self.store.provider().refuse(self.key(&archive.subject, archive.id), Refusal::State(reason));
        (marks.contains(marker.as_str()) && request.is_none_or(|request| !released(&marks, &request.to_string())))
            .ok_or_else(|| refused("the archive marker is absent or released. Start a new request"))?;
        let deleting = deletions(&marks).any(|(_, id, held)| id == archive.id && (archive.version.is_none() || held == id || held == revision));
        (!deleting).ok_or_else(|| refused("a deletion is unresolved. Let pruning finish or retry it before recovery"))?;
        self.require_capture(archive, archive.version.as_deref()).await
    }

    pub async fn reserve_subject(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { Ok(self.mark(subject, format!(".pending/{request}")).await?) }

    pub async fn pending(&self, subject: &Subject) -> Result<BTreeSet<Uuid>, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        Ok(pending(&markers(&prefix, &listed)).collect())
    }

    pub async fn discard_reservation(&self, subject: &Subject, request: Uuid) -> Result<(), ProviderError> { self.mark(subject, format!(".retention/abandoned/{request}")).await }

    pub async fn reserved(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<bool, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        Ok(protection(&markers(&prefix, &listed), id, version).0)
    }

    pub async fn release(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { Ok(self.mark(subject, format!(".released/{request}")).await?) }

    async fn mark(&self, subject: &Subject, name: impl core::fmt::Display) -> Result<(), ProviderError> {
        let key = format!("{}{}{name}", self.prefix, subject.object_prefix());
        let fail = || ProviderError::sdk(self.store.provider(), "stage an archive marker");
        let marker = spawn_blocking(tempfile::NamedTempFile::new).await.map_err(io::Error::from).map_err(fail())?.map_err(fail())?;
        self.store.create(&key, ArchiveUpload { file: marker.path(), content_type: self.format.content_type, metadata: &[], retain_until: None }).await?;
        Ok(())
    }

    // --- [DISCOVERY]

    pub async fn list(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        self.describe(self.listed(subject).await?.into_iter().map(|(owner, id, _)| (owner, id, None)), concurrency).await
    }

    pub async fn versions(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.map_or_default(Subject::object_prefix));
        let versions = self.store.versions(&prefix).await?;
        self.describe(versions.into_iter().filter_map(|(key, version)| self.parse_key(&key).map(|(owner, id)| (owner, id, version))), concurrency).await
    }

    async fn describe(&self, listed: impl IntoIterator<Item = (Subject, Uuid, Option<String>)>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let reading = stream::iter(listed).map(async |(subject, id, version)| match self.find_version(&subject, id, version.as_deref()).await {
            Err(RepositoryError::Unread(unread)) => Ok(Some(Err(*unread))),
            found => found.map(|found| found.map(Ok)),
        });
        let found = reading.buffered(concurrency.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await?;
        let (mut archives, unread): (Vec<_>, _) = found.into_iter().partition_result();
        archives.sort_by_key(|archive| Reverse(archive.capture_order()));
        Ok((archives, unread))
    }

    pub async fn latest(&self, subject: &Subject) -> Result<Option<Archive>, RepositoryError> { self.latest_matching(subject, |_| true).await }

    pub async fn latest_matching(&self, subject: &Subject, eligible: impl Fn(&Archive) -> bool) -> Result<Option<Archive>, RepositoryError> {
        let mut listed = self.listed(Some(subject)).await?;
        listed.sort_unstable_by_key(|(.., saved)| Reverse(*saved));
        stream::iter(listed)
            .map(Ok::<_, RepositoryError>)
            .try_fold(None::<Archive>, async |newest, (_, id, saved)| match newest {
                Some(newest) if newest.captured.as_second() > saved.as_second() => Ok(Some(newest)),
                newest => Ok(newest.into_iter().chain(self.find(subject, id).await?.filter(&eligible)).max_by_key(Archive::capture_order)),
            })
            .await
    }

    async fn listed(&self, subject: Option<&Subject>) -> Result<Vec<(Subject, Uuid, Timestamp)>, RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.map_or_default(Subject::object_prefix));
        Ok(self.store.list(&prefix).await?.into_iter().filter_map(|(key, saved)| self.parse_key(&key).map(|(owner, id)| (owner, id, saved))).collect())
    }

    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> { self.find_version(subject, id, None).await }

    pub async fn find_version(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<Option<Archive>, RepositoryError> {
        match self.store.find(&self.key(subject, id), version).await {
            Err(refusal) if refusal.status().is_some_and(|status| matches!(status.as_u16(), 400..=407 | 409..=428 | 430..=499)) || matches!(refusal, ProviderError::Unusable { .. }) =>
                Err(RepositoryError::Unread(Box::new(Unread { subject: subject.clone(), id, defect: Defect::Undescribed { version: version.map(str::to_owned), refusal: Arc::new(refusal) } }))),
            Ok(Some(object)) if version.is_some() && version != object.version.as_deref() => Err(RepositoryError::Conflict { subject: subject.clone(), id }),
            found => found?.map(|object| self.format.decode_metadata(subject, id, object)).transpose(),
        }
    }

    async fn require_capture(&self, archive: &Archive, version: Option<&str>) -> Result<(), RepositoryError> {
        let Archive { subject, id, .. } = archive;
        let found = self.find_version(subject, *id, version).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        (found.version == archive.version && found.same_capture(archive)).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, Capture { subject, id, captured, is_scheduled, description, file, retain_until }: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let description_error = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let description = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(description_error)?;
        let archived = fs_err::tokio::File::open(file).await?;
        let (_, bytes, sha256) = digest(archived.into_parts().0.into_std().await).await?;
        let hold = retain_until.map(Hold::Until);
        let archive = Archive { subject: subject.clone(), id, captured, is_scheduled, version: None, bytes, sha256, hold, description };
        let (key, metadata) = (self.key(subject, id), self.format.encode_metadata(&archive));
        match self.store.create(&key, ArchiveUpload { file, content_type: self.format.content_type, metadata: &metadata, retain_until }).await {
            Ok(Uploaded::Stored { version }) => Ok(Archive { version, ..archive }),
            Err(error) if error.is_rejected() && error.status() != Some(http::StatusCode::CONFLICT) => Err(error.into()),
            undecided => match (self.store.find(&key, None).await, undecided) {
                (Ok(Some(object)), _) => {
                    let stored = self
                        .format
                        .decode_metadata(subject, id, object)
                        .ok()
                        .filter(|stored| stored.same_capture(&archive))
                        .ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })?;
                    drop(self.download(&stored).await?);
                    OptionFuture::from(retain_until.map(|until| self.store.retain_until(&key, stored.version.as_deref(), until))).await.transpose()?;
                    Ok(Archive { hold: stored.hold.max(hold), ..stored })
                }
                (_, Err(refused)) => Err(refused.into()),
                (Err(unread), Ok(_)) => Err(unread.into()),
                (Ok(None), Ok(_)) => Err(RepositoryError::Missing { subject: subject.clone(), id }),
            },
        }
    }

    pub async fn download(&self, archive: &Archive) -> Result<File, RepositoryError> {
        let Archive { subject, id, version, sha256, .. } = archive;
        let staged = spawn_blocking(tempfile::tempfile).await.map_err(io::Error::from)??;
        self.store.download(&self.key(subject, *id), version.as_deref(), staged.try_clone()?).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        let (file, bytes, found) = digest(staged).await?;
        (found == *sha256).ok_or_else(|| RepositoryError::Damaged { subject: subject.clone(), id: *id, expected: sha256.clone(), found })?;
        (bytes == archive.bytes).then_some(file).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })
    }

    pub async fn open(&self, archive: &Archive, mut file: File) -> Result<(), RepositoryError> {
        let mut staged = self.download(archive).await?;
        spawn_blocking(move || {
            file.rewind()?;
            file.set_len(0)?;
            io::copy(&mut staged, &mut file).map(drop)
        })
        .await
        .map_err(io::Error::from)?
        .map_err(RepositoryError::from)
    }

    // --- [RETENTION]

    pub async fn remove(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<Option<ProviderError>, ProviderError> { self.delete(subject, id, version, None).await }

    async fn delete(&self, subject: &Subject, id: Uuid, version: Option<&str>, expiry: Option<(&Archive, bool)>) -> Result<Option<ProviderError>, ProviderError> {
        let (key, prefix) = (self.key(subject, id), format!("{}{}", self.prefix, subject.object_prefix()));
        let revision = Archive::version_id(id, version);
        let attempt = format!("{id}/{revision}/{}", Uuid::new_v4());
        self.mark(subject, format!(".retention/deleting/{attempt}")).await?;
        let outcome = async {
            let listed = self.store.list(&format!("{prefix}.")).await?;
            let marks = markers(&prefix, &listed);
            let (reserved, rehearsed) = protection(&marks, id, version);
            (!reserved).then_some(()).ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("a restore needs it")))?;
            OptionFuture::from(expiry.map(async |(archive, was_rehearsed)| {
                let current = self.store.find(&key, None).await?.and_then(|object| self.format.decode_metadata(subject, id, object).ok());
                let eligible = current.is_some_and(|found| found.version == archive.version && found.same_capture(archive) && !found.hold.is_some_and(|hold| hold.is_active(Timestamp::now())));
                (eligible && (was_rehearsed || !rehearsed)).ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("its contents or protection changed during pruning")))
            }))
            .await
            .transpose()?;
            self.store.remove(&key, version).await?;
            let earlier = deletions(&marks).filter(|(name, archive, held)| *archive == id && *held == revision && *name != attempt.as_str()).map(|(name, ..)| name.to_owned()).collect::<Vec<_>>();
            Ok::<_, ProviderError>((rehearsed, earlier))
        }
        .await;
        let settlement = async {
            let earlier = outcome.iter().flat_map(|(_, earlier)| earlier.iter().map(String::as_str));
            stream::iter(core::iter::once(attempt.as_str()).chain(earlier)).then(async |name| self.mark(subject, format!(".retention/finished/{name}")).await).try_collect::<()>().await
        };
        let settled = OptionFuture::from((!outcome.as_ref().is_err_and(|error| !error.is_rejected())).then_some(settlement)).await.transpose();
        let (rehearsed, _) = outcome?;
        let cleaned = OptionFuture::from((settled.is_ok() && rehearsed).then(async || {
            let marker = format!("{prefix}.rehearsed/{revision}");
            let found = self.store.find(&marker, None).await?;
            OptionFuture::from(found.as_ref().map(|object| self.store.remove(&marker, object.version.as_deref()))).await.transpose().map(drop)
        }))
        .await
        .transpose();
        Ok(settled.err().or(cleaned.err()))
    }

    pub async fn prune(
        &self,
        subject: &Subject,
        keep: Duration,
        concurrency: NonZero<usize>,
        ends: impl Fn(&Archive) -> Option<Timestamp>,
        apply: bool,
    ) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        self.expire(subject, None, keep, concurrency, ends, apply).await
    }

    pub async fn retain(&self, saved: &Archive, keep: Duration, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        self.expire(&saved.subject, Some(saved), keep, concurrency, |_| None, true).await
    }

    async fn expire(
        &self,
        subject: &Subject,
        saved: Option<&Archive>,
        keep: Duration,
        concurrency: NonZero<usize>,
        ends: impl Fn(&Archive) -> Option<Timestamp>,
        apply: bool,
    ) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&prefix).await?;
        let entries = listed.iter().filter_map(|(key, _)| self.parse_key(key).map(|(owner, id)| (owner, id, None)));
        let others = entries.filter(|(_, id, _)| saved.is_none_or(|archive| archive.id != *id));
        let (archives, unread) = self.describe(others, concurrency).await?;
        OptionFuture::from(saved.map(|archive| self.require_capture(archive, None))).await.transpose()?;
        let latest = saved.filter(|archive| archive.is_scheduled).or_else(|| archives.iter().find(|archive| archive.is_scheduled));
        let cutoff = latest
            .map(|archive| {
                let key = self.key(subject, archive.id);
                listed
                    .iter()
                    .find_map(|(name, received)| (*name == key).then_some(archive.captured.min(*received)))
                    .ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: archive.id })
            })
            .transpose()?;
        let fresh = OptionFuture::from((apply && !archives.is_empty()).then(async || self.store.list(&format!("{prefix}.")).await)).await.transpose()?;
        let marks = markers(&prefix, fresh.as_deref().unwrap_or(&listed));
        let in_use = pending(&marks).next().is_some();
        let reserved = reservations(&marks).collect::<BTreeSet<_>>();
        let marked = |archive: &Archive| marks.contains(format!(".rehearsed/{}", archive.revision()).as_str());
        let rehearsed = archives.iter().chain(saved).filter(|archive| marked(archive)).max_by_key(|archive| archive.capture_order());
        let preserved = [latest, rehearsed].map(|archive| archive.map(Archive::revision));
        let now = Timestamp::now();
        let is_expired = |archive: &Archive| {
            let aged = archive.is_scheduled && cutoff.is_some_and(|cutoff| Duration::try_from(cutoff.duration_since(archive.captured)).is_ok_and(|age| age > keep));
            let revision = archive.revision();
            let held = match archive.version {
                None => reserved.range((archive.id, Uuid::nil())..=(archive.id, Uuid::max())).next().is_some(),
                Some(_) => reserved.contains(&(archive.id, revision)) || reserved.contains(&(archive.id, archive.id)),
            };
            !in_use && ends(archive).map_or(aged, |end| end <= now) && !archive.hold.is_some_and(|hold| hold.is_active(now)) && !preserved.contains(&Some(revision)) && !held
        };
        let removals = stream::iter(archives.into_iter().filter(is_expired)).map(async |archive| {
            let deletion = apply.then(|| self.delete(subject, archive.id, archive.version.as_deref(), Some((&archive, marked(&archive)))));
            match OptionFuture::from(deletion).await.transpose() {
                Ok(warning) => Some(Ok((archive, warning.flatten()))),
                Err(source) if matches!(source.refusal(), Some(Refusal::State(_))) => None,
                Err(source) => Some(Err((archive.subject, archive.id, source))),
            }
        });
        let (deleted, left): (Vec<_>, Vec<_>) = removals.buffered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await.into_iter().partition_result();
        let (removed, warnings): (Vec<_>, Vec<_>) = deleted.into_iter().unzip();
        let unsettled = removed.iter().zip(warnings).filter_map(|(archive, warning)| warning.map(|error| (archive.subject.clone(), archive.id, error))).collect::<Vec<_>>();
        match (left.as_slice(), unsettled.as_slice()) {
            ([], []) => Ok((removed, unread)),
            _ => Err(RepositoryError::Unremoved { removed, left, unsettled, unread }),
        }
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        if !self.pending(subject).await?.is_empty() {
            return Ok(());
        }
        let is_selected = |key: &str, received| self.parse_key(key).is_some_and(|(_, id)| select(id, received));
        let failed = self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.object_prefix()), &is_selected, concurrency).await?;
        let left = failed.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(owner, id)| (owner, id, failure))).collect::<Vec<_>>();
        left.is_empty().ok_or_else(|| RepositoryError::Unremoved { removed: Vec::new(), left, unsettled: Vec::new(), unread: Vec::new() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn markers<'list>(prefix: &str, listed: &'list [(String, Timestamp)]) -> BTreeSet<&'list str> {
    listed.iter().filter_map(|(key, _)| key.strip_prefix(prefix).filter(|name| name.starts_with('.'))).collect()
}

fn protection(marks: &BTreeSet<&str>, id: Uuid, version: Option<&str>) -> (bool, bool) {
    let selected = Archive::version_id(id, version);
    let reserved = pending(marks).next().is_some() || reservations(marks).any(|(archive, held)| archive == id && (version.is_none() || held == id || held == selected));
    (reserved, marks.contains(format!(".rehearsed/{selected}").as_str()))
}

fn released(marks: &BTreeSet<&str>, request: &str) -> bool { marks.contains(format!(".released/{request}").as_str()) || marks.contains(format!(".retention/abandoned/{request}").as_str()) }

fn pending(marks: &BTreeSet<&str>) -> impl Iterator<Item = Uuid> {
    marks.iter().filter_map(|key| {
        let request = key.strip_prefix(".pending/")?;
        (!released(marks, request)).then_some(request.parse().ok()?)
    })
}

fn reservations(marks: &BTreeSet<&str>) -> impl Iterator<Item = (Uuid, Uuid)> {
    marks.iter().filter_map(|key| {
        let (id, remaining) = key.strip_prefix(".reserved/")?.split_once('/')?;
        let (version, request) = remaining.split_once('/')?;
        (!released(marks, request)).then_some((id.parse().ok()?, version.parse().ok()?))
    })
}

fn deletions<'mark>(marks: &'mark BTreeSet<&'mark str>) -> impl Iterator<Item = (&'mark str, Uuid, Uuid)> {
    marks.iter().filter_map(|key| {
        let attempt = key.strip_prefix(".retention/deleting/")?;
        let (id, remaining) = attempt.split_once('/')?;
        let (revision, _) = remaining.split_once('/')?;
        (!marks.contains(format!(".retention/finished/{attempt}").as_str())).then_some((attempt, id.parse().ok()?, revision.parse().ok()?))
    })
}

async fn digest(mut file: File) -> io::Result<(File, u64, String)> {
    spawn_blocking(move || {
        file.rewind()?;
        let hash = zirbana_filesystem::digest(&file)?;
        let bytes = file.stream_position()?;
        file.rewind()?;
        Ok((file, bytes, hex::encode(hash)))
    })
    .await?
}
