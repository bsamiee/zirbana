use core::sync::atomic::{AtomicBool, Ordering};
use core::{cmp::Reverse, time::Duration};
use std::collections::BTreeSet;

use futures::{FutureExt, Stream, StreamExt, stream};
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, ArchiveId, Expiry, Listing, Subject};
use crate::errors::{Need, Problem, RepositoryError};
use crate::journal::{Entry, Event, Extent, Journal};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub keep: Duration,
    pub idle: Duration,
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
    pub restorable_since: Option<Timestamp>,
    pub remaining: Vec<RetainedArchive>,
    pub findings: Vec<RepositoryError>,
}

struct Review {
    journal: Journal,
    expiring: Vec<(Archive, Event)>,
    remaining: Vec<RetainedArchive>,
    obsolete: Vec<Entry>,
    findings: Vec<RepositoryError>,
}

impl From<Review> for Pruned {
    fn from(Review { expiring, remaining, findings, .. }: Review) -> Self {
        let restorable_since = remaining.iter().map(|remaining| remaining.archive.captured).min();
        Self { expired: expiring.into_iter().map(|(archive, _)| archive).collect(), restorable_since, remaining, findings }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    // --- [RESERVATIONS]

    pub async fn reserve(&self, archive: &Archive, request: Uuid, extent: Extent) -> Result<(), RepositoryError> {
        self.announce(&archive.subject, &Entry { request, event: Event::Reservation { extent, archive: archive.into() } }).await?;
        self.refresh(archive).await.map(drop)
    }

    pub async fn release(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { Ok(self.write(subject, &Entry { request, event: Event::Closing }).await?) }

    pub async fn is_reserved(&self, subject: &Subject, archive: &ArchiveId) -> Result<bool, RepositoryError> { Ok(self.journal(subject).await?.reservation(archive).is_some()) }

    // --- [DELETION]

    pub async fn remove(&self, subject: &Subject, archive: &ArchiveId) -> Result<(), RepositoryError> { self.delete(subject, archive, Event::Deletion { archive: archive.clone() }, None).await }

    async fn delete(&self, subject: &Subject, archive: &ArchiveId, event: Event, reviewed: Option<&Archive>) -> Result<(), RepositoryError> {
        let (entry, key) = (Entry { request: Uuid::new_v4(), event }, self.key(subject, archive.id));
        let admission = async {
            let journal = self.announce(subject, &entry).await?;
            if let Some(reviewed) = reviewed {
                let newer = if let Event::Succession { successor, .. } = entry.event { self.find(subject, &successor.into()).await? } else { None };
                let deletion = journal.deletion(&self.refresh(reviewed).await?, newer.as_ref(), Timestamp::now());
                deletion.map_err(|need| Problem::Needed(need).of(subject, archive.id))?;
            }
            Ok::<_, RepositoryError>(archive.version.is_some() || journal.archives.contains_key(&archive.id))
        }
        .await;
        let deleted = match &admission {
            Ok(true) => self.store.remove(&key, archive.version.as_deref()).await,
            Ok(false) | Err(_) => Ok(()),
        };
        if deleted.as_ref().map_or_else(ProviderError::is_rejected, |()| true) {
            drop(self.release(subject, entry.request).await);
        }
        admission?;
        let Err(refused) = deleted else { return Ok(()) };
        let object = self.store.find(&key, archive.version.as_deref()).await.ok().flatten();
        let hold = object.and_then(|object| object.hold).filter(|hold| hold.is_active(Timestamp::now()));
        Err(hold.map_or_else(|| refused.into(), |hold| Problem::Needed(Need::Held(hold)).of(subject, archive.id)))
    }

    // --- [EXPIRY]

    pub fn preview<'run>(&'run self, subjects: impl IntoIterator<Item = &'run Subject>, keep: Duration) -> impl Stream<Item = (&'run Subject, Result<Pruned, RepositoryError>)> {
        let reviewing = stream::iter(subjects).map(move |subject| self.review(subject, keep, Timestamp::now()).map(move |review| (subject, review.map(Pruned::from))));
        reviewing.buffered(self.concurrency.get())
    }

    pub fn prune<'run, Admission, Answer>(
        &'run self,
        subjects: impl IntoIterator<Item = &'run Subject>,
        policy: Policy,
        admit: &'run impl Fn() -> Admission,
        has_ended: &'run impl Fn(Uuid) -> Answer,
    ) -> impl Stream<Item = (&'run Subject, Result<Pruned, RepositoryError>)>
    where
        Admission: Future<Output = bool>,
        Answer: Future<Output = bool>,
    {
        stream::iter(subjects).map(move |subject| self.expire(subject, policy, admit, has_ended).map(move |pruned| (subject, pruned))).buffered(self.concurrency.get())
    }

    async fn review(&self, subject: &Subject, keep: Duration, now: Timestamp) -> Result<Review, RepositoryError> {
        let journal = self.journal(subject).await?;
        let current = self.describe(journal.archives.keys().map(|&id| (subject.clone(), id.into()))).await?;
        let described = |listing: &Listing| chain!(listing.archives.iter().map(ArchiveId::from), listing.unread.iter().map(ArchiveId::from)).collect::<BTreeSet<_>>();
        let listed = described(&current);
        let interrupted = journal.deletions().map(|(_, deleted)| deleted).filter(|deleted| deleted.version.is_some() && !listed.iter().any(|archive| archive.overlaps(deleted)));
        let interrupted = interrupted.cloned().collect::<BTreeSet<_>>();
        let hidden = self.describe(interrupted.iter().map(|deleted| (subject.clone(), deleted.clone()))).await?;
        let gone = &interrupted - &described(&hidden);
        let obsolete = journal.entries.keys().filter(|entry| journal.is_obsolete(entry) || entry.deleted().is_some_and(|deleted| gone.contains(deleted))).cloned().collect();

        let scheduled = current.archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled && journal.is_present(&ArchiveId::from(*archive)));
        let newest = scheduled.filter_map(|archive| journal.archives.get(&archive.id).map(|received| archive.captured.min(*received))).max();
        let is_past = |archive: &Archive| newest.is_some_and(|newest| Duration::try_from(newest.duration_since(archive.captured)).is_ok_and(|age| age > keep));
        let proven = current.archives.iter().find(|archive| journal.proves(archive)).cloned();
        let unexpired = |archive: &Archive| match archive.expiry {
            Expiry::Scheduled => (!is_past(archive)).then_some(Need::Recent),
            Expiry::At(end) => (end > now).then_some(Need::Until(end)),
            Expiry::Never => Some(Need::Requested),
        };
        let archives = chain!(current.archives.into_iter().map(|archive| (unexpired(&archive), archive)), hidden.archives.into_iter().map(|archive| (None, archive)));
        let archives = archives.sorted_by_key(|(_, archive)| Reverse(archive.capture_order()));
        let (expiring, remaining) = archives.partition_map(|(need, archive)| match need.map_or_else(|| journal.deletion(&archive, proven.as_ref(), now), Err) {
            Ok(deletion) => Either::Left((archive, deletion)),
            Err(need) => Either::Right(RetainedArchive { archive, need }),
        });
        Ok(Review { journal, expiring, remaining, obsolete, findings: chain!(current.unread, hidden.unread).map(RepositoryError::from).collect() })
    }

    async fn expire<Admission, Answer>(&self, subject: &Subject, Policy { keep, idle }: Policy, admit: &impl Fn() -> Admission, has_ended: &impl Fn(Uuid) -> Answer) -> Result<Pruned, RepositoryError>
    where
        Admission: Future<Output = bool>,
        Answer: Future<Output = bool>,
    {
        let is_refused = AtomicBool::new(false);
        let admitted = async || {
            let is_admitted = !is_refused.load(Ordering::Relaxed) && admit().await;
            is_refused.store(!is_admitted, Ordering::Relaxed);
            is_admitted
        };
        let unreached = |archives| RepositoryError::Unreached { subject: subject.clone(), archives };
        if !admitted().await {
            return Ok(Pruned { findings: vec![unreached(Vec::new())], ..Pruned::default() });
        }
        let now = Timestamp::now();
        let Review { journal, expiring, remaining, obsolete, findings } = self.review(subject, keep, now).await?;
        drop(self.erase(subject, &obsolete).await);

        let (mut expired, mut refused, mut overdue, mut left) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (archive, deletion) in expiring {
            let outcome = if admitted().await { Some(self.delete(subject, &ArchiveId::from(&archive), deletion, Some(&archive)).await) } else { None };
            match outcome {
                None => left.push(archive),
                Some(Ok(())) => expired.push(archive),
                Some(Err(RepositoryError::Archive { problem: Problem::Needed(need), .. })) => refused.push(RetainedArchive { archive, need }),
                Some(Err(RepositoryError::Archive { problem: Problem::Missing | Problem::Conflict, .. })) => {}
                Some(Err(source)) => overdue.push((archive, source)),
            }
        }
        let after = self.journal(subject).await;
        let unfinished = match &after {
            Ok(after) if admitted().await => self.discard_unfinished(after, now.checked_sub(idle).unwrap_or(Timestamp::MIN)).await.err(),
            Ok(_) | Err(_) => None,
        };
        let releasing = stream::iter(journal.reservations()).filter(|request| has_ended(*request)).take_while(|_| admitted());
        let releases = releasing.then(async |request| self.release(subject, request).await.map(|()| request)).collect::<Vec<_>>().await;
        let (released, unreleased): (BTreeSet<_>, Vec<_>) = releases.into_iter().partition_result();

        let has_vanished = |id: &Uuid| after.as_ref().is_ok_and(|after| journal.archives.contains_key(id) && !after.archives.contains_key(id));
        let remaining = remaining.into_iter().filter(|remaining| !has_vanished(&remaining.archive.id)).map(|remaining| match remaining.need {
            Need::Reserved { request } if released.contains(&request) => RetainedArchive { need: Need::Released { request }, ..remaining },
            need => RetainedArchive { need, ..remaining },
        });
        let remaining = remaining.chain(refused).sorted_by_key(|remaining| Reverse(remaining.archive.capture_order())).collect::<Vec<_>>();
        let restorable_since = chain!(remaining.iter().map(|remaining| &remaining.archive), overdue.iter().map(|(archive, _)| archive), &left).map(|archive| archive.captured).min();
        let stopped = is_refused.into_inner().then(|| unreached(left.iter().map(ArchiveId::from).collect()));
        let overdue = overdue.into_iter().map(|(archive, source)| RepositoryError::Overdue { archive: ArchiveId::from(&archive), subject: archive.subject, source: source.into() });
        let findings = chain!(findings, unfinished, unreleased, after.err().map(RepositoryError::from), overdue, stopped).collect();
        Ok(Pruned { expired, restorable_since, remaining, findings })
    }

    pub(crate) async fn discard_unfinished(&self, journal: &Journal, before: Timestamp) -> Result<(), RepositoryError> {
        let is_abandoned = |key: &str, received| received < before && self.parse_key(key).is_some_and(|(_, id)| journal.reservation(&id.into()).is_none());
        let failures = self.store.discard(&self.archive_prefix(&journal.subject), &is_abandoned, self.concurrency).await?;
        let failures = failures.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(_, id)| (id, failure))).collect::<Vec<_>>();
        failures.is_empty().ok_or_else(|| RepositoryError::Unfinished { subject: journal.subject.clone(), failures })
    }
}
