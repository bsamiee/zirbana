use core::{convert::identity, fmt, iter, mem, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Limits, Observation, Operation, PollingBackoff, ProviderError};

use crate::errors::DnsError;
use crate::propagation::{Expectation, Propagation};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Record, Visibility, Zone, ZoneClient};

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
    Unsent,
    Sent,
    Accepted { operation: Operation },
    Served,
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
    pub former: BTreeSet<RecordSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted: Option<BTreeSet<RecordSet>>,
    pub stage: Stage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached: Vec<Cached>,
}

impl Publication {
    pub fn new(zone: &ZoneClient, owner: Uuid, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let (zone, former) = (zone.zone.clone(), records.clone());
        Self { zone, owner, ownership: Ownership::RecordSets, records, former, attempted: None, stage: Stage::Served, cached: Vec::new() }
    }

    pub fn beside_others(self) -> Self { Self { ownership: Ownership::Values, ..self } }

    // --- [TRANSITIONS]

    pub fn revised(self, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let stage = match self.stage {
            current @ (Stage::Sent | Stage::Accepted { .. }) if records == self.records => current,
            Stage::Unsent | Stage::Sent | Stage::Accepted { .. } | Stage::Served => Stage::Unsent,
        };
        Self { records, stage, ..self }
    }

    pub fn carried(self, zone: &Observation<Zone>) -> Self {
        if Zone::is_same(&self.zone, zone) {
            return self;
        }
        let records = self.records.iter().map(RecordSet::with_explicit_ttl).collect();
        Self { zone: zone.clone(), records, stage: Stage::Unsent, ..self.copied() }
    }

    fn copied(self) -> Self {
        let sent = iter::chain(&self.former, self.attempted.iter().flatten()).flat_map(|set| [set.clone(), set.with_explicit_ttl()]).collect_vec();
        let alike = sent.iter().cartesian_product(&sent).filter(|(set, other)| set.key() == other.key());
        let former = alike.filter_map(|(set, other)| set.clone().with_ttl(other.ttl()).ok()).collect();
        Self { former, ..self }
    }

    fn served(self, at: Timestamp) -> Self {
        let expiring = self.sets().into_iter().filter(|old| !self.records.contains(*old)).map(|old| Cached { records: old.clone(), until: at + old.ttl().lifetime() + Duration::from_mins(1) });
        let cached = self.cached.iter().filter(|entry| entry.until > at).cloned().chain(expiring).collect();
        Self { former: self.records.clone(), attempted: None, stage: Stage::Served, cached, ..self }
    }

    // --- [QUESTIONS]

    pub fn sets(&self) -> BTreeSet<&RecordSet> { self.former.iter().chain(self.attempted.iter().flatten()).chain(&self.records).collect() }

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
            match self.ownership {
                Ownership::Values => {
                    let kept = beside.iter().filter(|new| new.key() == old.key()).flat_map(|new| new.values()).cloned().collect::<BTreeSet<_>>();
                    old.with_values(old.values() - &kept).map(Expectation::Withdrawn).into_iter().collect_vec()
                }
                Ownership::RecordSets if old.is_proxied() => {
                    let left = [RecordType::A, RecordType::AAAA].into_iter().filter(|family| !beside.iter().any(|new| new.is_proxied() || answers(*family, new)));
                    left.map(|kind| Expectation::Absent(RecordKey { name: name.clone(), kind })).collect()
                }
                Ownership::RecordSets => {
                    let is_replaced = beside.iter().any(|new| answers(*kind, new) && (*kind == RecordType::CNAME || !new.is_proxied()));
                    (!is_replaced).then(|| Expectation::Withdrawn(old.clone())).into_iter().collect()
                }
            }
        });
        self.records.iter().cloned().map(published).chain(withdrawn).sorted().dedup().collect()
    }
}

// --- [PROGRESS]

#[derive(Debug)]
pub enum Progress {
    Stage,
    Wait { after: Option<Duration>, reason: DnsError, is_blocked: bool },
    Done,
}

impl FromIterator<Self> for Progress {
    fn from_iter<Steps: IntoIterator<Item = Self>>(steps: Steps) -> Self {
        let next = steps.into_iter().min_by_key(|step| match step {
            Self::Stage => (0, None),
            Self::Wait { after, .. } => (1, *after),
            Self::Done => (2, None),
        });
        next.unwrap_or(Self::Done)
    }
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
    // --- [COPIES]

    pub(crate) fn copies(&self) -> impl Iterator<Item = &Self> { iter::chain([self], self.beside.as_deref()) }

    pub(crate) fn opened(&self, publication: Publication) -> Result<Publication, DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::refused(&publication.zone.observed, "the publication belongs to another zone than the opened one"))?;
        if self.beside.is_some() {
            return Ok(publication.copied());
        }
        publication.records.iter().try_for_each(|set| self.check_ttl(set.ttl()).map_err(DnsError::unsupported(set.key())))?;
        Ok(publication)
    }

    pub(crate) fn written(&self, publication: Publication) -> Publication {
        if self.capabilities().ttl.automatic {
            return publication;
        }
        let explicit = |sets: BTreeSet<RecordSet>| sets.iter().map(RecordSet::with_explicit_ttl).collect::<BTreeSet<_>>();
        Publication { records: explicit(publication.records), former: explicit(publication.former), attempted: publication.attempted.map(explicit), ..publication }
    }

    pub fn holds(&self, publication: &Publication, row: &Observation<Record>) -> bool {
        let Publication { owner, records, .. } = self.written(publication.clone());
        let is_ours = if row.owner.is_some() { row.is_owned_by(owner) } else { row.observed.content.set().is_some_and(|set| set.is_part_of(&records)) };
        is_ours && records.iter().any(|set| *set.key() == row.observed.key)
    }

    // --- [STAGES]

    pub async fn advance(&self, publication: Publication) -> Result<(Publication, Progress), DnsError> { self.turn(&self.opened(publication)?).await }

    pub async fn publish<E: From<DnsError>>(&self, publication: Publication, within: Duration, mut record: impl AsyncFnMut(&Publication) -> Result<(), E>) -> Result<Publication, E> {
        let (deadline, mut backoff, mut objection) = (Deadline::after(within), PollingBackoff::from(Limits::default().pauses), None);
        let mut current = self.opened(publication)?;
        let mut former = current.clone();
        loop {
            let (next, progress) = match deadline.run(self.turn(&current)).await {
                Some(Ok(advanced)) => advanced,
                Some(Err(rejection)) if rejection.is_rejected() && former.stage == Stage::Unsent && former != current => return record(&former).await.and(Err(rejection.into())),
                Some(Err(failure)) => return Err(failure.into()),
                None => {
                    let expired = || if current.stage == Stage::Unsent { ProviderError::TimedOut.into() } else { self.unconfirmed(Vec::new(), None) };
                    return Err(objection.unwrap_or_else(expired).into());
                }
            };
            if next != current {
                record(&next).await?;
                former = mem::replace(&mut current, next);
            }
            match progress {
                Progress::Stage => (),
                Progress::Wait { after, reason, .. } => {
                    sleep(backoff.within(after, deadline.left()).min(deadline.left())).await;
                    objection = Some(reason);
                }
                Progress::Done => return Ok(current),
            }
        }
    }

    async fn turn(&self, current: &Publication) -> Result<(Publication, Progress), DnsError> {
        let (stage, progress) = match &current.stage {
            Stage::Unsent | Stage::Sent => (self.write_copies(current).await?, Progress::Stage),
            Stage::Accepted { operation } => self.confirm(current, operation).await?,
            Stage::Served => (Stage::Served, Progress::Done),
        };
        if stage == Stage::Served {
            return Ok((current.clone().served(Timestamp::now()), progress));
        }
        let attempted = iter::chain(current.attempted.iter().flatten(), &current.records).cloned().collect();
        Ok((Publication { attempted: Some(attempted), stage, ..current.clone() }, progress))
    }

    async fn write_copies(&self, publication: &Publication) -> Result<Stage, DnsError> {
        let (taken, failures): (Vec<_>, Vec<_>) = join_all(self.copies().map(|zone| zone.write(publication))).await.into_iter().partition_result();
        match failures.into_iter().min_by_key(DnsError::is_rejected) {
            None => Ok(taken.into_iter().reduce(|own, other| own.filter(|_| other.is_some())).flatten().map_or(Stage::Sent, |operation| Stage::Accepted { operation })),
            Some(failure) if publication.stage == Stage::Sent && taken.iter().any(Option::is_some) => Err(DnsError::Partial { completed: Vec::new(), source: Box::new(failure) }),
            Some(failure) => Err(failure),
        }
    }

    async fn confirm(&self, publication: &Publication, operation: &Operation) -> Result<(Stage, Progress), DnsError> {
        let waiting = |stage, after, reason| Ok((stage, Progress::Wait { after, reason, is_blocked: false }));
        let status = match &self.provider {
            Some(provider) => provider.status(operation).await.map_err(ProviderError::unconfirmed)?,
            None => zirbana_accounts::Progress::Finished,
        };
        match status {
            zirbana_accounts::Progress::Pending { after } => return waiting(publication.stage.clone(), after, self.unconfirmed(Vec::new(), None)),
            zirbana_accounts::Progress::Failed { reason } | zirbana_accounts::Progress::Awaiting(reason) =>
                return waiting(Stage::Sent, None, self.unconfirmed(Vec::new(), Some(DnsError::protocol("finish the change at the provider")(reason)))),
            zirbana_accounts::Progress::Ending | zirbana_accounts::Progress::Expired | zirbana_accounts::Progress::Finished => (),
        }
        let doubts = join_all(self.copies().map(|zone| zone.doubt(publication))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        match doubts.into_iter().flatten().reduce(|(is_left, reason), (other, _)| (is_left || other, reason)) {
            None => Ok((Stage::Served, Progress::Done)),
            Some((is_left, reason)) => waiting(if is_left { Stage::Sent } else { publication.stage.clone() }, None, reason),
        }
    }

    async fn doubt(&self, publication: &Publication) -> Result<Option<(bool, DnsError)>, DnsError> {
        let unproven = match self.zone.observed.visibility {
            Some(Visibility::Private) => return Ok(None),
            Some(Visibility::Public) | None => self.unproven(self.written(publication.clone()).expectations()).await,
        };
        let reason = match unproven {
            Ok(unproven) if unproven.is_empty() => return Ok(None),
            Ok(unproven) => self.unconfirmed(unproven, None),
            Err(error) => self.unconfirmed(Vec::new(), Some(error)),
        };
        match self.compared(publication).await {
            Err(refusal @ DnsError::Refused { .. }) => Err(refusal),
            changes => Ok(Some((changes.is_ok_and(|changes| !changes.is_empty()), reason))),
        }
    }

    pub(crate) fn unconfirmed(&self, unproven: Vec<Propagation>, source: Option<DnsError>) -> DnsError {
        DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), unproven, source: source.map(Box::new) }
    }

    // --- [CONVERGENCE]

    pub async fn convergence(&self, publication: &Publication) -> Result<Convergence, DnsError> {
        let publication = self.written(self.opened(publication.clone())?);
        let propagation = self.propagation(publication.expectations()).await?;
        Ok(Convergence { propagation, cached: publication.served(Timestamp::now()).former_answers().cloned().collect() })
    }

    pub async fn is_current(&self, publication: &Publication) -> Result<bool, DnsError> {
        let publication = &self.opened(publication.clone())?;
        let copies = self.copies().map(async |zone| match zone.provider {
            Some(_) => zone.compared(publication).await.map(|changes| changes.is_empty()),
            None => zone.unproven(publication.expectations()).await.map(|unproven| unproven.is_empty()),
        });
        join_all(copies).await.into_iter().process_results(|mut copies| copies.all(identity))
    }
}
