use core::{iter, time::Duration};
use std::collections::BTreeSet;

use futures::future::{OptionFuture, join_all};
use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Limits, Observation, Operation, PollingBackoff, ProviderError};

use crate::changes::RecordChange;
use crate::errors::DnsError;
use crate::propagation::{Expectation, Propagation};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Record, Visibility, Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ownership {
    RecordSets,
    Values,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[strum(serialize_all = "kebab-case")]
pub enum Stage {
    Unsent,
    Sent,
    Accepted { operation: Operation },
    Served,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{} {records}, which resolvers can answer until {until}", records.key())]
pub struct Cached {
    pub records: RecordSet,
    pub until: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub zone: Observation<Zone>,
    pub owner: Uuid,
    pub ownership: Ownership,
    pub records: BTreeSet<RecordSet>,
    pub former: BTreeSet<RecordSet>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub attempted: BTreeSet<RecordSet>,
    pub stage: Stage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached: Vec<Cached>,
}

impl Publication {
    pub fn new(zone: &ZoneClient, owner: Uuid, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let (zone, former) = (zone.zone.clone(), records.clone());
        Self { zone, owner, ownership: Ownership::RecordSets, records, former, attempted: BTreeSet::new(), stage: Stage::Served, cached: Vec::new() }
    }

    pub fn beside_others(self) -> Self { Self { ownership: Ownership::Values, ..self } }

    // --- [QUESTIONS]

    pub fn sets(&self) -> BTreeSet<&RecordSet> { self.former.iter().chain(&self.attempted).chain(&self.records).collect() }

    pub(crate) fn sent(&self) -> impl Iterator<Item = &RecordSet> { self.attempted.iter().chain(self.records.iter().filter(|_| self.stage != Stage::Unsent)) }
    pub(crate) const fn is_outstanding(&self) -> bool { !self.attempted.is_empty() || matches!(self.stage, Stage::Sent | Stage::Accepted { .. }) }

    pub fn former_answers(&self) -> impl Iterator<Item = &Cached> {
        self.cached.iter().filter(|Cached { records: old, .. }| {
            !self.records.iter().any(|new| match (old.is_proxied(), new.is_proxied()) {
                (true, true) => new.key().name == old.key().name,
                (false, false) => new.key() == old.key() && old.values().is_subset(new.values()),
                (true, false) | (false, true) => false,
            })
        })
    }

    pub fn cached_until(&self) -> Option<Timestamp> { self.former_answers().map(|entry| entry.until).max() }

    fn expectations(&self) -> Vec<Expectation> {
        let published = match self.ownership {
            Ownership::RecordSets => Expectation::Published,
            Ownership::Values => Expectation::Included,
        };
        let withdrawn = self.sets().into_iter().flat_map(|old| {
            let RecordKey { name, kind } = old.key();
            let beside = self.records.iter().filter(|new| new.key().name == *name).collect_vec();
            let answers = |kind: RecordType, new: &RecordSet| [kind, RecordType::CNAME].contains(&new.key().kind) || kind == RecordType::CNAME && new.key().kind.is_ip_addr();
            if old.is_proxied() {
                let left = [RecordType::A, RecordType::AAAA].into_iter().filter(|family| !beside.iter().any(|new| new.is_proxied() || answers(*family, new)));
                return left.map(|kind| Expectation::Absent(RecordKey { name: name.clone(), kind })).collect_vec();
            }
            let is_replaced = self.ownership == Ownership::RecordSets && beside.iter().any(|new| answers(*kind, new) && (*kind == RecordType::CNAME || !new.is_proxied()));
            let kept = beside.iter().filter(|new| new.key() == old.key()).flat_map(|new| new.values()).cloned().collect::<BTreeSet<_>>();
            old.with_values(old.values() - &kept).filter(|_| !is_replaced).map(Expectation::Withdrawn).into_iter().collect()
        });
        self.records.iter().cloned().map(published).chain(withdrawn).sorted().dedup().collect()
    }

    // --- [TRANSITIONS]

    pub fn revised(self, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let attempted = iter::chain(&self.former, self.sent()).filter(|_| self.is_outstanding()).cloned().collect();
        match self.stage {
            Stage::Sent | Stage::Accepted { .. } if records == self.records => self,
            Stage::Unsent | Stage::Sent | Stage::Accepted { .. } | Stage::Served => Self { records, attempted, stage: Stage::Unsent, ..self },
        }
    }

    pub fn carried(self, zone: &Observation<Zone>) -> Self {
        if Zone::is_same(&self.zone, zone) {
            return self;
        }
        let records = self.records.iter().map(RecordSet::with_explicit_ttl).collect();
        Self { zone: zone.clone(), records, stage: Stage::Unsent, ..self.copied() }
    }

    pub(crate) fn copied(self) -> Self {
        let sent = iter::chain(&self.former, self.sent()).flat_map(|set| [set.clone(), set.with_explicit_ttl()]).collect_vec();
        let alike = sent.iter().cartesian_product(&sent).filter(|(set, other)| set.key() == other.key());
        let former = alike.filter_map(|(set, other)| set.clone().with_ttl(other.ttl()).ok()).collect::<BTreeSet<_>>();
        let attempted = former.iter().filter(|_| self.is_outstanding()).cloned().collect();
        Self { former, attempted, ..self }
    }

    fn served(self, at: Timestamp) -> Self {
        let expiring = self.sets().into_iter().filter(|old| !self.records.contains(*old)).map(|old| Cached { records: old.clone(), until: at + old.ttl().lifetime() + Duration::from_mins(1) });
        let cached = self.cached.iter().filter(|entry| entry.until > at).cloned().chain(expiring).collect();
        Self { former: self.records.clone(), attempted: BTreeSet::new(), stage: Stage::Served, cached, ..self }
    }
}

#[derive(Debug)]
pub enum Progress {
    Stage,
    Wait { after: Option<Duration>, reason: DnsError, is_blocked: bool },
    Rejected(DnsError),
    Done,
}

impl FromIterator<Self> for Progress {
    fn from_iter<Steps: IntoIterator<Item = Self>>(steps: Steps) -> Self {
        let next = steps.into_iter().min_by_key(|step| match step {
            Self::Rejected(_) => (0, None),
            Self::Stage => (1, None),
            Self::Wait { after, .. } => (2, *after),
            Self::Done => (3, None),
        });
        next.unwrap_or(Self::Done)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub fn holds(&self, publication: &Publication, row: &Observation<Record>) -> bool {
        let Publication { owner, records, .. } = self.written(publication.clone());
        let is_ours = if row.owner.is_some() { row.is_owned_by(owner) } else { row.observed.content.set().is_some_and(|set| set.is_part_of(&records)) };
        is_ours && records.iter().any(|set| *set.key() == row.observed.key)
    }

    pub(crate) fn copies(&self) -> impl Iterator<Item = &Self> { iter::chain([self], self.beside.as_deref()) }

    pub(crate) fn check_publication(&self, publication: &Publication) -> Result<(), DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::refused(&publication.zone.observed, "the publication belongs to another zone than the opened one"))?;
        publication.records.iter().filter(|_| self.beside.is_none()).try_for_each(|set| self.check_ttl(set.ttl()).map_err(DnsError::unsupported(set.key())))
    }

    pub(crate) fn written(&self, publication: Publication) -> Publication {
        if self.capabilities().ttl.automatic {
            return publication;
        }
        let explicit = |sets: BTreeSet<RecordSet>| sets.iter().map(RecordSet::with_explicit_ttl).collect::<BTreeSet<_>>();
        Publication { records: explicit(publication.records), former: explicit(publication.former), attempted: explicit(publication.attempted), ..publication }
    }

    // --- [STAGES]

    pub async fn advance(&self, publication: Publication) -> Result<(Publication, Progress), DnsError> {
        self.check_publication(&publication)?;
        let (stage, progress) = match &publication.stage {
            Stage::Served => return Ok((publication, Progress::Done)),
            Stage::Accepted { operation } => self.confirm(&publication, operation).await?,
            Stage::Unsent | Stage::Sent => match self.compared(&publication).await? {
                changes if changes.iter().all(Vec::is_empty) => (Stage::Accepted { operation: Operation::default() }, Progress::Stage),
                changes if publication.stage == Stage::Sent => self.write(&publication, &changes).await?,
                _ => (Stage::Sent, Progress::Stage),
            },
        };
        let next = Publication { stage, ..publication };
        Ok((if next.stage == Stage::Served { next.served(Timestamp::now()) } else { next }, progress))
    }

    pub async fn publish<E: From<DnsError>>(&self, mut publication: Publication, within: Duration, mut record: impl AsyncFnMut(&Publication) -> Result<(), E>) -> Result<Publication, E> {
        let (deadline, mut backoff, mut objection) = (Deadline::after(within), PollingBackoff::from(Limits::default().pauses), None);
        loop {
            let Some(advanced) = deadline.run(self.advance(publication.clone())).await else {
                let expired = || if publication.stage == Stage::Unsent { ProviderError::TimedOut.into() } else { self.unconfirmed(Vec::new(), None) };
                return Err(objection.unwrap_or_else(expired).into());
            };
            let (next, progress) = advanced?;
            if next != publication {
                record(&next).await?;
            }
            publication = next;
            match progress {
                Progress::Stage => (),
                Progress::Wait { after, reason, .. } => {
                    sleep(backoff.within(after, deadline.left()).min(deadline.left())).await;
                    objection = Some(reason);
                }
                Progress::Rejected(reason) => return Err(reason.into()),
                Progress::Done => return Ok(publication),
            }
        }
    }

    pub(crate) fn unconfirmed(&self, unproven: Vec<Propagation>, source: Option<DnsError>) -> DnsError {
        DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), unproven, source: source.map(Box::new) }
    }

    async fn write(&self, publication: &Publication, changes: &[Vec<RecordChange>]) -> Result<(Stage, Progress), DnsError> {
        let sending = iter::zip(self.copies(), changes).map(|(zone, changes)| zone.send(changes, Some(publication.owner)));
        let (operations, failures): (Vec<_>, Vec<_>) = join_all(sending).await.into_iter().partition_result();
        let Some(failure) = failures.into_iter().min_by_key(DnsError::is_rejected) else {
            return Ok((Stage::Accepted { operation: operations.into_iter().next().unwrap_or_default() }, Progress::Stage));
        };
        let is_changed = match self.compared(publication).await {
            Ok(left) => left != changes,
            Err(error) => matches!(error, DnsError::Refused { .. }),
        };
        match failure {
            _ if is_changed => Ok((Stage::Sent, Progress::Stage)),
            rejection if rejection.is_rejected() => match self.compared(&publication.clone().revised(publication.former.clone())).await {
                Ok(restoring) if restoring.iter().flatten().all(|change| change.previous.is_empty()) => Ok((Stage::Unsent, Progress::Rejected(rejection))),
                Ok(_) | Err(_) => Err(DnsError::Partial { source: Box::new(rejection) }),
            },
            failure => Err(failure),
        }
    }

    async fn confirm(&self, publication: &Publication, operation: &Operation) -> Result<(Stage, Progress), DnsError> {
        let status = OptionFuture::from(self.provider.as_ref().map(|provider| provider.status(operation))).await.transpose().map_err(ProviderError::unconfirmed)?;
        let (stage, after, reason) = match status {
            Some(zirbana_accounts::Progress::Pending { after }) => (publication.stage.clone(), after, self.unconfirmed(Vec::new(), None)),
            Some(zirbana_accounts::Progress::Failed { reason } | zirbana_accounts::Progress::Awaiting(reason)) =>
                (Stage::Sent, None, self.unconfirmed(Vec::new(), Some(DnsError::protocol("finish the change at the provider")(reason)))),
            Some(zirbana_accounts::Progress::Expired | zirbana_accounts::Progress::Finished) | None => {
                let public = self.copies().filter(|zone| zone.zone.observed.visibility != Some(Visibility::Private));
                let proofs = join_all(public.map(|zone| zone.prove(zone.written(publication.clone()).expectations()))).await;
                let Some(doubt) = proofs.into_iter().find_map(Result::err) else { return Ok((Stage::Served, Progress::Done)) };
                let reason = if matches!(doubt, DnsError::Unconfirmed { .. }) { doubt } else { self.unconfirmed(Vec::new(), Some(doubt)) };
                let is_left = match self.compared(publication).await {
                    Err(refusal @ DnsError::Refused { .. }) => return Err(refusal),
                    changes => changes.is_ok_and(|changes| !changes.iter().all(Vec::is_empty)),
                };
                (if is_left { Stage::Sent } else { publication.stage.clone() }, None, reason)
            }
        };
        Ok((stage, Progress::Wait { after, reason, is_blocked: false }))
    }

    // --- [PROOFS]

    pub async fn proofs(&self, publication: &Publication) -> Result<Vec<Propagation>, DnsError> {
        self.check_publication(publication)?;
        self.propagation(self.written(publication.clone()).expectations()).await
    }
}
