use core::{convert::identity, fmt, iter, mem, time::Duration};
use std::collections::BTreeSet;

use futures::future::{join, join_all};
use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, time::sleep};
use uuid::Uuid;
use zirbana_accounts::{Deadline, Limits, Observation, Operation, PollingBackoff, ProviderError};

use crate::capabilities::Capabilities;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<Box<Self>>,
}

impl Publication {
    pub fn new(zone: Observation<Zone>, owner: Uuid, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let former = records.clone();
        Self { zone, owner, ownership: Ownership::RecordSets, records, former, attempted: None, stage: Stage::Served, cached: Vec::new(), mirror: None }
    }

    pub fn beside_others(self) -> Self { Self { ownership: Ownership::Values, ..self } }

    // --- [TRANSITIONS]

    pub fn revised(self, records: impl IntoIterator<Item = RecordSet>) -> Self {
        let records = records.into_iter().collect::<BTreeSet<_>>();
        let mirror = self.mirror.map(|mirror| Box::new(mirror.revised(records.iter().cloned())));
        let (attempted, stage) = match self.stage {
            Stage::Unsent | Stage::Served => (self.attempted, Stage::Unsent),
            current @ (Stage::Sent | Stage::Accepted { .. }) if records == self.records => (self.attempted, current),
            Stage::Sent | Stage::Accepted { .. } => (Some(self.attempted.into_iter().flatten().chain(self.records).collect()), Stage::Unsent),
        };
        Self { records, attempted, stage, mirror, ..self }
    }

    fn copied(&self, zone: &Observation<Zone>) -> Self { Self { zone: zone.clone(), former: BTreeSet::new(), attempted: None, stage: Stage::Unsent, mirror: None, ..self.clone() } }

    fn mirroring(&self, other: &Self, capabilities: &Capabilities) -> Self {
        let records = self.records.iter().map(|set| capabilities.writable(set)).collect();
        let accepted = other.records.iter().filter(|_| matches!(other.stage, Stage::Accepted { .. }));
        let confirmed = iter::chain(&other.former, accepted).filter(|_| self.stage != Stage::Served).map(|set| capabilities.writable(set));
        Self { records, former: self.former.iter().cloned().chain(confirmed).collect(), mirror: None, ..self.clone() }
    }

    fn served(self, at: Timestamp) -> Self {
        let expiring = self.earlier().filter(|old| !self.records.contains(*old)).map(|old| Cached { records: old.clone(), until: at + old.ttl().lifetime() + Duration::from_mins(1) });
        let cached = self.cached.iter().filter(|entry| entry.until > at).cloned().chain(expiring).collect();
        Self { former: self.records.clone(), attempted: None, stage: Stage::Served, cached, ..self }
    }

    // --- [QUESTIONS]

    pub fn holds(&self, row: &Observation<Record>) -> bool {
        let is_ours = match &row.owner {
            Some(_) => row.is_owned_by(self.owner),
            None => row.observed.content.set().is_some_and(|set| set.is_part_of(&self.records)),
        };
        is_ours && self.records.iter().any(|set| *set.key() == row.observed.key)
    }

    pub fn copies(&self) -> impl Iterator<Item = &Self> { iter::successors(Some(self), |copy| copy.mirror.as_deref()) }

    pub fn earlier(&self) -> impl Iterator<Item = &RecordSet> { iter::chain(&self.former, self.attempted.iter().flatten().filter(|set| !self.former.contains(*set))) }

    pub fn former_answers(&self) -> impl Iterator<Item = &Cached> {
        self.cached.iter().filter(|Cached { records: old, .. }| {
            !self.records.iter().any(|new| match (old.is_proxied(), new.is_proxied()) {
                (true, true) => new.key().name == old.key().name,
                (false, false) => new.key() == old.key() && old.values().is_subset(new.values()),
                (true, false) | (false, true) => false,
            })
        })
    }

    pub fn cached_until(&self) -> Option<Timestamp> { self.copies().flat_map(Self::former_answers).map(|entry| entry.until).max() }

    fn expectations(&self) -> Vec<Expectation> {
        match self.ownership {
            Ownership::RecordSets => iter::chain(self.records.iter().cloned().map(Expectation::Published), self.withdrawn_sets()).collect(),
            Ownership::Values => iter::chain(self.records.iter().cloned().map(Expectation::Included), self.withdrawn_values()).collect(),
        }
    }

    fn withdrawn_values(&self) -> impl Iterator<Item = Expectation> {
        self.earlier().filter_map(|old| {
            let kept = self.records.iter().filter(|new| new.key() == old.key()).flat_map(RecordSet::values).cloned().collect::<BTreeSet<_>>();
            old.with_values(old.values() - &kept).map(Expectation::Withdrawn)
        })
    }

    fn withdrawn_sets(&self) -> impl Iterator<Item = Expectation> {
        let (proxied, direct): (Vec<_>, Vec<_>) = self.earlier().partition(|old| old.is_proxied());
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

    fn waiting(self, stage: Stage, after: Option<Duration>, unproven: Vec<Propagation>, source: Option<DnsError>) -> (Self, Progress) {
        let reason = self.unconfirmed(unproven, source);
        (Self { stage, ..self }, Progress::Wait { after, reason, is_blocked: false })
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

    pub(crate) fn own<'copy>(&self, publication: &'copy Publication) -> Result<&'copy Publication, DnsError> {
        let own = publication.copies().find(|copy| self.is(&copy.zone));
        own.ok_or_else(|| DnsError::refused(&publication.zone.observed, "the publication belongs to another zone than the opened one"))
    }

    pub(crate) fn aligned(&self, publication: &Publication) -> Result<Publication, DnsError> {
        let Some(other) = self.mirror.as_deref() else { return Ok(Publication { zone: self.zone.clone(), mirror: None, ..self.own(publication)?.clone() }) };
        let (own, mirror) = match (self.own(publication), other.own(publication)) {
            (Ok(own), Ok(mirror)) => (own.clone(), mirror.clone()),
            (Ok(own), Err(_)) => (own.clone(), own.copied(&other.zone)),
            (Err(_), Ok(mirror)) => (mirror.copied(&self.zone), mirror.clone()),
            (Err(refusal), Err(_)) => return Err(refusal),
        };
        let (own, mirror) = (own.mirroring(&mirror, &self.capabilities()), mirror.mirroring(&own, &other.capabilities()));
        Ok(Publication { zone: self.zone.clone(), mirror: Some(Box::new(mirror)), ..own })
    }

    pub fn carried(&self, publication: Publication) -> Publication {
        if iter::chain([self], self.mirror.as_deref()).any(|zone| zone.own(&publication).is_ok()) {
            return publication;
        }
        let copy = Publication { attempted: publication.attempted.clone(), ..publication.copied(&self.zone) };
        copy.mirroring(&publication, &self.capabilities())
    }

    // --- [STAGES]

    pub async fn advance(&self, publication: Publication) -> Result<(Publication, Progress), DnsError> {
        let mut own = self.aligned(&publication)?;
        let Some((zone, mirror)) = self.mirror.as_deref().zip(own.mirror.take()) else { return self.step(own).await };
        let got_on = |former: &Publication, next: &Publication| former.stage != Stage::Unsent && former.stage != next.stage;
        let unfinished = |progress| if matches!(progress, Progress::Done) { Progress::Stage } else { progress };
        let (own, mirror, progress) = match join(self.step(own.clone()), zone.step((*mirror).clone())).await {
            (Ok((own, progress)), Ok((mirror, other))) => (own, mirror, [progress, other].into_iter().collect()),
            (Ok((next, progress)), Err(_)) if got_on(&own, &next) => (next, *mirror, unfinished(progress)),
            (Err(_), Ok((next, progress))) if got_on(&mirror, &next) => (own, next, unfinished(progress)),
            (Err(failure), _) | (_, Err(failure)) => return Err(failure),
        };
        Ok((Publication { mirror: Some(Box::new(mirror)), ..own }, progress))
    }

    pub async fn publish<E: From<DnsError>>(&self, publication: Publication, within: Duration, record: impl AsyncFnMut(&Publication) -> Result<(), E>) -> Result<Publication, E> {
        let (deadline, mut own) = (Deadline::after(within), self.aligned(&publication)?);
        let Some((zone, mirror)) = self.mirror.as_deref().zip(own.mirror.take()) else { return self.follow(own, deadline, record).await };
        let stored = Mutex::new((Publication { mirror: Some(mirror.clone()), ..own.clone() }, record));
        let store = async |copy: &Publication| {
            let mut stored = stored.lock().await;
            let (publication, record) = &mut *stored;
            let (next, mirror) = if self.is(&copy.zone) { (copy.clone(), publication.mirror.take()) } else { (publication.clone(), Some(Box::new(copy.clone()))) };
            *publication = Publication { mirror, ..next };
            record(publication).await
        };
        let (own, mirror) = join(self.follow(own, deadline, &store), zone.follow(*mirror, deadline, &store)).await;
        Ok(Publication { mirror: Some(Box::new(mirror?)), ..own? })
    }

    async fn follow<E: From<DnsError>>(&self, first: Publication, deadline: Deadline, mut record: impl AsyncFnMut(&Publication) -> Result<(), E>) -> Result<Publication, E> {
        let (mut backoff, mut current, mut unsent, mut objection) = (PollingBackoff::from(Limits::default().pauses), first, None, None);
        loop {
            let (next, progress) = match deadline.run(self.step(current.clone())).await {
                Some(Ok(advanced)) => advanced,
                Some(Err(rejection))
                    if rejection.is_rejected()
                        && let Some(former) = &unsent =>
                    return record(former).await.and(Err(rejection.into())),
                Some(Err(failure)) => return Err(failure.into()),
                None => {
                    let expired = || if matches!(current.stage, Stage::Sent | Stage::Accepted { .. }) { current.unconfirmed(Vec::new(), None) } else { ProviderError::TimedOut.into() };
                    return Err(objection.unwrap_or_else(expired).into());
                }
            };
            if next != current || matches!(progress, Progress::Done) {
                record(&next).await?;
            }
            let former = mem::replace(&mut current, next);
            unsent = unsent.or(Some(former).filter(|former| former.stage == Stage::Unsent)).filter(|_| current.stage == Stage::Sent);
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

    async fn step(&self, current: Publication) -> Result<(Publication, Progress), DnsError> {
        let operation = match &current.stage {
            Stage::Unsent | Stage::Sent => {
                let changes = self.changes(&current).await?;
                let written = match current.stage {
                    _ if changes.is_empty() => Some(Operation::default()),
                    Stage::Sent => self.write(&current, &changes).await?,
                    Stage::Unsent | Stage::Accepted { .. } | Stage::Served => None,
                };
                return Ok((Publication { stage: written.map_or(Stage::Sent, |operation| Stage::Accepted { operation }), ..current }, Progress::Stage));
            }
            Stage::Accepted { operation } => operation,
            Stage::Served => return Ok((current, Progress::Done)),
        };
        let status = match &self.provider {
            Some(provider) => provider.status(operation).await.map_err(ProviderError::unconfirmed)?,
            None => zirbana_accounts::Progress::Finished,
        };
        match status {
            zirbana_accounts::Progress::Pending { after } => {
                let stage = current.stage.clone();
                Ok(current.waiting(stage, after, Vec::new(), None))
            }
            zirbana_accounts::Progress::Failed { reason } | zirbana_accounts::Progress::Awaiting(reason) =>
                Ok(current.waiting(Stage::Sent, None, Vec::new(), Some(DnsError::protocol("finish the change at the provider")(reason)))),
            zirbana_accounts::Progress::Ending | zirbana_accounts::Progress::Expired | zirbana_accounts::Progress::Finished => self.prove(current).await,
        }
    }

    async fn prove(&self, publication: Publication) -> Result<(Publication, Progress), DnsError> {
        let proofs = match self.zone.observed.visibility {
            Some(Visibility::Private) => Ok(Vec::new()),
            Some(Visibility::Public) | None => self.propagation(publication.expectations()).await,
        };
        let (unproven, source) = match proofs.map(|proofs| proofs.into_iter().filter(|proof| !proof.is_proven()).collect_vec()) {
            Ok(unproven) if unproven.is_empty() => return Ok((publication.served(Timestamp::now()), Progress::Done)),
            Ok(unproven) => (unproven, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let stage = match self.changes(&publication).await {
            Ok(changes) if !changes.is_empty() => Stage::Sent,
            Err(refusal @ DnsError::Refused { .. }) => return Err(refusal),
            Ok(_) | Err(_) => publication.stage.clone(),
        };
        Ok(publication.waiting(stage, None, unproven, source))
    }

    // --- [CONVERGENCE]

    pub async fn convergence(&self, publication: &Publication) -> Result<Convergence, DnsError> {
        let publication = self.own(publication)?;
        let propagation = self.propagation(publication.expectations()).await?;
        Ok(Convergence { propagation, cached: publication.clone().served(Timestamp::now()).former_answers().cloned().collect() })
    }

    pub async fn is_current(&self, publication: &Publication) -> Result<bool, DnsError> {
        let publication = &self.aligned(publication)?;
        let copies = iter::chain([self], self.mirror.as_deref()).map(async |zone| match zone.provider {
            Some(_) => zone.changes(publication).await.map(|changes| changes.is_empty()),
            None => zone.convergence(publication).await.map(|convergence| convergence.propagation.iter().all(Propagation::is_proven)),
        });
        join_all(copies).await.into_iter().process_results(|mut copies| copies.all(identity))
    }
}
