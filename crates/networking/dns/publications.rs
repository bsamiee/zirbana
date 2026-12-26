use core::{fmt, iter, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use hickory_resolver::{TokioResolver, proto::rr::RecordType};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, PollingBackoff, Progress, ProviderError};

use crate::propagation::{Expectation, Propagation, propagation, resolver};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Zone, ZoneClient};
use crate::{changes::RecordPlan, errors::DnsError};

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
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub is_challenge: bool,
    #[serde(default)]
    pub cached: Vec<Cached>,
}

impl Publication {
    #[must_use]
    pub const fn new(zone: Observation<Zone>, owner: Uuid, desired: Vec<RecordSet>) -> Self { Self { zone, owner, previous: Vec::new(), desired, is_challenge: false, cached: Vec::new() } }

    #[must_use]
    pub fn next(self, desired: Vec<RecordSet>) -> Self { Self { previous: self.desired, desired, is_challenge: false, ..self } }

    #[must_use]
    pub fn withdrawn(self) -> Self { Self { previous: iter::chain(self.previous, self.desired).sorted_unstable().dedup().collect(), desired: Vec::new(), ..self } }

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

    pub(crate) fn keys(&self) -> BTreeSet<RecordKey> { iter::chain(&self.previous, &self.desired).map(RecordSet::key).cloned().collect() }

    fn expectations(&self) -> impl Iterator<Item = Expectation> {
        let replaces_answer = |new: &RecordSet, old: &RecordSet| {
            let is_hidden = new.is_proxied() && !old.is_proxied() && old.key().kind != RecordType::CNAME;
            new.key().name == old.key().name && !is_hidden && (new.key().kind == RecordType::CNAME || query_types(new).iter().any(|kind| query_types(old).contains(kind)))
        };
        let withdrawn = self.previous.iter().filter(move |old| !self.desired.iter().any(|new| replaces_answer(new, old)));
        let expected = if self.is_challenge { Expectation::Included } else { Expectation::Published };
        self.desired.iter().cloned().map(expected).chain(withdrawn.cloned().map(Expectation::Withdrawn))
    }

    fn unconfirmed(&self, after: Option<Duration>, reason: impl fmt::Display) -> DnsError {
        let reason = reason.to_string();
        let unproven = self.expectations().map(|expected| Propagation { expected, objections: vec![reason.clone()] }).collect();
        DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after, unproven }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> { self.apply(&self.plan(publication, resumed).await?).await }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Publication, DnsError> {
        self.serves(publication)?;
        self.zone.observed.require_public()?;
        let resolver = resolver()?;
        let proof = timeout(within, self.confirm_once(&resolver, publication, &mut operations.to_vec())).await;
        proof.unwrap_or_else(|_| Err(publication.unconfirmed(None, format_args!("the proof did not finish within {within:?}"))))
    }

    pub async fn settle(&self, plan: &RecordPlan, within: Duration) -> Result<Publication, DnsError> {
        let publication = plan.publication();
        self.zone.observed.require_public()?;
        let (started, resolver) = (Instant::now(), resolver()?);
        let left = || within.saturating_sub(started.elapsed());
        let mut operations = self.apply(plan).await?;
        let mut last = publication.unconfirmed(None, format_args!("the proof did not finish within {within:?}"));
        let proof = async {
            let mut backoff = PollingBackoff::default();
            loop {
                last = match self.confirm_once(&resolver, publication, &mut operations).await {
                    Err(error) if matches!(error, DnsError::Unconfirmed { .. }) || error.retry_after().is_some() => error,
                    outcome => return outcome,
                };
                sleep(last.retry_after().unwrap_or_else(|| backoff.after(None).min((left() / 2).max(Duration::from_secs(1))))).await;
            }
        };
        let outcome = timeout(left(), proof).await;
        outcome.unwrap_or(Err(last))
    }

    async fn confirm_once(&self, resolver: &TokioResolver, publication: &Publication, operations: &mut Vec<Operation>) -> Result<Publication, DnsError> {
        let followed = operations.iter().map(async |operation| {
            let provider = self.managed()?;
            match provider.status(operation).await.map_err(ProviderError::unconfirmed)? {
                Progress::Finished | Progress::Expired | Progress::Ending { .. } => Ok(()),
                Progress::Pending { after } => Err(publication.unconfirmed(after, "the provider has not finished the change")),
                Progress::Awaiting(reason) | Progress::Failed { reason } => Err(DnsError::from(ProviderError::sdk(provider.provider(), "finish the DNS change")(reason).unconfirmed())),
            }
        });
        let unfinished = join_all(followed).await.into_iter().filter_map(Result::err).min_by_key(|error| matches!(error, DnsError::Unconfirmed { .. }));
        unfinished.map_or(Ok(()), Err)?;
        operations.clear();
        let unproven = propagation(resolver, &self.zone.observed, publication.expectations().collect()).await?.into_iter().filter(|seen| !seen.is_proven()).collect::<Vec<_>>();
        unproven.is_empty().then(|| publication.clone().settled(Timestamp::now())).ok_or_else(|| DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after: None, unproven })
    }
}

const fn query_types(set: &RecordSet) -> &[RecordType] {
    match &set.key().kind {
        RecordType::CNAME => &[RecordType::A, RecordType::AAAA, RecordType::CNAME],
        _ if set.is_proxied() => &[RecordType::A, RecordType::AAAA],
        kind => slice::from_ref(kind),
    }
}
