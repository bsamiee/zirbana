use core::{future::ready, iter, num::NonZero, time::Duration};
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, Expiry, Listing, Subject, Unread};
use crate::journal::{Entry, Extent, Journal, Revision};
use crate::repository::{Repository, RepositoryError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "a run can leave expired archives, which `failures` names"]
pub struct Pruned {
    pub archives: Vec<Archive>,
    pub failures: Vec<(Archive, RepositoryError)>,
    pub unread: Vec<Unread>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    // --- [RESERVATIONS]

    pub async fn reserve(&self, archive: &Archive, request: Uuid, extent: Extent) -> Result<(), RepositoryError> {
        self.announce(&archive.subject, Entry::Reserved { ticket: request, extent, revision: archive.revision() }).await?;
        self.refresh(archive).await.map(drop)
    }

    pub async fn release(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { Ok(self.write(subject, Entry::Closed { ticket: request }).await?) }

    pub async fn reservations(&self, subject: &Subject) -> Result<BTreeSet<Uuid>, RepositoryError> { Ok(self.journal(subject).await?.reservations()) }

    pub async fn is_reserved(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<bool, RepositoryError> {
        Ok(self.journal(subject).await?.reservation(Revision::new(id, version)).is_some())
    }

    // --- [REHEARSALS]

    pub async fn record_rehearsal(&self, archive: &Archive) -> Result<(), RepositoryError> {
        self.refresh(archive).await?;
        self.announce(&archive.subject, Entry::rehearsed(archive)).await?.require_kept(archive.revision())
    }

    // --- [DELETION]

    pub async fn remove(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<(), RepositoryError> { self.delete(subject, id, version, None, async |_| Ok(())).await }

    async fn delete(
        &self,
        subject: &Subject,
        id: Uuid,
        version: Option<&str>,
        successor: Option<Uuid>,
        review: impl AsyncFnOnce(&Journal) -> Result<(), RepositoryError>,
    ) -> Result<(), RepositoryError> {
        let (ticket, revision) = (Uuid::new_v4(), Revision::new(id, version));
        let admission = async {
            let journal = self.announce(subject, Entry::Deleting { ticket, revision, successor }).await?;
            review(&journal).await?;
            Ok::<_, RepositoryError>(journal)
        }
        .await;
        let outcome = match admission {
            Ok(journal) if version.is_none() && !journal.archives.contains_key(&id) => Ok(BTreeSet::new()),
            Ok(journal) => match self.store.remove(&self.key(subject, id), version).await {
                Err(unanswered) if !unanswered.is_rejected() => return Err(unanswered.into()),
                Err(refused) => Err(self.refusal(subject, id, version, refused).await),
                Ok(()) => Ok(journal.settled_by_deletion(revision).collect()),
            },
            Err(refused) => Err(refused),
        };
        let settled = outcome.as_ref().into_iter().flatten().copied().chain(iter::once(ticket)).collect::<BTreeSet<_>>();
        stream::iter(settled).for_each(async |closed| drop(self.write(subject, Entry::Closed { ticket: closed }).await)).await;
        outcome.map(drop)
    }

    async fn refusal(&self, subject: &Subject, id: Uuid, version: Option<&str>, refused: ProviderError) -> RepositoryError {
        let hold = match refused.status() {
            Some(StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED) =>
                self.store.find(&self.key(subject, id), version).await.ok().flatten().and_then(|object| object.hold),
            _ => None,
        };
        match hold.filter(|hold| hold.is_active(Timestamp::now())) {
            Some(hold) => RepositoryError::Held { subject: subject.clone(), id, hold },
            None => refused.into(),
        }
    }

    // --- [EXPIRY]

    pub async fn expired(&self, subject: &Subject, keep: Duration, concurrency: NonZero<usize>) -> Result<Listing, RepositoryError> {
        let (journal, Listing { archives, unread }) = self.review(subject, concurrency).await?;
        Ok(Listing { archives: expired(&journal, archives, keep, Timestamp::now()).map(|(archive, _)| archive).collect(), unread })
    }

    pub async fn prune(&self, subject: &Subject, keep: Duration, concurrency: NonZero<usize>) -> Result<Pruned, RepositoryError> {
        let (journal, Listing { archives, unread }) = self.review(subject, concurrency).await?;
        stream::iter(journal.obsolete()).for_each_concurrent(concurrency.get(), async |entries| drop(self.erase(subject, entries).await)).await;
        let expired = expired(&journal, archives, keep, Timestamp::now());
        let deletions = stream::iter(expired).map(async |(archive, successor)| match self.expire(&archive, successor).await {
            Ok(()) => Some(Ok(archive)),
            Err(RepositoryError::Conflict { .. } | RepositoryError::Deleting { .. } | RepositoryError::Held { .. } | RepositoryError::Missing { .. } | RepositoryError::Reserved { .. }) => None,
            Err(failure) => Some(Err((archive, failure))),
        });
        let (removed, failures) = deletions.buffered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await.into_iter().partition_result();
        Ok(Pruned { archives: removed, failures, unread })
    }

    async fn review(&self, subject: &Subject, concurrency: NonZero<usize>) -> Result<(Journal, Listing), RepositoryError> {
        let journal = self.journal(subject).await?;
        let listing = self.describe(journal.archives.keys().map(|&id| (subject.clone(), id, None)), concurrency).await?;
        Ok((journal, listing))
    }

    async fn expire(&self, archive: &Archive, successor: Option<Uuid>) -> Result<(), RepositoryError> {
        let Archive { subject, id, version, .. } = archive;
        let review = async |journal: &Journal| {
            let newer = match successor {
                Some(successor) => self.find(subject, successor, None).await?,
                None => None,
            };
            let is_replaceable = !journal.is_rehearsed(archive) || newer.is_some_and(|newer| newer.capture_order() > archive.capture_order() && journal.is_rehearsed(&newer));
            is_replaceable.ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })?;
            let hold = self.refresh(archive).await?.hold.filter(|hold| hold.is_active(Timestamp::now()));
            hold.map_or(Ok(()), |hold| Err(RepositoryError::Held { subject: subject.clone(), id: *id, hold }))
        };
        self.delete(subject, *id, version.as_deref(), successor, review).await
    }
}

fn expired(journal: &Journal, archives: Vec<Archive>, keep: Duration, now: Timestamp) -> impl Iterator<Item = (Archive, Option<Uuid>)> {
    let scheduled = archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled && journal.deletion(archive.revision()).is_none());
    let cutoff = scheduled.filter_map(|archive| journal.archives.get(&archive.id).map(|received| archive.captured.min(*received))).max();
    let proven = archives.iter().find(|archive| journal.is_rehearsed(archive) && journal.deletion(archive.revision()).is_none()).map(Archive::capture_order);
    let is_expired = move |archive: &Archive| match archive.expiry {
        Expiry::Scheduled => cutoff.is_some_and(|cutoff| Duration::try_from(cutoff.duration_since(archive.captured)).is_ok_and(|age| age > keep)),
        Expiry::At(end) => end <= now,
        Expiry::Never => false,
    };
    let unprotected = archives.into_iter().filter(move |archive| is_expired(archive) && archive.hold.is_none_or(|hold| !hold.is_active(now)) && journal.reservation(archive.revision()).is_none());
    unprotected.filter_map(move |archive| match (journal.is_rehearsed(&archive), proven.filter(|order| *order > archive.capture_order())) {
        (false, _) => Some((archive, None)),
        (true, Some((_, successor))) => Some((archive, Some(successor))),
        (true, None) => None,
    })
}
