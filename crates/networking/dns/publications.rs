use core::time::Duration;
use core::{fmt, iter, slice};
use std::collections::BTreeSet;

use futures::future::join_all;
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RecordType;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Looks, Observation, Operation, Progress, ProviderError};

use crate::changes::RecordPlan;
use crate::errors::DnsError;
use crate::propagation::{Expectation, Propagation, propagation, resolver};
use crate::records::RecordSet;
use crate::zones::{Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub fn withdrawn(self) -> Self {
        let standing = iter::chain(self.previous, self.desired).collect::<BTreeSet<_>>();
        Self { previous: standing.into_iter().collect(), desired: Vec::new(), ..self }
    }

    #[must_use]
    pub fn settled(self, at: Timestamp) -> Self {
        let replaced = self.previous.iter().filter(|set| !self.desired.contains(set));
        let expiring = replaced.map(|records| Cached { records: records.clone(), until: at + records.ttl().lifetime() });
        let cached = self.cached.into_iter().filter(|held| held.until > at).chain(expiring).collect();
        Self { previous: self.desired.clone(), cached, ..self }
    }

    #[must_use]
    pub fn cached_until(&self) -> Option<Timestamp> {
        let is_desired = |held: &RecordSet| {
            self.desired.iter().any(|new| match (held.is_proxied(), new.is_proxied()) {
                (true, true) => new.key().name == held.key().name,
                (false, false) => new.key() == held.key() && held.values().is_subset(new.values()),
                _ => false,
            })
        };
        self.cached.iter().filter(|held| !is_desired(&held.records)).map(|held| held.until).max()
    }

    fn provable(&self) -> impl Iterator<Item = Expectation> {
        let answers = |new: &RecordSet, old: &RecordSet| {
            let is_hidden = new.is_proxied() && !old.is_proxied() && old.key().kind != RecordType::CNAME;
            new.key().name == old.key().name && !is_hidden && (new.key().kind == RecordType::CNAME || answered(new).iter().any(|kind| answered(old).contains(kind)))
        };
        let withdrawn = self.previous.iter().filter(move |old| !self.desired.iter().any(|new| answers(new, old)));
        self.desired.iter().cloned().map(Expectation::Published).chain(withdrawn.cloned().map(Expectation::Withdrawn))
    }

    fn unproven(&self, reason: impl fmt::Display) -> DnsError { self.unconfirmed(None, self.provable().map(|expected| Propagation { expected, objections: vec![reason.to_string()] }).collect()) }

    fn unconfirmed(&self, after: Option<Duration>, unproven: Vec<Propagation>) -> DnsError { DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after, unproven } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> { self.send(&self.plan(publication, resumed).await?).await }

    pub async fn progress(&self, operations: &[Operation]) -> Result<Progress, DnsError> {
        let standing = join_all(operations.iter().map(async |operation| self.managed()?.status(operation).await.map_err(|source| DnsError::from(source.unconfirmed())))).await;
        let standing = standing.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(standing
            .into_iter()
            .filter(|progress| !matches!(progress, Progress::Finished | Progress::Expired | Progress::Ending { .. }))
            .min_by_key(|progress| matches!(progress, Progress::Pending { .. }))
            .unwrap_or(Progress::Finished))
    }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Publication, DnsError> {
        let resolver = resolver()?;
        timeout(within, self.look(&resolver, publication, &mut operations.to_vec())).await.unwrap_or_else(|_| Err(publication.unproven(format_args!("the proof did not finish within {within:?}"))))
    }

    pub async fn settle(&self, plan: &RecordPlan, within: Duration) -> Result<Publication, DnsError> {
        let publication = plan.publication();
        self.serves(publication)?;
        self.zone.observed.check_public()?;
        let (started, resolver) = (Instant::now(), resolver()?);
        let left = || within.saturating_sub(started.elapsed());
        let mut operations = self.send(plan).await?;
        let mut last = publication.unproven(format_args!("the proof did not finish within {within:?}"));
        let proof = async {
            let mut looks = Looks::default();
            loop {
                last = match self.look(&resolver, publication, &mut operations).await {
                    Err(error) if matches!(error, DnsError::Unconfirmed { .. }) || error.retry_after().is_some() => error,
                    outcome => return outcome,
                };
                sleep(last.retry_after().unwrap_or_else(|| looks.after(None).min((left() / 2).max(Duration::from_secs(1))))).await;
            }
        };
        let outcome = timeout(left(), proof).await;
        outcome.unwrap_or(Err(last))
    }

    async fn look(&self, resolver: &TokioResolver, publication: &Publication, operations: &mut Vec<Operation>) -> Result<Publication, DnsError> {
        match self.progress(operations).await? {
            Progress::Finished | Progress::Expired | Progress::Ending { .. } => {
                operations.clear();
                let seen = propagation(resolver, &self.zone.observed, publication.provable().collect()).await?;
                let unproven = seen.into_iter().filter(|seen| !seen.is_proven()).collect::<Vec<_>>();
                unproven.is_empty().then(|| publication.clone().settled(Timestamp::now())).ok_or_else(|| publication.unconfirmed(None, unproven))
            }
            Progress::Pending { after } => Err(publication.unconfirmed(after, Vec::new())),
            Progress::Awaiting(reason) | Progress::Failed { reason } => Err(ProviderError::sdk(self.managed()?.provider(), "finish the DNS change")(reason).unconfirmed().into()),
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
