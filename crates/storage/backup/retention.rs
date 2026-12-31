use core::{convert::identity, time::Duration};
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, ArchiveId, Expiry, Listing, Subject};
use crate::errors::{Need, Problem, RepositoryError};
use crate::journal::Journal;
use crate::keys::{Entry, Event, Extent, Item};
use crate::repository::Repository;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ABANDONED: Duration = Duration::from_hours(7 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub keep: Duration,
    pub idle: Duration = ABANDONED,
}

struct Review {
    journal: Journal,
    archives: Vec<(Archive, Result<Option<Uuid>, RepositoryError>)>,
    findings: Vec<RepositoryError>,
    obsolete: Vec<Entry>,
    ended: BTreeSet<Uuid>,
}

// --- [REPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RetainedArchive {
    #[serde(flatten)]
    pub archive: Archive,
    pub need: Need,
}

#[derive(Debug, Default)]
#[must_use = "`findings` names what a run could not read, delete or reach"]
pub struct Pruned {
    pub expired: Vec<Archive>,
    pub remaining: Vec<RetainedArchive>,
    pub findings: Vec<RepositoryError>,
}

impl Pruned {
    fn new(archives: impl IntoIterator<Item = (Archive, Result<(), RepositoryError>)>, findings: impl IntoIterator<Item = RepositoryError>) -> Self {
        let remains = |archive, need, failure| Some(Either::Right((RetainedArchive { archive, need }, failure)));
        let archives = archives.into_iter().filter_map(|(archive, deleted)| match deleted {
            Ok(()) => Some(Either::Left(archive)),
            Err(RepositoryError::Archive { problem: Problem::Missing | Problem::Conflict, .. }) => None,
            Err(RepositoryError::Archive { problem: Problem::Needed(need), .. }) => remains(archive, need, None),
            Err(RepositoryError::Unreached { .. }) => remains(archive, Need::Overdue, None),
            Err(failure) => remains(archive, Need::Overdue, Some(failure)),
        });
        let (expired, (remaining, failures)): (_, (_, Vec<_>)) = archives.partition_map(identity);
        Self { expired, remaining, findings: chain!(findings, failures.into_iter().flatten()).collect() }
    }

    pub fn restorable_since(&self) -> Option<Timestamp> { self.remaining.iter().map(|remaining| remaining.archive.captured).min() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    // --- [RESERVATIONS]

    pub async fn reserve(&self, archive: &Archive, request: Uuid, extent: Extent) -> Result<(), RepositoryError> {
        self.record(archive, &Entry { request, event: Event::Reservation { extent, archive: archive.id.clone() } }).await
    }

    pub async fn release(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { self.write(subject, &Entry { request, event: Event::Closing }).await }

    pub async fn is_reserved(&self, subject: &Subject, archive: &ArchiveId) -> Result<bool, RepositoryError> { Ok(self.journal(subject).await?.reservation(archive).is_some()) }

    // --- [DELETION]

    pub async fn remove(&self, subject: &Subject, archive: &ArchiveId) -> Result<(), RepositoryError> { self.delete(subject, archive, None).await }

    async fn delete(&self, subject: &Subject, id: &ArchiveId, reviewed: Option<(&Archive, Option<Uuid>)>) -> Result<(), RepositoryError> {
        let (request, key, version) = (Uuid::new_v4(), self.key(subject, id.uuid), id.version.as_deref());
        let needed = |need| Problem::Needed(need).of(subject, id.uuid);
        let deleting = async {
            let successor = reviewed.and_then(|(_, successor)| successor);
            let (journal, _) = self.announce(subject, &Entry { request, event: Event::Deletion { archive: id.clone(), successor } }).await?;
            let newer = if let Some(successor) = successor { self.read(subject, &successor.into()).await? } else { None };
            let admitted = match reviewed {
                Some((archive, _)) => journal.deletion(&self.refresh(archive).await?, newer.as_ref(), Timestamp::now()).map(drop),
                None => journal.require_unreserved(id),
            };
            admitted.map_err(needed)?;
            Ok::<_, RepositoryError>(if version.is_some() || journal.archives.contains_key(&id.uuid) { self.store.remove(&key, version).await } else { Ok(()) })
        };
        let deleted = deleting.await;
        if !matches!(&deleted, Ok(Err(unanswered)) if !unanswered.is_rejected()) {
            drop(self.release(subject, request).await);
        }
        let Err(refused) = deleted? else { return Ok(()) };
        let object = self.store.find(&key, version).await.ok().flatten();
        let hold = object.and_then(|object| object.hold).filter(|hold| hold.is_active(Timestamp::now()));
        Err(hold.map_or_else(|| refused.into(), |hold| needed(Need::Held(hold))))
    }

    // --- [EXPIRY]

    pub async fn preview<Answer: Future<Output = bool>>(&self, subject: &Subject, keep: Duration, has_ended: impl Fn(Uuid) -> Answer) -> Result<Pruned, RepositoryError> {
        let Review { archives, findings, .. } = self.review(subject, keep, has_ended).await?;
        Ok(Pruned::new(archives.into_iter().map(|(archive, due)| (archive, due.map(drop))), findings))
    }

    pub async fn prune<Admission, Answer>(&self, subject: &Subject, Policy { keep, idle }: Policy, admit: impl Fn() -> Admission, has_ended: impl Fn(Uuid) -> Answer) -> Result<Pruned, RepositoryError>
    where
        Admission: Future<Output = bool>,
        Answer: Future<Output = bool>,
    {
        let admitted = async || admit().await.ok_or_else(|| RepositoryError::Unreached { subject: subject.clone() });
        admitted().await?;
        let Review { journal, archives, findings, obsolete, ended } = self.review(subject, keep, has_ended).await?;
        drop(self.erase(subject, &obsolete).await);
        let releasing = stream::iter(ended).take_while(|_| admit()).then(async |request| self.release(subject, request).await);
        let unreleased = releasing.filter_map(async |released| released.err()).collect::<Vec<_>>().await;
        let deleting = stream::iter(archives).then(async |(archive, due)| {
            let deleting = async {
                let successor = due?;
                admitted().await?;
                self.delete(subject, &archive.id, Some((&archive, successor))).await
            };
            let deleted = deleting.await;
            (archive, deleted)
        });
        let deleted = deleting.collect::<Vec<_>>().await;
        let discarding = async {
            admitted().await?;
            Ok::<_, RepositoryError>(self.discard_unfinished(&journal, idle).await?)
        };
        let undiscarded = discarding.await.map_or_else(|stopped| vec![stopped], |failures| failures.into_iter().map(RepositoryError::from).collect());
        Ok(Pruned::new(deleted, chain!(findings, unreleased, undiscarded)))
    }

    async fn review<Answer: Future<Output = bool>>(&self, subject: &Subject, keep: Duration, has_ended: impl Fn(Uuid) -> Answer) -> Result<Review, RepositoryError> {
        let (now, mut journal) = (Timestamp::now(), self.journal(subject).await?);
        let interrupted = journal.deletions().map(|(_, deleted)| deleted).filter(|deleted| deleted.version.is_some()).cloned().collect::<BTreeSet<_>>();
        let named = chain!(journal.archives.keys().map(|&uuid| ArchiveId::from(uuid)), interrupted.iter().cloned()).map(|id| (subject.clone(), id)).collect::<Vec<_>>();
        let Listing { archives, unread } = self.describe(named).await?;
        let gone = &interrupted - &chain!(archives.iter().map(|archive| &archive.id), unread.iter().map(|unread| &unread.id)).cloned().collect::<BTreeSet<_>>();
        let obsolete = journal.entries.keys().filter(|entry| journal.is_obsolete(entry) || entry.event.deleted().is_some_and(|deleted| gone.contains(deleted))).cloned().collect();
        let ended = stream::iter(journal.reservations()).filter(|request| has_ended(*request)).collect::<BTreeSet<_>>().await;
        journal.closed.extend(&ended);

        let archives = archives.into_iter().unique_by(|archive| archive.id.clone()).collect::<Vec<_>>();
        let scheduled = archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled && journal.require_present(&archive.id).is_ok());
        let newest = scheduled.filter_map(|archive| journal.archives.get(&archive.id.uuid).map(|received| archive.captured.min(*received))).max();
        let kept_since = newest.map(|newest| newest.checked_sub(keep).unwrap_or(Timestamp::MIN));
        let proven = archives.iter().find(|archive| journal.proves(archive)).cloned();
        let unexpired = |archive: &Archive| match archive.expiry {
            Expiry::Scheduled => kept_since.is_none_or(|since| archive.captured >= since).then_some(Need::Recent),
            Expiry::At(end) => (end > now).then_some(Need::Until(end)),
            Expiry::Never => Some(Need::Requested),
        };
        let due = |archive: &Archive| {
            unexpired(archive).filter(|_| !interrupted.contains(&archive.id)).map_or(Ok(()), Err)?;
            journal.deletion(archive, proven.as_ref(), now)
        };
        let reviewed = archives.into_iter().map(|archive| {
            let due = due(&archive).map_err(|need| Problem::Needed(need).of(subject, archive.id.uuid));
            (archive, due)
        });
        let archives = reviewed.collect();
        Ok(Review { journal, archives, findings: unread.into_iter().map(RepositoryError::from).collect(), obsolete, ended })
    }

    pub(crate) async fn discard_unfinished(&self, journal: &Journal, idle: Duration) -> Result<Vec<ProviderError>, ProviderError> {
        let before = Timestamp::now().checked_sub(idle).unwrap_or(Timestamp::MIN);
        let is_abandoned = |key: &str, received| received < before && matches!(self.keys.parse(key), Some((_, Item::Archive(uuid))) if journal.reservation(&uuid.into()).is_none());
        self.store.discard(&self.keys.address(&journal.subject, &""), &is_abandoned, self.concurrency).await
    }
}
