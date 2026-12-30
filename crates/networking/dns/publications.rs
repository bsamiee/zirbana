use core::{fmt, iter, mem, time::Duration};
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Limits, Observation, Operation, PollingBackoff, ProviderError};

use crate::capabilities::Capabilities;
use crate::changes::Writing;
use crate::errors::DnsError;
use crate::propagation::{Expectation, Propagation};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Visibility, Zone, ZoneClient};

// --- [VALUES] --------------------------------------------------------------------------

const BROWSER_CACHE: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ownership {
    RecordSets,
    Values,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Stage {
    Unsent { former: BTreeSet<RecordSet> },
    Sent { former: BTreeSet<RecordSet>, attempted: BTreeSet<RecordSet> },
    Accepted { former: BTreeSet<RecordSet>, attempted: BTreeSet<RecordSet>, receipts: Vec<Operation> },
    Served,
}

impl Stage {
    fn sent(self) -> Self {
        match self {
            Self::Unsent { former } => Self::Sent { former, attempted: BTreeSet::new() },
            Self::Accepted { former, attempted, .. } => Self::Sent { former, attempted },
            current @ (Self::Sent { .. } | Self::Served) => current,
        }
    }

    fn beside(self, mirrored: &BTreeSet<RecordSet>) -> Self {
        match self {
            Self::Unsent { former } => Self::Unsent { former: &former | mirrored },
            Self::Sent { former, attempted } => Self::Sent { former: &former | mirrored, attempted },
            Self::Accepted { former, attempted, receipts } => Self::Accepted { former: &former | mirrored, attempted, receipts },
            Self::Served => Self::Served,
        }
    }

    fn accepted(self, receipts: Vec<Operation>) -> Self {
        match self.sent() {
            Self::Sent { former, attempted } => Self::Accepted { former, attempted, receipts },
            current @ (Self::Unsent { .. } | Self::Accepted { .. } | Self::Served) => current,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cached {
    pub records: RecordSet,
    pub until: Timestamp,
}

// --- [PUBLICATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub zone: Observation<Zone>,
    pub owner: Uuid,
    pub ownership: Ownership,
    pub records: BTreeSet<RecordSet>,
    pub stage: Stage,
    pub cached: Vec<Cached>,
}

impl Publication {
    #[must_use]
    pub fn new(zone: Observation<Zone>, owner: Uuid, records: impl IntoIterator<Item = RecordSet>) -> Self {
        Self { zone, owner, ownership: Ownership::RecordSets, records: records.into_iter().collect(), stage: Stage::Served, cached: Vec::new() }
    }

    #[must_use]
    pub fn beside_others(self) -> Self { Self { ownership: Ownership::Values, ..self } }

    // --- [TRANSITIONS]

    #[must_use]
    pub fn revised(self, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let stage = match self.stage {
            Stage::Served => Stage::Unsent { former: self.records },
            unsent @ Stage::Unsent { .. } => unsent,
            current @ (Stage::Sent { .. } | Stage::Accepted { .. }) if records == self.records => current,
            Stage::Sent { former, attempted } | Stage::Accepted { former, attempted, .. } => Stage::Sent { former, attempted: &attempted | &self.records },
        };
        Self { records, stage, ..self }
    }

    pub(crate) fn mirror(&self, zone: &Observation<Zone>, capabilities: &Capabilities) -> Self {
        let records = self.records.iter().map(|set| capabilities.writable(set)).collect();
        Self { zone: zone.clone(), records, stage: Stage::Unsent { former: BTreeSet::new() }, ..self.clone() }.mirroring(self, capabilities)
    }

    pub(crate) fn mirroring(self, other: &Self, capabilities: &Capabilities) -> Self {
        let mirrored = other.confirmed().map(|set| capabilities.writable(set)).collect();
        Self { stage: self.stage.beside(&mirrored), ..self }
    }

    fn sent(self) -> Self { Self { stage: self.stage.sent(), ..self } }

    fn accepted(self, receipts: Vec<Operation>) -> Self { Self { stage: self.stage.accepted(receipts), ..self } }

    fn served(self, at: Timestamp) -> Self {
        let replaced = self.former().into_iter().filter(|old| !self.records.contains(*old)).cloned();
        let expiring = replaced.map(|records| {
            let until = at + records.ttl().lifetime() + BROWSER_CACHE;
            Cached { records, until }
        });
        let cached = self.cached.iter().filter(|entry| entry.until > at).cloned().chain(expiring).collect();
        Self { stage: Stage::Served, cached, ..self }
    }

    // --- [QUESTIONS]

    #[must_use]
    pub fn former(&self) -> BTreeSet<&RecordSet> {
        let (former, attempted) = self.predecessors();
        former.iter().chain(attempted.into_iter().flatten()).collect()
    }

    pub(crate) const fn predecessors(&self) -> (&BTreeSet<RecordSet>, Option<&BTreeSet<RecordSet>>) {
        match &self.stage {
            Stage::Unsent { former } => (former, None),
            Stage::Sent { former, attempted } | Stage::Accepted { former, attempted, .. } => (former, Some(attempted)),
            Stage::Served => (&self.records, None),
        }
    }

    fn confirmed(&self) -> impl Iterator<Item = &RecordSet> {
        let (former, records) = match &self.stage {
            Stage::Unsent { former } | Stage::Sent { former, .. } => (Some(former), None),
            Stage::Accepted { former, .. } => (Some(former), Some(&self.records)),
            Stage::Served => (None, Some(&self.records)),
        };
        former.into_iter().chain(records).flatten()
    }

    pub(crate) const fn is_sent(&self) -> bool { matches!(self.stage, Stage::Sent { .. } | Stage::Accepted { .. }) }

    pub(crate) fn keys(&self) -> BTreeSet<RecordKey> { iter::chain(self.former(), &self.records).map(RecordSet::key).cloned().collect() }

    pub fn former_answers(&self) -> impl Iterator<Item = &Cached> {
        self.cached.iter().filter(|Cached { records: old, .. }| {
            !self.records.iter().any(|new| match (old.is_proxied(), new.is_proxied()) {
                (true, true) => new.key().name == old.key().name,
                (false, false) => new.key() == old.key() && old.values().is_subset(new.values()),
                (true, false) | (false, true) => false,
            })
        })
    }

    #[must_use]
    pub fn cached_until(&self) -> Option<Timestamp> { self.former_answers().map(|entry| entry.until).max() }

    #[must_use]
    pub fn expectations(&self) -> Vec<Expectation> {
        match self.ownership {
            Ownership::RecordSets => iter::chain(self.records.iter().cloned().map(Expectation::Published), self.withdrawn_sets()).collect(),
            Ownership::Values => iter::chain(self.records.iter().cloned().map(Expectation::Included), self.withdrawn_values()).collect(),
        }
    }

    fn withdrawn_values(&self) -> impl Iterator<Item = Expectation> {
        self.former().into_iter().filter_map(|old| {
            let kept = self.records.iter().filter(|new| new.key() == old.key()).flat_map(RecordSet::values).cloned().collect::<BTreeSet<_>>();
            old.with_values(old.values() - &kept).map(Expectation::Withdrawn)
        })
    }

    fn withdrawn_sets(&self) -> impl Iterator<Item = Expectation> {
        let (proxied, direct): (Vec<_>, Vec<_>) = self.former().into_iter().partition(|old| old.is_proxied());
        let desired = &self.records;
        let replacements = move |old: &RecordSet| {
            let name = old.key().name.clone();
            desired.iter().filter(move |new| new.key().name == name)
        };
        let withdrawn = direct.into_iter().filter(move |old| {
            let kind = old.key().kind;
            !replacements(old).any(|new| match new.key().kind {
                RecordType::A | RecordType::AAAA | RecordType::CNAME if kind == RecordType::CNAME => true,
                other => !new.is_proxied() && (other == RecordType::CNAME || other == kind),
            })
        });
        let retired = proxied.into_iter().unique_by(|old| &old.key().name).filter_map(move |old| {
            let is_replaced = |family: &RecordType| replacements(old).any(|new| new.is_proxied() || [RecordType::CNAME, *family].contains(&new.key().kind));
            match [RecordType::A, RecordType::AAAA].into_iter().filter(|family| !is_replaced(family)).collect_vec().as_slice() {
                [] => None,
                [kind] => Some(Expectation::Absent(RecordKey { name: old.key().name.clone(), kind: *kind })),
                _ => Some(Expectation::Withdrawn(old.clone())),
            }
        });
        withdrawn.cloned().map(Expectation::Withdrawn).chain(retired)
    }

    fn unconfirmed(&self, unproven: Vec<Propagation>, source: Option<DnsError>) -> DnsError {
        DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), unproven, source: source.map(Box::new) }
    }
}

// --- [PROGRESS]

#[derive(Debug)]
pub enum Progress {
    Stage(Publication),
    Wait { publication: Publication, after: Option<Duration>, reason: DnsError },
    Served(Publication),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Convergence {
    pub propagation: Vec<Propagation>,
    pub cached: Vec<Cached>,
}

impl fmt::Display for Convergence {
    fn fmt(&self, lines: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached = self.cached.iter().map(|Cached { records, until }| format!("{} {}, resolvers can answer it until {until}", records.key(), records.zone_values().format(", ")));
        write!(lines, "{}", self.propagation.iter().map(ToString::to_string).chain(cached).format("\n"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn advance(&self, publication: &Publication) -> Result<Progress, DnsError> {
        self.serves(publication)?;
        let current = Publication { zone: self.zone.clone(), ..publication.clone() };
        match &current.stage {
            Stage::Unsent { .. } => Ok(Progress::Stage(if self.plan(&current).await?.changes.is_empty() { current.accepted(Vec::new()) } else { current.sent() })),
            Stage::Sent { .. } => {
                let plan = self.plan(&current).await?;
                let writing = if plan.changes.is_empty() { Writing::Accepted(Vec::new()) } else { self.write(&current, &plan).await? };
                Ok(Progress::Stage(match writing {
                    Writing::Accepted(receipts) => current.accepted(receipts),
                    Writing::Overtaken => current,
                }))
            }
            Stage::Accepted { receipts, .. } => match self.status(receipts).await? {
                zirbana_accounts::Progress::Pending { after } => Ok(Progress::Wait { reason: current.unconfirmed(Vec::new(), None), publication: current, after }),
                zirbana_accounts::Progress::Failed { reason } | zirbana_accounts::Progress::Awaiting(reason) => {
                    let failure = DnsError::protocol("finish the change at the provider")(reason);
                    Ok(Progress::Wait { reason: current.unconfirmed(Vec::new(), Some(failure)), publication: current.sent(), after: None })
                }
                zirbana_accounts::Progress::Ending { .. } | zirbana_accounts::Progress::Expired | zirbana_accounts::Progress::Finished => self.prove(current).await,
            },
            Stage::Served => Ok(Progress::Served(current)),
        }
    }

    pub async fn publish<E: From<DnsError>>(&self, publication: Publication, within: Duration, mut record: impl AsyncFnMut(&Publication) -> Result<(), E>) -> Result<Publication, E> {
        let (deadline, mut backoff) = (Deadline::after(within), PollingBackoff::from(Limits::default().pauses));
        let (mut current, mut unsent, mut objection) = (publication, None, None);
        loop {
            let next = match deadline.run(self.advance(&current)).await {
                Some(Ok(Progress::Served(served))) => return record(&served).await.map(|()| served),
                Some(Ok(Progress::Stage(next))) => next,
                Some(Ok(Progress::Wait { publication, after, reason })) => {
                    let pause = after.unwrap_or_else(|| backoff.after(None).min((deadline.left() / 2).max(Duration::from_secs(1))));
                    sleep(pause.min(deadline.left())).await;
                    objection = Some(reason);
                    publication
                }
                Some(Err(rejection))
                    if rejection.is_rejected()
                        && let Some(former) = &unsent =>
                    return record(former).await.and(Err(rejection.into())),
                Some(Err(failure)) => return Err(failure.into()),
                None => return Err(objection.unwrap_or_else(|| if current.is_sent() { current.unconfirmed(Vec::new(), None) } else { ProviderError::TimedOut.into() }).into()),
            };
            if next != current {
                record(&next).await?;
            }
            let former = mem::replace(&mut current, next);
            unsent = match current.stage {
                Stage::Sent { .. } => unsent.or(Some(former).filter(|former| !former.is_sent())),
                Stage::Unsent { .. } | Stage::Accepted { .. } | Stage::Served => None,
            };
        }
    }

    pub async fn convergence(&self, publication: &Publication) -> Result<Convergence, DnsError> {
        self.serves(publication)?;
        let propagation = self.propagation(publication.expectations()).await?;
        Ok(Convergence { propagation, cached: publication.clone().served(Timestamp::now()).former_answers().cloned().collect() })
    }

    async fn status(&self, receipts: &[Operation]) -> Result<zirbana_accounts::Progress, DnsError> {
        match (&self.provider, Operation::collect(receipts.iter().cloned())) {
            (Some(provider), Some(operation)) => Ok(provider.status(&operation).await.map_err(ProviderError::unconfirmed)?),
            (Some(_), None) | (None, _) => Ok(zirbana_accounts::Progress::Finished),
        }
    }

    async fn prove(&self, publication: Publication) -> Result<Progress, DnsError> {
        let proofs = match self.zone.observed.visibility {
            Some(Visibility::Private) => Ok(Vec::new()),
            Some(Visibility::Public) | None => self.propagation(publication.expectations()).await,
        };
        let reason = match proofs.map(|proofs| proofs.into_iter().filter(|proof| !proof.is_proven()).collect_vec()) {
            Ok(unproven) if unproven.is_empty() => return Ok(Progress::Served(publication.served(Timestamp::now()))),
            Ok(unproven) => publication.unconfirmed(unproven, None),
            Err(error) => publication.unconfirmed(Vec::new(), Some(error)),
        };
        match self.plan(&publication).await {
            Ok(plan) if !plan.changes.is_empty() => Ok(Progress::Wait { publication: publication.sent(), after: None, reason }),
            Err(refusal @ DnsError::Refused { .. }) => Err(refusal),
            Ok(_) | Err(_) => Ok(Progress::Wait { publication, after: None, reason }),
        }
    }
}
