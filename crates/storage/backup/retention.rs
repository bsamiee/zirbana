use core::{cmp::Reverse, fmt, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{FutureExt, Stream, StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, ArchiveId, Expiry, Listing, Subject, Unread};
use crate::journal::{Entry, Extent, Journal};
use crate::repository::{Problem, Repository, RepositoryError};
use crate::stores::{Hold, Removal, UnfinishedUploads};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RestorePoint {
    pub name: String,
    #[schemars(with = "String")]
    pub instant: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

impl From<&Archive> for RestorePoint {
    fn from(archive: &Archive) -> Self { Self { name: ArchiveId::from(archive).to_string(), instant: archive.captured, bytes: Some(archive.bytes) } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RemainingPoint<Need> {
    #[serde(flatten)]
    pub point: RestorePoint,
    pub need: Need,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "`findings` names what a run could not read, delete or reach"]
pub struct Pruned<Need, Finding> {
    pub expired: Vec<RestorePoint>,
    pub restorable_since: Option<Timestamp>,
    pub remaining: Vec<RemainingPoint<Need>>,
    pub findings: Vec<Finding>,
}

// --- [NEEDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Need {
    Recent,
    Until(#[schemars(with = "String")] Timestamp),
    Requested,
    Held(Hold),
    Reserved { request: Uuid },
    Released { request: Uuid },
    Proven,
}

impl fmt::Display for Need {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Recent => formatter.write_str("the schedule still keeps it"),
            Self::Until(end) => write!(formatter, "its own end is {end}"),
            Self::Requested => formatter.write_str("it was made on request"),
            Self::Held(hold) => write!(formatter, "the store holds it {hold}"),
            Self::Reserved { request } => write!(formatter, "request {request} needs it"),
            Self::Released { request } => write!(formatter, "request {request} needed it, which has ended. The next run can delete it"),
            Self::Proven => formatter.write_str("no newer one was rehearsed"),
        }
    }
}

enum Unexpired {
    Needed(Need),
    Gone,
    Failed(RepositoryError),
}

impl From<RepositoryError> for Unexpired {
    fn from(error: RepositoryError) -> Self {
        match error {
            RepositoryError::Archive { problem: Problem::Held { hold }, .. } => Self::Needed(Need::Held(hold)),
            RepositoryError::Archive { problem: Problem::Reserved { request }, .. } => Self::Needed(Need::Reserved { request }),
            RepositoryError::Archive { problem: Problem::Deleting { .. }, .. } => Self::Needed(Need::Proven),
            RepositoryError::Archive { problem: Problem::Missing | Problem::Conflict, .. } => Self::Gone,
            error => Self::Failed(error),
        }
    }
}

// --- [RUNS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub keep: Duration,
    pub idle: Duration,
}

struct Review {
    journal: Journal,
    remaining: BTreeMap<Uuid, RemainingPoint<Need>>,
    hidden: BTreeMap<Uuid, RemainingPoint<Need>>,
    expiring: Vec<(Archive, Option<Uuid>)>,
    unread: Vec<Unread>,
    settled: BTreeSet<Uuid>,
}

impl Review {
    fn new(journal: Journal, current: Listing, hidden: Listing, keep: Duration, now: Timestamp) -> Self {
        let is_present = |archive: &Archive| journal.deletion(&archive.into()).is_none();
        let scheduled = current.archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled && is_present(archive));
        let newest = scheduled.filter_map(|archive| journal.archives.get(&archive.id).map(|received| archive.captured.min(*received))).max();
        let is_past = |archive: &Archive| newest.is_some_and(|newest| Duration::try_from(newest.duration_since(archive.captured)).is_ok_and(|age| age > keep));
        let proven = current.archives.iter().find(|archive| journal.is_rehearsed(archive) && is_present(archive)).map(Archive::capture_order);
        let obstacle = |archive: &Archive| {
            let hold = archive.hold.filter(|hold| hold.is_active(now)).map(Need::Held);
            hold.or_else(|| journal.reservation(&archive.into()).map(|request| Need::Reserved { request }))
        };
        let successor = |archive: &Archive| match (archive.expiry, obstacle(archive)) {
            (Expiry::Scheduled, _) if !is_past(archive) => Err(Need::Recent),
            (Expiry::At(end), _) if end > now => Err(Need::Until(end)),
            (Expiry::Never, _) => Err(Need::Requested),
            (_, Some(need)) => Err(need),
            (_, None) if !journal.is_rehearsed(archive) => Ok(None),
            (_, None) => proven.filter(|order| *order > archive.capture_order()).map(|(_, successor)| Some(successor)).ok_or(Need::Proven),
        };
        let divide = |archive: Archive, successor: Result<Option<Uuid>, Need>| match successor {
            Err(need) => Either::Left((archive.id, RemainingPoint { point: RestorePoint::from(&archive), need })),
            Ok(successor) => Either::Right((archive, successor)),
        };

        let described = hidden.archives.iter().map(ArchiveId::from).chain(hidden.unread.iter().map(|unread| ArchiveId { id: unread.id, version: unread.version.clone() })).collect::<BTreeSet<_>>();
        let gone = journal.interrupted_deletions().into_iter().filter(|archive| !described.contains(archive));
        let settled = gone.flat_map(|archive| journal.settled_by_deletion(archive)).collect();
        let (remaining, mut expiring): (_, Vec<_>) = current.archives.into_iter().partition_map(|archive| {
            let successor = successor(&archive);
            divide(archive, successor)
        });
        let (needed, interrupted): (_, Vec<_>) = hidden.archives.into_iter().partition_map(|archive| {
            let obstacle = obstacle(&archive);
            divide(archive, obstacle.map_or(Ok(None), Err))
        });
        expiring.extend(interrupted);
        Self { journal, remaining, hidden: needed, expiring, unread: current.unread.into_iter().chain(hidden.unread).collect(), settled }
    }
}

impl From<Review> for Pruned<Need, RepositoryError> {
    fn from(Review { mut remaining, hidden, expiring, unread, .. }: Review) -> Self {
        remaining.extend(hidden);
        let restorable_since = remaining.values().map(|remaining| remaining.point.instant).min();
        Self {
            expired: expiring.iter().map(|(archive, _)| archive.into()).collect(),
            restorable_since,
            remaining: newest_first(remaining),
            findings: unread.into_iter().map(RepositoryError::from).collect(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    // --- [RESERVATIONS]

    pub async fn reserve(&self, archive: &Archive, request: Uuid, extent: Extent) -> Result<(), RepositoryError> {
        self.announce(&archive.subject, &Entry::Reservation { ticket: request, extent, revision: ArchiveId::from(archive).into() }).await?;
        self.refresh(archive).await.map(drop)
    }

    pub async fn release(&self, subject: &Subject, request: Uuid) -> Result<(), RepositoryError> { Ok(self.write(subject, &Entry::Closing { ticket: request }).await?) }

    pub async fn is_reserved(&self, subject: &Subject, archive: &ArchiveId) -> Result<bool, RepositoryError> { Ok(self.journal(subject).await?.reservation(archive).is_some()) }

    // --- [DELETION]

    pub async fn remove(&self, subject: &Subject, archive: &ArchiveId) -> Result<(), RepositoryError> { self.delete(subject, archive, None, async |_| Ok(())).await }

    async fn delete<E: From<RepositoryError>>(&self, subject: &Subject, archive: &ArchiveId, successor: Option<Uuid>, review: impl AsyncFnOnce(&Journal) -> Result<(), E>) -> Result<(), E> {
        let ticket = Uuid::new_v4();
        let admission = async {
            let journal = self.announce(subject, &Entry::deletion(ticket, archive, successor)).await?;
            review(&journal).await?;
            Ok::<_, E>(journal)
        }
        .await;
        let outcome = match admission {
            Ok(journal) if archive.version.is_none() && !journal.archives.contains_key(&archive.id) => Ok(BTreeSet::new()),
            Ok(journal) => match self.store.backend.remove(&self.key(subject, archive.id), archive.version.as_deref()).await {
                Err(unanswered) if !unanswered.is_rejected() => return Err(RepositoryError::from(unanswered).into()),
                #[cfg(feature = "azure")]
                Ok(Removal::Hidden { refusal }) => return Err(self.refusal(subject, archive, refusal).await.into()),
                Err(refused) => Err(self.refusal(subject, archive, refused).await.into()),
                Ok(Removal::Deleted) => Ok(journal.settled_by_deletion(archive).collect()),
            },
            Err(refused) => Err(refused),
        };
        let settled = outcome.as_ref().into_iter().flatten().copied().chain(iter::once(ticket)).collect::<BTreeSet<_>>();
        stream::iter(settled).for_each(async |closed| drop(self.write(subject, &Entry::Closing { ticket: closed }).await)).await;
        outcome.map(drop)
    }

    async fn refusal(&self, subject: &Subject, archive: &ArchiveId, refused: ProviderError) -> RepositoryError {
        let object = self.store.backend.find(&self.key(subject, archive.id), archive.version.as_deref()).await.ok().flatten();
        let hold = object.and_then(|object| object.hold).filter(|hold| hold.is_active(Timestamp::now()));
        hold.map_or_else(|| refused.into(), |hold| Problem::Held { hold }.of(subject, archive.id))
    }

    // --- [EXPIRY]

    pub fn preview<'run>(&'run self, subjects: impl IntoIterator<Item = &'run Subject>, keep: Duration) -> impl Stream<Item = (&'run Subject, Result<Pruned<Need, RepositoryError>, RepositoryError>)> {
        let reviewing = stream::iter(subjects).map(move |subject| self.review(subject, keep, Timestamp::now()).map(move |review| (subject, review.map(Pruned::from))));
        reviewing.buffered(self.concurrency.get())
    }

    pub fn prune<'run, Admission, Answer>(
        &'run self,
        subjects: impl IntoIterator<Item = &'run Subject>,
        policy: Policy,
        admit: &'run impl Fn() -> Admission,
        has_ended: &'run impl Fn(Uuid) -> Answer,
    ) -> impl Stream<Item = (&'run Subject, Result<Pruned<Need, RepositoryError>, RepositoryError>)>
    where
        Admission: Future<Output = bool>,
        Answer: Future<Output = bool>,
    {
        stream::iter(subjects).map(move |subject| self.expire(subject, policy, admit, has_ended).map(move |pruned| (subject, pruned))).buffered(self.concurrency.get())
    }

    async fn review(&self, subject: &Subject, keep: Duration, now: Timestamp) -> Result<Review, RepositoryError> {
        let journal = self.journal(subject).await?;
        let current = self.describe(journal.archives.keys().map(|&id| (subject.clone(), id.into()))).await?;
        let hidden = self.describe(journal.interrupted_deletions().into_iter().map(|archive| (subject.clone(), archive.clone()))).await?;
        Ok(Review::new(journal, current, hidden, keep, now))
    }

    async fn expire<Admission, Answer>(
        &self,
        subject: &Subject,
        Policy { keep, idle }: Policy,
        admit: &impl Fn() -> Admission,
        has_ended: &impl Fn(Uuid) -> Answer,
    ) -> Result<Pruned<Need, RepositoryError>, RepositoryError>
    where
        Admission: Future<Output = bool>,
        Answer: Future<Output = bool>,
    {
        let unreached = |archives| RepositoryError::Unreached { subject: subject.clone(), archives };
        admit().await.ok_or_else(|| unreached(Vec::new()))?;
        let now = Timestamp::now();
        let Review { journal, mut remaining, hidden, mut expiring, unread, settled } = self.review(subject, keep, now).await?;
        stream::iter(journal.obsolete()).for_each(async |entries| drop(self.erase(subject, entries).await)).await;
        stream::iter(settled).for_each(async |request| drop(self.release(subject, request).await)).await;

        let mut findings = unread.into_iter().map(RepositoryError::from).collect::<Vec<_>>();
        let (mut outcomes, mut released) = (Vec::with_capacity(expiring.len()), BTreeSet::new());
        let working = async {
            for (archive, successor) in &expiring {
                admit().await.then_some(())?;
                outcomes.push(self.expire_archive(archive, *successor).await);
            }
            if let Some(uploads) = self.store.backend.unfinished_uploads() {
                admit().await.then_some(())?;
                findings.extend(self.discard_unfinished(uploads, subject, now.checked_sub(idle).unwrap_or(Timestamp::MIN)).await.err());
            }
            for request in journal.reservations() {
                if has_ended(request).await {
                    admit().await.then_some(())?;
                    match self.release(subject, request).await {
                        Ok(()) => drop(released.insert(request)),
                        Err(failure) => findings.push(failure),
                    }
                }
            }
            Some(())
        };
        let is_done = working.await.is_some();
        match self.arrivals(subject).await {
            Ok(arrivals) => remaining.retain(|id, _| arrivals.contains_key(id)),
            Err(unlisted) => findings.push(unlisted.into()),
        }
        remaining.extend(hidden);

        let left = expiring.split_off(outcomes.len());
        let mut overdue = left.iter().map(|(archive, _)| archive.captured).collect::<Vec<_>>();
        let mut expired = Vec::with_capacity(outcomes.len());
        for ((archive, _), outcome) in iter::zip(&expiring, outcomes) {
            match outcome {
                Ok(()) => expired.push(archive.into()),
                Err(Unexpired::Gone) => {}
                Err(Unexpired::Needed(need)) => drop(remaining.insert(archive.id, RemainingPoint { point: archive.into(), need })),
                Err(Unexpired::Failed(source)) => {
                    overdue.push(archive.captured);
                    findings.push(RepositoryError::Overdue { subject: subject.clone(), archive: archive.into(), source: source.into() });
                }
            }
        }
        for RemainingPoint { need, .. } in remaining.values_mut() {
            if let Need::Reserved { request } = *need
                && released.contains(&request)
            {
                *need = Need::Released { request };
            }
        }
        findings.extend((!is_done).then(|| unreached(left.iter().map(|(archive, _)| archive.into()).collect())));
        let restorable_since = remaining.values().map(|remaining| remaining.point.instant).chain(overdue).min();
        Ok(Pruned { expired, restorable_since, remaining: newest_first(remaining), findings })
    }

    async fn expire_archive(&self, archive: &Archive, successor: Option<Uuid>) -> Result<(), Unexpired> {
        let subject = &archive.subject;
        let review = async |journal: &Journal| {
            let newer = match successor {
                Some(successor) => self.find(subject, &successor.into()).await?,
                None => None,
            };
            let is_replaceable = !journal.is_rehearsed(archive) || newer.is_some_and(|newer| newer.capture_order() > archive.capture_order() && journal.is_rehearsed(&newer));
            is_replaceable.ok_or(Unexpired::Needed(Need::Proven))?;
            let hold = self.refresh(archive).await?.hold.filter(|hold| hold.is_active(Timestamp::now()));
            hold.map_or(Ok(()), |hold| Err(Unexpired::Needed(Need::Held(hold))))
        };
        self.delete(subject, &archive.into(), successor, review).await
    }

    async fn discard_unfinished(&self, uploads: &dyn UnfinishedUploads, subject: &Subject, before: Timestamp) -> Result<(), RepositoryError> {
        let journal = self.journal(subject).await?;
        let is_abandoned = |key: &str, received| received < before && self.parse_key(key).is_some_and(|(_, id)| journal.reservation(&id.into()).is_none());
        let failures = uploads.discard(&self.archive_prefix(subject), &is_abandoned, self.concurrency).await?;
        let failures = failures.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(_, id)| (id, failure))).collect::<Vec<_>>();
        failures.is_empty().ok_or_else(|| RepositoryError::Unfinished { subject: subject.clone(), failures })
    }
}

fn newest_first(remaining: BTreeMap<Uuid, RemainingPoint<Need>>) -> Vec<RemainingPoint<Need>> { remaining.into_values().sorted_by_key(|remaining| Reverse(remaining.point.instant)).collect() }
