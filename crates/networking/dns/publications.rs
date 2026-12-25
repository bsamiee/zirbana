use core::time::Duration;
use core::{iter, slice};

use futures::future::join_all;
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Looks, Observation, Operation, Progress};

use crate::changes::RecordPlan;
use crate::errors::DnsError;
use crate::propagation::{Expectation, Propagation, propagation, resolver};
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
    pub fn next(self, desired: Vec<RecordSet>) -> Self { Self { previous: self.desired, desired, ..self } }

    #[must_use]
    pub fn settled(self, at: Timestamp) -> Self {
        let replaced = self.previous.iter().filter(|set| !set.is_proxied() && !self.desired.contains(set));
        let expiring = replaced.map(|set| Cached { records: set.clone(), until: at + set.ttl().lifetime() });
        let latest_first = self.cached.iter().cloned().chain(expiring).filter(|held| held.until > at).sorted_unstable().rev();
        let cached = latest_first.dedup_by(|later, earlier| later.records == earlier.records).collect();
        Self { previous: self.desired.clone(), cached, ..self }
    }

    #[must_use]
    pub fn cached_until(&self) -> Option<Timestamp> {
        let is_desired = |held: &RecordSet| self.desired.iter().any(|new| new.key() == held.key() && !new.is_proxied() && held.values().is_subset(new.values()));
        self.cached.iter().filter(|held| !is_desired(&held.records)).map(|held| held.until).max()
    }

    fn provable(&self) -> Vec<Expectation> {
        let answers = |new: &RecordSet, old: &RecordSet| {
            let answers_kind = new.key().kind == RecordType::CNAME || answered(new).iter().any(|kind| answered(old).contains(kind));
            new.key().name == old.key().name && answers_kind
        };
        let withdrawn = self.previous.iter().filter(move |old| !self.desired.iter().any(|new| answers(new, old)));
        iter::chain(self.desired.iter().cloned().map(Expectation::Published), withdrawn.cloned().map(Expectation::Withdrawn)).collect()
    }

    fn unconfirmed(&self, unproven: Vec<Propagation>) -> DnsError { DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), unproven } }

    fn unanswered(&self, within: Duration) -> DnsError {
        let unanswered = |expected| Propagation { expected, name_servers: Err(format!("the proof did not finish within {within:?}")) };
        self.unconfirmed(self.provable().into_iter().map(unanswered).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> { self.send(&self.plan(publication, resumed).await?).await }

    pub async fn progress(&self, operations: &[Operation]) -> Result<Progress, DnsError> {
        let standing = join_all(operations.iter().map(async |operation| {
            let status = self.managed()?.status(operation).await;
            status.map_err(|source| DnsError::from(source.unconfirmed()))
        }));
        let urgency = |progress: &Progress| match progress {
            Progress::Finished | Progress::Expired => (0, None),
            Progress::Pending { after } => (1, *after),
            Progress::Awaiting(_) => (2, None),
            Progress::Failed { .. } => (3, None),
        };
        Ok(standing.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().max_by_key(urgency).unwrap_or(Progress::Finished))
    }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Publication, DnsError> {
        let resolver = resolver()?;
        timeout(within, self.look(&resolver, publication, operations)).await.unwrap_or_else(|_| Err(publication.unanswered(within)))
    }

    pub async fn settle(&self, plan: &RecordPlan, within: Duration) -> Result<Publication, DnsError> {
        let (publication, zone) = (plan.publication(), &self.zone.observed);
        self.serves(publication)?;
        (zone.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "public name servers do not serve a private zone"))?;
        let (started, resolver) = (Instant::now(), resolver()?);
        let left = || within.saturating_sub(started.elapsed());
        let mut operations = self.send(plan).await?;
        let mut last = publication.unanswered(within);
        let proof = async {
            let mut looks = Looks::default();
            loop {
                last = match self.look(&resolver, publication, &operations).await {
                    Err(error) if error.is_pending() => error,
                    outcome => return outcome,
                };
                operations.retain(|_| !matches!(last, DnsError::Unconfirmed { .. }));
                sleep(last.retry_after().unwrap_or_else(|| looks.after(None).min((left() / 2).max(Duration::from_secs(1))))).await;
            }
        };
        let outcome = timeout(left(), proof).await;
        outcome.unwrap_or(Err(last))
    }

    async fn look(&self, resolver: &TokioResolver, publication: &Publication, operations: &[Operation]) -> Result<Publication, DnsError> {
        let zone = &self.zone.observed;
        match self.progress(operations).await? {
            Progress::Finished | Progress::Expired => {
                let seen = propagation(resolver, zone, publication.provable()).await?;
                let unproven = seen.into_iter().filter(|seen| !seen.is_proven()).collect::<Vec<_>>();
                unproven.is_empty().then(|| publication.clone().settled(Timestamp::now())).ok_or_else(|| publication.unconfirmed(unproven))
            }
            progress => Err(DnsError::Unfinished { zone: zone.domain.clone(), operations: operations.to_vec(), progress }),
        }
    }
}

const fn answered(set: &RecordSet) -> &[RecordType] {
    match &set.key().kind {
        RecordType::CNAME => &[RecordType::A, RecordType::AAAA, RecordType::CNAME],
        _ if set.is_proxied() => &[RecordType::A, RecordType::AAAA],
        kind => slice::from_ref(kind),
    }
}
