use core::{fmt, iter, pin::pin, time::Duration};
use std::collections::BTreeSet;

use futures::future::{Either, join_all, select};
use hickory_resolver::{TokioResolver, proto::rr::RecordType};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, sleep_until, timeout};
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
        let direct = self.previous.iter().filter(|old| !old.is_proxied());
        let withdrawn = direct.filter(|old| {
            let RecordKey { name, kind } = old.key();
            !self.desired.iter().filter(|new| new.key().name == *name).any(|new| match new.key().kind {
                RecordType::A | RecordType::AAAA | RecordType::CNAME if *kind == RecordType::CNAME => true,
                other => !new.is_proxied() && (other == RecordType::CNAME || other == *kind),
            })
        });
        let proxies = self.previous.iter().filter(|old| old.is_proxied()).unique_by(|old| &old.key().name);
        let retired = proxies.filter_map(|old| {
            let name = &old.key().name;
            let replacements = self.desired.iter().filter(|new| new.key().name == *name);
            let missing = [RecordType::A, RecordType::AAAA].into_iter().filter(|family| !replacements.clone().any(|new| new.is_proxied() || [RecordType::CNAME, *family].contains(&new.key().kind)));
            match missing.at_most_one() {
                Ok(None) => None,
                Ok(Some(kind)) => Some(Expectation::Absent(RecordKey { name: name.clone(), kind })),
                Err(_) => Some(Expectation::Withdrawn(old.clone())),
            }
        });
        let expected = if self.is_challenge { Expectation::Included } else { Expectation::Published };
        self.desired.iter().cloned().map(expected).chain(withdrawn.cloned().map(Expectation::Withdrawn)).chain(retired)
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
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let unsent = || DnsError::refused(&self.zone.observed.domain, "the deadline passed before DNS publication began");
        (!within.is_zero()).ok_or_else(unsent)?;
        let resolver = resolver()?;
        let mut last = None;
        let settling = async {
            let mut operations = self.apply(plan).await?;
            let mut backoff = PollingBackoff::default();
            loop {
                let error = match self.confirm_once(&resolver, publication, &mut operations).await {
                    Err(error) if matches!(error, DnsError::Unconfirmed { .. }) || error.retry_after().is_some() => error,
                    outcome => return outcome,
                };
                let wait = last.insert(error).retry_after().unwrap_or_else(|| backoff.after(None).min((left() / 2).max(Duration::from_secs(1))));
                sleep(wait).await;
            }
        };
        let Some(end) = started.checked_add(within) else { return settling.await };
        (end > Instant::now()).ok_or_else(unsent)?;
        let outcome = match select(pin!(sleep_until(end)), pin!(settling)).await {
            Either::Left(_) => None,
            Either::Right((outcome, _)) => Some(outcome),
        };
        let expired = || publication.unconfirmed(None, format_args!("DNS publication did not finish within {within:?}. Submitted changes can still take effect"));
        outcome.unwrap_or_else(|| Err(last.unwrap_or_else(expired)))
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
