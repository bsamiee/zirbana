use core::{fmt, iter, ops::ControlFlow, time::Duration};
use std::collections::BTreeSet;

use futures::FutureExt;
use hickory_resolver::{TokioResolver, proto::rr::RecordType};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, Observation, Operation, Pending, ProviderError};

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
pub enum Records {
    Replace { previous: Vec<RecordSet>, desired: Vec<RecordSet> },
    Present(RecordSet),
    CleanUp(Vec<RecordSet>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub zone: Observation<Zone>,
    pub owner: Uuid,
    pub records: Records,
    #[serde(default)]
    pub cached: Vec<Cached>,
}

impl Publication {
    #[must_use]
    pub const fn new(zone: Observation<Zone>, owner: Uuid, desired: Vec<RecordSet>) -> Self { Self { zone, owner, records: Records::Replace { previous: Vec::new(), desired }, cached: Vec::new() } }

    #[must_use]
    pub fn previous(&self) -> &[RecordSet] {
        match &self.records {
            Records::Replace { previous, .. } | Records::CleanUp(previous) => previous,
            Records::Present(_) => &[],
        }
    }

    #[must_use]
    pub fn desired(&self) -> &[RecordSet] {
        match &self.records {
            Records::Replace { desired, .. } => desired,
            Records::Present(proof) => core::slice::from_ref(proof),
            Records::CleanUp(_) => &[],
        }
    }

    #[must_use]
    pub fn revised(self, desired: Vec<RecordSet>) -> Self {
        let previous = match self.records {
            Records::Replace { previous, .. } => previous,
            Records::Present(_) | Records::CleanUp(_) => Vec::new(),
        };
        Self { records: Records::Replace { previous, desired }, ..self }
    }

    #[must_use]
    pub fn next(self, desired: Vec<RecordSet>) -> Self {
        let previous = match self.records {
            Records::Replace { desired, .. } => desired,
            Records::Present(_) | Records::CleanUp(_) => Vec::new(),
        };
        Self { records: Records::Replace { previous, desired }, ..self }
    }

    #[must_use]
    pub fn withdrawn(self) -> Self {
        let records = match self.records {
            Records::Replace { previous, desired } => Records::Replace { previous: iter::chain(previous, desired).sorted_unstable().dedup().collect(), desired: Vec::new() },
            Records::Present(proof) => Records::CleanUp(vec![proof]),
            cleanup @ Records::CleanUp(_) => cleanup,
        };
        Self { records, ..self }
    }

    #[must_use]
    pub fn settled(self, at: Timestamp) -> Self {
        let replaced = self.previous().iter().filter(|set| !self.desired().contains(set));
        let expiring = replaced.map(|records| Cached { records: records.clone(), until: at + records.ttl().lifetime() });
        let cached = self.cached.iter().filter(|entry| entry.until > at).cloned().chain(expiring).collect();
        let records = match self.records {
            Records::Replace { desired, .. } => Records::Replace { previous: desired.clone(), desired },
            Records::CleanUp(_) => Records::CleanUp(Vec::new()),
            present @ Records::Present(_) => present,
        };
        Self { records, cached, ..self }
    }

    #[must_use]
    pub fn cached_until(&self) -> Option<Timestamp> {
        let is_desired = |old: &RecordSet| {
            self.desired().iter().any(|new| match (old.is_proxied(), new.is_proxied()) {
                (true, true) => new.key().name == old.key().name,
                (false, false) => new.key() == old.key() && old.values().is_subset(new.values()),
                _ => false,
            })
        };
        self.cached.iter().filter(|entry| !is_desired(&entry.records)).map(|entry| entry.until).max()
    }

    pub(crate) fn keys(&self) -> BTreeSet<RecordKey> { iter::chain(self.previous(), self.desired()).map(RecordSet::key).cloned().collect() }

    fn expectations(&self) -> Vec<Expectation> {
        let (previous, desired) = match &self.records {
            Records::Present(proof) => return vec![Expectation::Included(proof.clone())],
            Records::CleanUp(proofs) => return proofs.iter().cloned().map(Expectation::Withdrawn).collect(),
            Records::Replace { previous, desired } => (previous, desired),
        };
        let direct = previous.iter().filter(|old| !old.is_proxied());
        let withdrawn = direct.filter(|old| {
            let RecordKey { name, kind } = old.key();
            !desired.iter().filter(|new| new.key().name == *name).any(|new| match new.key().kind {
                RecordType::A | RecordType::AAAA | RecordType::CNAME if *kind == RecordType::CNAME => true,
                other => !new.is_proxied() && (other == RecordType::CNAME || other == *kind),
            })
        });
        let proxies = previous.iter().filter(|old| old.is_proxied()).unique_by(|old| &old.key().name);
        let retired = proxies.filter_map(|old| {
            let name = &old.key().name;
            let replacements = desired.iter().filter(|new| new.key().name == *name);
            let missing = [RecordType::A, RecordType::AAAA].into_iter().filter(|family| !replacements.clone().any(|new| new.is_proxied() || [RecordType::CNAME, *family].contains(&new.key().kind)));
            match missing.at_most_one() {
                Ok(None) => None,
                Ok(Some(kind)) => Some(Expectation::Absent(RecordKey { name: name.clone(), kind })),
                Err(_) => Some(Expectation::Withdrawn(old.clone())),
            }
        });
        desired.iter().cloned().map(Expectation::Published).chain(withdrawn.cloned().map(Expectation::Withdrawn)).chain(retired).collect()
    }

    fn after_submission(&self, error: DnsError) -> DnsError { if error.is_rejected() { self.unconfirmed(error.retry_after(), error) } else { error } }

    fn unconfirmed(&self, after: Option<Duration>, reason: impl fmt::Display) -> DnsError {
        let reason = reason.to_string();
        let unproven = self.expectations().into_iter().map(|expected| Propagation { expected, objections: vec![reason.clone()] }).collect();
        DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after, unproven }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> { self.apply(&self.plan(publication, resumed).await?).await }

    pub async fn probe(&self, publication: &Publication) -> Result<Publication, DnsError> {
        self.serves(publication)?;
        async { self.prove(&resolver()?, publication).await }.await.map_err(|error| publication.after_submission(error))
    }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Publication, DnsError> {
        self.serves(publication)?;
        async {
            self.zone.observed.require_public()?;
            self.wait(publication, operations, &resolver()?, Deadline::after(within)).await
        }
        .await
        .map_err(|error| publication.after_submission(error))
    }

    pub async fn settle(&self, plan: &RecordPlan, within: Duration) -> Result<Publication, DnsError> {
        let publication = plan.publication();
        self.zone.observed.require_public()?;
        (!within.is_zero()).ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "the deadline passed before DNS publication began"))?;
        let (deadline, resolver) = (Deadline::after(within), resolver()?);
        let expired = || publication.unconfirmed(None, format_args!("DNS publication did not finish within {within:?}. Submitted changes can still take effect"));
        let operations = deadline.run(self.apply(plan)).await.ok_or_else(expired)??;
        self.wait(publication, &operations, &resolver, deadline).await.map_err(|error| publication.after_submission(error))
    }

    async fn wait(&self, publication: &Publication, operations: &[Operation], resolver: &TokioResolver, deadline: Deadline) -> Result<Publication, DnsError> {
        if let Some(operation) = Operation::collect(operations.iter().cloned()) {
            self.managed()?.finish(Some(&operation), "finish the DNS change", deadline.left()).await.map_err(ProviderError::unconfirmed)?;
        }
        let timeout = |last: Option<DnsError>| last.unwrap_or_else(|| publication.unconfirmed(None, "the deadline passed before the name servers answered"));
        deadline.poll(|| self.prove(resolver, publication).map(progress), timeout).await
    }

    async fn prove(&self, resolver: &TokioResolver, publication: &Publication) -> Result<Publication, DnsError> {
        let unproven = propagation(resolver, &self.zone.observed, self.record_capabilities(), publication.expectations()).await?.into_iter().filter(|seen| !seen.is_proven()).collect::<Vec<_>>();
        unproven.is_empty().then(|| publication.clone().settled(Timestamp::now())).ok_or_else(|| DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after: None, unproven })
    }
}

fn progress<T>(answer: Result<T, DnsError>) -> Result<ControlFlow<T, Pending<DnsError>>, DnsError> {
    match answer {
        Err(reason) if matches!(reason, DnsError::Unconfirmed { .. }) || reason.retry_after().is_some() => Ok(ControlFlow::Continue(Pending { after: reason.retry_after(), reason })),
        outcome => outcome.map(ControlFlow::Break),
    }
}
