use core::ops::Bound::{Included, Unbounded};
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

enum Reservation<'request> {
    Subject(&'request Subject),
    Archive(&'request Archive),
    Rehearsal(&'request Archive),
}

struct Deletion<'mark> {
    attempt: &'mark str,
    id: Uuid,
    revision: Uuid,
    successor: Option<Uuid>,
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

    // --- [PROTECTION]

    pub async fn rehearsed(&self, archive: &Archive) -> Result<(), RepositoryError> {
        let request = Uuid::new_v4();
        let published = async {
            self.protect(Reservation::Rehearsal(archive), request).await?;
            let revision = archive.revision();
            self.mark(&archive.subject, format!(".rehearsed/{}/{revision}/{}/{request}", archive.id, proof(archive, revision))).await?;
            Ok(())
        }
        .await;
        published.and(self.release(&archive.subject, request).await)
    }

    pub async fn reserve(&self, archive: &Archive, request: Uuid) -> Result<(), RepositoryError> { self.protect(Reservation::Archive(archive), request).await }

    pub async fn reserve_subject(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { self.protect(Reservation::Subject(subject), request).await }

    async fn protect(&self, reservation: Reservation<'_>, request: Uuid) -> Result<(), RepositoryError> {
        let pending = || format!(".pending/{request}");
        let (subject, selected, marker) = match reservation {
            Reservation::Subject(subject) => (subject, None, pending()),
            Reservation::Archive(archive) => (&archive.subject, Some(archive), format!(".reserved/{}/{}/{request}", archive.id, archive.revision())),
            Reservation::Rehearsal(archive) => (&archive.subject, Some(archive), pending()),
        };
        self.mark(subject, &marker).await?;
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        let marks = markers(&prefix, &listed);
        (marks.contains(marker.as_str()) && !released(&marks, &request.to_string()))
            .ok_or_else(|| self.store.provider().refuse(subject, Refusal::State("the reservation is absent or released. Start a new request")))?;
        OptionFuture::from(selected.map(async |archive| {
            (!deleting(&marks, archive))
                .ok_or_else(|| self.store.provider().refuse(self.key(subject, archive.id), Refusal::State("a deletion is unresolved. Let pruning finish or retry it before recovery")))?;
            self.reviewed(archive).await
        }))
        .await
        .transpose()
        .map(drop)
    }

    pub async fn pending(&self, subject: &Subject) -> Result<BTreeSet<Uuid>, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        Ok(pending(&markers(&prefix, &listed)).collect())
    }

    pub async fn discard_reservation(&self, subject: &Subject, request: Uuid) -> Result<(), ProviderError> { self.mark(subject, format!(".retention/abandoned/{request}")).await }

    pub async fn reserved(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<bool, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        Ok(reserved(&markers(&prefix, &listed), id, version))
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
        self.describe(self.listed(subject).await?.map(|(owner, id)| (owner, id, None)), concurrency).await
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
        stream::iter(self.listed(Some(subject)).await?)
            .map(Ok::<_, RepositoryError>)
            .try_fold(None::<Archive>, async |newest, (_, id)| {
                let found = self.find(subject, id).await?.filter(&eligible);
                Ok(newest.into_iter().chain(found).max_by_key(Archive::capture_order))
            })
            .await
    }

    async fn listed(&self, subject: Option<&Subject>) -> Result<impl Iterator<Item = (Subject, Uuid)>, RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.map_or_default(Subject::object_prefix));
        Ok(self.store.list(&prefix).await?.into_iter().filter_map(move |(key, _)| self.parse_key(&key)))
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

    pub async fn reviewed(&self, archive: &Archive) -> Result<Archive, RepositoryError> { self.require_capture(archive, archive.version.as_deref()).await }

    async fn require_capture(&self, archive: &Archive, version: Option<&str>) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, .. } = archive;
        let found = self.find_version(subject, *id, version).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        (found.version == archive.version && found.same_capture(archive)).then_some(found).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })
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
        let dispatches = async || {
            let prefix = format!("{}{}", self.prefix, subject.object_prefix());
            let listed = self.store.list(&format!("{prefix}.retention/dispatch/{id}/")).await?;
            let marks = markers(&prefix, &listed);
            (!unanswered(&marks).any(|pending| pending == id)).ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("a key deletion has no answer. Choose another archive ID")))?;
            Ok::<_, ProviderError>(listed.into_iter().map(|(name, _)| name).collect::<BTreeSet<_>>())
        };
        let before = dispatches().await?;
        let saved = match self.store.create(&key, ArchiveUpload { file, content_type: self.format.content_type, metadata: &metadata, retain_until }).await {
            Ok(Uploaded::Stored { version }) => Ok(Archive { version, ..archive }),
            Err(error) if error.is_rejected() && error.status() != Some(http::StatusCode::CONFLICT) => Err(RepositoryError::Storage(error)),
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
        }?;
        (dispatches().await? == before).then_some(saved).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })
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

    pub async fn unfinished_removal(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<bool, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.retention/")).await?;
        let revision = Archive::version_id(id, version);
        Ok(deletions(&markers(&prefix, &listed)).any(|entry| entry.id == id && entry.revision == revision))
    }

    pub async fn finish_removal(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<Option<ProviderError>, ProviderError> {
        let prefix = format!("{}{}", self.prefix, subject.object_prefix());
        let listed = self.store.list(&format!("{prefix}.")).await?;
        let marks = markers(&prefix, &listed);
        let key = self.key(subject, id);
        self.store.find(&key, version).await?.is_none().ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("the archive is present. Review the removal again")))?;
        Ok(self.finish(subject, &prefix, id, Archive::version_id(id, version), &marks).await.err())
    }

    async fn finish(&self, subject: &Subject, prefix: &str, id: Uuid, revision: Uuid, marks: &BTreeSet<&str>) -> Result<(), ProviderError> {
        let mut attempts = deletions(marks).filter(|entry| entry.id == id && entry.revision == revision).peekable();
        let cleanup = attempts.peek().is_some().then(async || {
            stream::iter(proofs(marks, id, revision))
                .then(async |(name, _)| {
                    let marker = format!("{prefix}{name}");
                    let found = self.store.find(&marker, None).await?;
                    OptionFuture::from(found.as_ref().map(|object| self.store.remove(&marker, object.version.as_deref()))).await.transpose().map(drop)
                })
                .try_collect::<()>()
                .await
        });
        OptionFuture::from(cleanup).await.transpose()?;
        stream::iter(attempts).then(async |entry| self.mark(subject, format!(".retention/finished/{}", entry.attempt)).await).try_collect::<()>().await
    }

    async fn delete(&self, subject: &Subject, id: Uuid, version: Option<&str>, expiry: Option<(&Archive, Option<Uuid>)>) -> Result<Option<ProviderError>, ProviderError> {
        let (key, prefix) = (self.key(subject, id), format!("{}{}", self.prefix, subject.object_prefix()));
        let revision = Archive::version_id(id, version);
        let request = Uuid::new_v4();
        let protected = expiry.and_then(|(_, next)| next).map_or_default(|next| format!("/{next}"));
        let attempt = format!("{id}/{revision}/{request}{protected}");
        self.mark(subject, format!(".retention/deleting/{attempt}")).await?;
        let eligible = |marks: &BTreeSet<&str>| {
            deletions(marks).any(|entry| entry.attempt == attempt).ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("another deletion already finished this request")))?;
            (!reserved(marks, id, version)).ok_or_else(|| self.store.provider().refuse(&key, Refusal::State("a restore needs it")))
        };
        let outcome = async {
            let listed = self.store.list(&prefix).await?;
            let marks = markers(&prefix, &listed);
            eligible(&marks)?;
            OptionFuture::from(expiry.map(async |(archive, successor)| {
                let changed = || self.store.provider().refuse(&key, Refusal::State("its contents or protection changed during pruning"));
                let current = async |candidate| {
                    let object = self.store.find(&self.key(subject, candidate), None).await?.ok_or_else(changed)?;
                    self.format.decode_metadata(subject, candidate, object).map_err(|_| changed())
                };
                OptionFuture::from(rehearsed(&marks, archive).then(async || {
                    let newer = current(successor.ok_or_else(changed)?).await?;
                    (newer.capture_order() > archive.capture_order() && rehearsed(&marks, &newer) && !deleting(&marks, &newer)).ok_or_else(changed)
                }))
                .await
                .transpose()?;
                let found = current(id).await?;
                (found.version == archive.version && found.same_capture(archive) && found.hold.is_none_or(|hold| !hold.is_active(Timestamp::now()))).ok_or_else(changed)
            }))
            .await
            .transpose()?;
            let present = version.is_some() || listed.iter().any(|(name, _)| name == &key);
            let dispatch = (present && version.is_none()).then(|| format!(".retention/dispatch/{id}/{request}"));
            let permission = OptionFuture::from(dispatch.as_ref().map(async |name| {
                self.mark(subject, format!("{name}/sent")).await?;
                let fresh = self.store.list(&format!("{prefix}.")).await?;
                eligible(&markers(&prefix, &fresh))
            }))
            .await
            .transpose();
            let removed = OptionFuture::from((present && permission.is_ok()).then(|| self.store.remove(&key, version))).await.transpose();
            let confirmed = removed.as_ref().err().is_none_or(ProviderError::is_rejected);
            let answered = OptionFuture::from(dispatch.filter(|_| confirmed).map(async |name| self.mark(subject, format!("{name}/answered")).await)).await.transpose();
            permission?;
            removed?;
            Ok::<_, ProviderError>(match answered {
                Ok(_) => self.finish(subject, &prefix, id, revision, &marks).await.err(),
                Err(error) => Some(error),
            })
        }
        .await;
        match outcome {
            Err(error) if error.is_rejected() => {
                drop(self.mark(subject, format!(".retention/finished/{attempt}")).await);
                Err(error)
            }
            result => result,
        }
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
        let unresolved = deletions(&marks).map(|entry| (entry.id, entry.revision)).chain(unanswered(&marks).map(|id| (id, id))).collect::<BTreeSet<_>>();
        let proven = |archive: &&Archive| !covers(&unresolved, archive) && rehearsed(&marks, archive);
        let newest = archives.iter().find(proven).into_iter().chain(saved.filter(proven)).map(Archive::capture_order).max();
        let scheduled = latest.map(|archive| archive.id);
        let now = Timestamp::now();
        let expired = archives.into_iter().filter(|archive| {
            let aged = archive.is_scheduled && cutoff.is_some_and(|cutoff| Duration::try_from(cutoff.duration_since(archive.captured)).is_ok_and(|age| age > keep));
            !in_use && scheduled != Some(archive.id) && ends(archive).map_or(aged, |end| end <= now) && archive.hold.is_none_or(|hold| !hold.is_active(now)) && !covers(&reserved, archive)
        });
        let candidates = expired.filter_map(|archive| {
            let marked = rehearsed(&marks, &archive);
            let successor = newest.filter(|order| marked && *order > archive.capture_order()).map(|(_, id)| id);
            (!marked || successor.is_some()).then_some((archive, successor))
        });
        let removals = stream::iter(candidates).map(async |(archive, successor)| {
            let deletion = apply.then(|| self.delete(subject, archive.id, archive.version.as_deref(), Some((&archive, successor))));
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
        let is_selected = |key: &str, received| self.parse_key(key).is_some_and(|(_, id)| select(id, received));
        let discard = self.pending(subject).await?.is_empty().then(async || self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.object_prefix()), &is_selected, concurrency).await);
        let failed = OptionFuture::from(discard).await.transpose()?.unwrap_or_default();
        let left = failed.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(owner, id)| (owner, id, failure))).collect::<Vec<_>>();
        left.is_empty().ok_or_else(|| RepositoryError::Unremoved { removed: Vec::new(), left, unsettled: Vec::new(), unread: Vec::new() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn markers<'list>(prefix: &str, listed: &'list [(String, Timestamp)]) -> BTreeSet<&'list str> {
    listed.iter().filter_map(|(key, _)| key.strip_prefix(prefix).filter(|name| name.starts_with('.'))).collect()
}

fn proof(archive: &Archive, revision: Uuid) -> Uuid {
    let Archive { captured, is_scheduled, bytes, sha256, description, .. } = archive;
    Uuid::new_v5(&revision, format!("{captured}:{is_scheduled}:{bytes}:{sha256}:{description}").as_bytes())
}

fn rehearsed(marks: &BTreeSet<&str>, archive: &Archive) -> bool {
    let revision = archive.revision();
    let expected = proof(archive, revision);
    proofs(marks, archive.id, revision).any(|(_, found)| found == expected)
}

fn proofs<'mark>(marks: &'mark BTreeSet<&'mark str>, id: Uuid, revision: Uuid) -> impl Iterator<Item = (&'mark str, Uuid)> {
    let directory = format!(".rehearsed/{id}/{revision}/");
    marks.range::<str, _>((Included(directory.as_str()), Unbounded)).copied().map_while(move |name| name.strip_prefix(&directory).map(|suffix| (name, suffix))).filter_map(|(name, suffix)| {
        let (capture, request) = suffix.split_once('/')?;
        request.parse::<Uuid>().ok()?;
        Some((name, capture.parse().ok()?))
    })
}

fn reserved(marks: &BTreeSet<&str>, id: Uuid, version: Option<&str>) -> bool {
    let selected = Archive::version_id(id, version);
    pending(marks).next().is_some() || reservations(marks).any(|(archive, held)| archive == id && (version.is_none() || held == id || held == selected))
}

fn deleting(marks: &BTreeSet<&str>, archive: &Archive) -> bool {
    unanswered(marks).any(|id| id == archive.id)
        || deletions(marks).any(|entry| entry.id == archive.id && (archive.version.is_none() || entry.revision == entry.id || entry.revision == archive.revision()))
}

fn covers(revisions: &BTreeSet<(Uuid, Uuid)>, archive: &Archive) -> bool {
    match archive.version {
        None => revisions.range((archive.id, Uuid::nil())..=(archive.id, Uuid::max())).next().is_some(),
        Some(_) => revisions.contains(&(archive.id, archive.revision())) || revisions.contains(&(archive.id, archive.id)),
    }
}

fn released(marks: &BTreeSet<&str>, request: &str) -> bool { marks.contains(format!(".released/{request}").as_str()) || marks.contains(format!(".retention/abandoned/{request}").as_str()) }

fn pending(marks: &BTreeSet<&str>) -> impl Iterator<Item = Uuid> {
    marks.iter().filter_map(|key| {
        let request = key.strip_prefix(".pending/")?;
        (!released(marks, request)).then_some(request.parse().ok()?)
    })
}

fn reservations(marks: &BTreeSet<&str>) -> impl Iterator<Item = (Uuid, Uuid)> {
    let requested = marks.iter().filter_map(|key| {
        let (id, remaining) = key.strip_prefix(".reserved/")?.split_once('/')?;
        let (version, request) = remaining.split_once('/')?;
        (!released(marks, request)).then_some((id.parse().ok()?, version.parse().ok()?))
    });
    requested.chain(deletions(marks).filter_map(|entry| entry.successor.map(|id| (id, id))))
}

fn unanswered(marks: &BTreeSet<&str>) -> impl Iterator<Item = Uuid> {
    marks.iter().filter_map(|key| {
        let sent = key.strip_suffix("/sent")?;
        let (id, _) = sent.strip_prefix(".retention/dispatch/")?.split_once('/')?;
        (!marks.contains(format!("{sent}/answered").as_str())).then_some(id.parse().ok()?)
    })
}

fn deletions<'mark>(marks: &'mark BTreeSet<&'mark str>) -> impl Iterator<Item = Deletion<'mark>> {
    marks.iter().filter_map(|key| {
        let attempt = key.strip_prefix(".retention/deleting/")?;
        let (id, remaining) = attempt.split_once('/')?;
        let (revision, request) = remaining.split_once('/')?;
        let successor = request.split_once('/').and_then(|(_, held)| held.parse().ok());
        (!marks.contains(format!(".retention/finished/{attempt}").as_str())).then_some(Deletion { attempt, id: id.parse().ok()?, revision: revision.parse().ok()?, successor })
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
