use core::convert::identity;
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::join_all;
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, Progress};

use crate::errors::DnsError;
use crate::propagation::{Propagation, propagation};
use crate::records::RecordSet;
use crate::zones::{Visibility, Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Cached {
    pub records: RecordSet,
    pub until: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub zone: Observation<Zone>,
    pub owner: Uuid,
    pub previous: Vec<RecordSet>,
    pub desired: Vec<RecordSet>,
    #[serde(default)]
    pub cached: Vec<Cached>,
}

impl Publication {
    #[must_use]
    pub const fn new(zone: Observation<Zone>, owner: Uuid, desired: Vec<RecordSet>) -> Self { Self { zone, owner, previous: Vec::new(), desired, cached: Vec::new() } }

    #[must_use]
    pub fn next(self, agreed: Timestamp, desired: Vec<RecordSet>) -> Self {
        let latest_first = self.replaced(agreed).sorted_unstable().rev();
        let cached = latest_first.dedup_by(|later, earlier| later.records == earlier.records).collect();
        Self { previous: self.desired, desired, cached, ..self }
    }

    #[must_use]
    pub fn cached_until(&self, agreed: Timestamp) -> Option<Timestamp> {
        let is_desired = |held: &RecordSet| self.desired.iter().any(|new| new.key() == held.key() && !new.is_proxied() && held.values().is_subset(new.values()));
        self.replaced(agreed).filter(|held| !is_desired(&held.records)).map(|held| held.until).max()
    }

    fn replaced(&self, agreed: Timestamp) -> impl Iterator<Item = Cached> {
        let stopped = self.previous.iter().filter(move |set| !set.is_proxied() && !self.desired.contains(set));
        let expiring = stopped.map(move |set| Cached { records: set.clone(), until: agreed + set.ttl().lifetime() });
        self.cached.iter().cloned().chain(expiring).filter(move |held| held.until > agreed)
    }

    fn provable(&self) -> impl Iterator<Item = &RecordSet> {
        let is_alias = |set: &RecordSet| set.is_proxied() || set.key().kind == RecordType::CNAME;
        let answers = move |new: &RecordSet, old: &RecordSet| new.key().name == old.key().name && (new.key().kind == old.key().kind || is_alias(new) || is_alias(old));
        let withdrawn = self.previous.iter().filter(move |old| !self.desired.iter().any(|new| answers(new, old)));
        self.desired.iter().chain(withdrawn)
    }

    fn is_proven(&self, seen: &Propagation) -> bool { if self.desired.contains(&seen.records) { seen.is_published() } else { seen.is_withdrawn() } }

    fn unconfirmed(&self, unproven: Vec<Propagation>) -> DnsError { DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), unproven } }

    fn unanswered(&self, within: Duration) -> DnsError {
        let unanswered = |records: &RecordSet| Propagation { records: records.clone(), delegated: Err(format!("the proof did not finish within {within:?}")), name_servers: Vec::new() };
        self.unconfirmed(self.provable().map(unanswered).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", publication.zone.observed.domain)))?;
        match self.provider {
            Some(_) => self.apply(&self.plan(publication.owner, &publication.previous, &publication.desired, resumed).await?).await,
            None => Ok(Vec::new()),
        }
    }

    pub async fn progress(&self, operations: &[Operation]) -> Result<Progress, DnsError> {
        let standing = join_all(operations.iter().map(async |operation| {
            let status = self.managed()?.status(operation).await;
            status.map_err(|source| DnsError::from(source.unconfirmed()))
        }));
        Ok(standing.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().fold(Progress::Finished, |earlier, later| match (earlier, later) {
            (failed @ Progress::Failed { .. }, _) | (_, failed @ Progress::Failed { .. }) => failed,
            (awaiting @ Progress::Awaiting(_), _) | (_, awaiting @ Progress::Awaiting(_)) => awaiting,
            (Progress::Pending { after: earlier }, Progress::Pending { after: later }) => Progress::Pending { after: earlier.max(later) },
            (pending @ Progress::Pending { .. }, _) | (_, pending @ Progress::Pending { .. }) => pending,
            (Progress::Finished | Progress::Expired, Progress::Finished | Progress::Expired) => Progress::Finished,
        }))
    }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Progress, DnsError> {
        timeout(within, self.observe(publication, operations)).await.unwrap_or_else(|_| Err(publication.unanswered(within)))
    }

    pub async fn settle(&self, publication: &Publication, resumed: bool, within: Duration) -> Result<(), DnsError> {
        let zone = &self.zone.observed;
        (zone.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "public name servers do not serve a private zone"))?;
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let operations = self.publish(publication, resumed).await?;
        let unfinished = |progress| DnsError::Unfinished { zone: zone.domain.clone(), operations: operations.clone(), progress };
        let delays = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).build();
        stream::iter(delays.map(Ok))
            .try_fold(publication.unanswered(within), async |last, delay| -> Result<DnsError, Result<(), DnsError>> {
                let (evidence, asked) = match timeout(left(), self.observe(publication, &operations)).await {
                    Err(_) => Err(Err(last)),
                    Ok(Ok(Progress::Finished | Progress::Expired)) => Err(Ok(())),
                    Ok(Ok(Progress::Pending { after })) => Ok((unfinished(Progress::Pending { after }), after)),
                    Ok(Ok(progress @ (Progress::Awaiting(_) | Progress::Failed { .. }))) => Err(Err(unfinished(progress))),
                    Ok(Err(evidence @ DnsError::Unconfirmed { .. })) => Ok((evidence, None)),
                    Ok(Err(error)) => match error.retry_after() {
                        Some(asked) => Ok((error, Some(asked))),
                        None => Err(Err(error)),
                    },
                }?;
                match asked.unwrap_or_else(|| delay.min(left() / 2)) {
                    wait if wait < left() => {
                        sleep(wait).await;
                        Ok(evidence)
                    }
                    _ => Err(Err(evidence)),
                }
            })
            .await
            .map_or_else(identity, Err)
    }

    async fn observe(&self, publication: &Publication, operations: &[Operation]) -> Result<Progress, DnsError> {
        match self.progress(operations).await? {
            Progress::Finished | Progress::Expired => {
                let provable = publication.provable().cloned().collect::<Vec<_>>();
                let seen = propagation(&self.zone.observed, &provable).await?;
                let unproven = seen.into_iter().filter(|seen| !publication.is_proven(seen)).collect::<Vec<_>>();
                unproven.is_empty().then_some(Progress::Finished).ok_or_else(|| publication.unconfirmed(unproven))
            }
            open => Ok(open),
        }
    }
}
