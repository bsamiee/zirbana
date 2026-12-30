use core::{convert::identity, iter, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io::ErrorKind, sync::Arc};

use futures::future::{join, join3};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Refusal};

use crate::capabilities::Capabilities;
use crate::challenges::ChallengeLocation;
use crate::changes::in_write_order;
use crate::delegation::{Delegation, Share};
use crate::errors::DnsError;
use crate::name_servers::{Servers, resolver};
use crate::propagation::Expectation;
use crate::publications::{self, Publication};
use crate::records::{RecordChange, RecordKey, RecordSet};
use crate::zones::{Record, SIGNED, Zone, ZoneClient, ZoneProvider};

// --- [VALUES] --------------------------------------------------------------------------

const SHADOWED: &str = "the name servers of its parent zone hold the source too and answer from it, whatever the parent zone delegates. Delete the source once the parent zone names the destination";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COPIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copies<T> {
    pub source: T,
    pub destination: T,
}

impl<T> Copies<T> {
    #[must_use]
    pub const fn each_ref(&self) -> Copies<&T> { Copies { source: &self.source, destination: &self.destination } }

    #[must_use]
    pub fn map<U>(self, mut change: impl FnMut(T) -> U) -> Copies<U> { Copies { source: change(self.source), destination: change(self.destination) } }

    fn swapped(self) -> Self { Self { source: self.destination, destination: self.source } }
}

impl<T, E> Copies<Result<T, E>> {
    pub fn transpose(self) -> Result<Copies<T>, E> { Ok(Copies { source: self.source?, destination: self.destination? }) }
}

// --- [SIGNATURES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DelegationSigner {
    #[default]
    Absent,
    Present {
        ttl: u32,
    },
    Expiring {
        until: Timestamp,
    },
}

impl DelegationSigner {
    fn observe(self, delegation: &Delegation, now: Timestamp) -> Result<Self, DnsError> {
        let Delegation { apex, ds_ttl, .. } = delegation;
        let ttl = ds_ttl.as_ref().map_err(|reason| DnsError::protocol(format_args!("read whether a DS record signs {apex}"))(reason.clone()))?;
        Ok(match (self, *ttl) {
            (_, Some(ttl)) => Self::Present { ttl },
            (Self::Present { ttl }, None) => Self::Expiring { until: now + Duration::from_secs(ttl.into()) },
            (Self::Expiring { until }, None) if until > now => self,
            (Self::Absent | Self::Expiring { .. }, None) => Self::Absent,
        })
    }

    fn obstacle(self, Delegation { apex, parent, .. }: &Delegation, is_signed: bool) -> Option<DnsError> {
        match self {
            Self::Present { ttl } => Some(DnsError::refused(format_args!("{apex} with a DS record in {parent} (TTL {ttl})"), SIGNED)),
            Self::Expiring { until } => Some(DnsError::Held { zone: apex.to_string(), kind: RecordType::DS, until }),
            Self::Absent => is_signed.then(|| DnsError::refused(apex, SIGNED)),
        }
    }
}

// --- [MOVES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Stage {
    Staging,
    Delegating { lifetime: Duration },
    Draining { lifetime: Duration, until: Option<Timestamp> },
    Left,
}

impl Stage {
    fn directed<T>(self, copies: Copies<T>) -> Copies<T> {
        match self {
            Self::Staging | Self::Delegating { .. } => copies,
            Self::Draining { .. } | Self::Left => copies.swapped(),
        }
    }

    const fn lifetime(self) -> Duration {
        match self {
            Self::Delegating { lifetime } | Self::Draining { lifetime, .. } => lifetime,
            Self::Staging | Self::Left => Duration::ZERO,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Move {
    pub zones: Copies<Observation<Zone>>,
    pub accounts: Copies<Option<String>>,
    pub was_delegated: bool,
    pub signer: DelegationSigner,
    pub records: BTreeSet<RecordSet>,
    pub changes: Copies<Vec<RecordChange>>,
    pub stage: Stage,
}

impl Move {
    pub async fn new(source: &ZoneClient, destination: &ZoneClient) -> Result<Self, DnsError> {
        let zones = Copies { source, destination };
        let Copies { source: former, destination: next } = zones.map(|copy| &copy.zone.observed);
        next.serves(&former.domain).ok_or_else(|| DnsError::refused(next, "the copy to move to serves another domain"))?;
        zones.map(ZoneClient::managed).transpose()?;
        let reason = "both copies have a name server in common, so its parent zone cannot tell them apart";
        former.servers()?.is_disjoint(&next.servers()?).ok_or_else(|| DnsError::refused(&former.domain, reason))?;
        let (former_account, next_account) = join(source.account(), destination.account()).await;
        Ok(Self {
            zones: zones.map(|copy| copy.zone.clone()),
            accounts: Copies { source: former_account?, destination: next_account? },
            was_delegated: false,
            signer: DelegationSigner::Absent,
            records: BTreeSet::new(),
            changes: Copies::default(),
            stage: Stage::Staging,
        })
    }

    fn domain(&self) -> &str { &self.zones.source.observed.domain }

    async fn compare(&self, zones: Copies<&ZoneClient>) -> Result<Comparison, DnsError> {
        let stage = self.stage;
        let Copies { source: leading, destination: following } = stage.directed(zones);
        let (origin, target) = join(leading.contents(), following.contents()).await;
        let rows = Copies { source: origin?, destination: target? }.map(|rows| rows.into_iter().into_group_map_by(|row| row.observed.key.clone()).into_iter().collect::<BTreeMap<_, _>>());
        let agreed = self.records.iter().map(|set| (set.key(), set)).collect::<BTreeMap<_, _>>();
        let is_emptied = rows.source.is_empty() && !agreed.is_empty();
        let open = stage.directed(self.changes.each_ref()).destination.iter().map(|change| (&change.key, change)).collect::<BTreeMap<_, _>>();
        let keys = iter::chain(rows.source.keys(), rows.destination.keys()).chain(agreed.keys().copied()).collect::<BTreeSet<_>>();
        let (equal, different): (Vec<_>, BTreeMap<_, _>) = keys.into_iter().partition_map(|key| {
            let rows = rows.each_ref().map(|copy| copy.get(key).map_or_default(Vec::as_slice));
            let difference = Difference::find(stage, key, rows, agreed.get(key).copied(), open.get(key).copied());
            difference.map_right(|difference| (key, if is_emptied { difference.without_deletion(stage) } else { difference }))
        });
        let records = equal.into_iter().flatten().chain(different.keys().filter_map(|key| agreed.get(key).copied().cloned())).collect();
        let unsettled = open.into_iter().filter(|(key, _)| different.contains_key(key)).collect_vec();
        let blocked = different.iter().filter(|(_, difference)| !matches!(difference, Difference::Due(_))).map(|(key, _)| &key.name).collect::<BTreeSet<_>>();
        let (due, obstacles): (Vec<_>, Vec<_>) = different.into_values().partition_map(|difference| match difference {
            Difference::Due(change) => Either::Left(change),
            Difference::Refused(refusal) => Either::Right(Either::Left(refusal)),
            Difference::Diverged(divergence) => Either::Right(Either::Right(divergence)),
        });
        let (refused, diverged): (Vec<_>, Vec<_>) = obstacles.into_iter().partition_map(identity);

        let due = due.into_iter().filter(|change| !blocked.contains(&change.key.name)).collect_vec();
        let replaced = |changes: &[RecordChange]| changes.iter().filter_map(|change| rows.destination.get(&change.key)).flatten().cloned().collect_vec();
        let refusals = following.refusals(&due.iter().filter_map(|change| change.desired.clone()).collect_vec(), &replaced(&due)).await?;
        let refused_names = refusals.iter().map(|refusal| if let DnsError::Unsupported { key, .. } = refusal { Some(&key.name) } else { None }).collect::<Option<BTreeSet<_>>>();
        let due = due.into_iter().filter(|change| refused_names.as_ref().is_some_and(|names| !names.contains(&change.key.name))).collect_vec();
        let changes = unsettled.into_iter().chain(due.iter().map(|change| (&change.key, change))).collect::<BTreeMap<_, _>>().into_values().cloned().collect();
        let changes = stage.directed(Copies { source: Vec::new(), destination: changes });
        Ok(Comparison { record: Self { records, changes, ..self.clone() }, due: in_write_order(&due), refused: refused.into_iter().chain(refusals).collect(), diverged, rows: replaced(&due) })
    }
}

// --- [COMPARISONS]

#[derive(Debug)]
pub struct Comparison {
    pub record: Move,
    pub due: Vec<RecordChange>,
    pub refused: Vec<DnsError>,
    pub diverged: Vec<DnsError>,
    rows: Vec<Observation<Record>>,
}

impl Comparison {
    async fn of_destination(record: &Move, destination: &ZoneClient) -> Result<Self, DnsError> {
        let rows = destination.contents().await?.into_iter().into_group_map_by(|row| row.observed.key.clone());
        let records = Some(rows.values().filter_map(|rows| whole(rows).ok().flatten()).collect::<BTreeSet<_>>()).filter(|records| !records.is_empty());
        let record = Move { records: records.unwrap_or_else(|| record.records.clone()), changes: Copies::default(), ..record.clone() };
        Ok(Self { record, due: Vec::new(), refused: Vec::new(), diverged: Vec::new(), rows: Vec::new() })
    }

    fn with_refusal(self, refusal: DnsError) -> Self { Self { due: Vec::new(), refused: self.refused.into_iter().chain([refusal]).collect(), ..self } }

    fn without_deletions(self) -> Self {
        let deleted = self.due.iter().filter(|change| change.desired.is_none()).map(|change| change.key.name.clone()).collect::<BTreeSet<_>>();
        let rows = self.rows.into_iter().filter(|row| !deleted.contains(&row.observed.key.name)).collect();
        Self { due: self.due.into_iter().filter(|change| !deleted.contains(&change.key.name)).collect(), rows, ..self }
    }
}

enum Difference {
    Due(RecordChange),
    Refused(DnsError),
    Diverged(DnsError),
}

impl Difference {
    fn find(stage: Stage, key: &RecordKey, rows: Copies<&[Observation<Record>]>, agreed: Option<&RecordSet>, open: Option<&RecordChange>) -> Either<Option<RecordSet>, Self> {
        let Copies { source: origin, destination: target } = rows;
        let is_own = open.is_some_and(|change| target.iter().all(|row| row.observed.content.set().is_some_and(|set| set.is_part_of(iter::chain(&change.previous, &change.desired)))));
        match (whole(origin), whole(target)) {
            (Ok(leading), Ok(following)) if leading == following => Either::Left(leading),
            (Ok(desired), Ok(following)) if is_own || following.as_ref() == agreed => {
                let earlier = open.into_iter().flat_map(|change| iter::chain(&change.previous, &change.desired));
                let current = target.iter().filter_map(|row| row.observed.content.set());
                let previous = earlier.chain(current).filter(|set| !set.is_part_of(&desired)).sorted().dedup().cloned().collect();
                Either::Right(Self::Due(RecordChange { key: key.clone(), previous, desired }))
            }
            (Err(refusal), Ok(following)) if is_own || following.as_ref() == agreed => Either::Right(Self::Refused(refusal)),
            (Ok(leading), Ok(following)) => Either::Right(Self::diverged(stage, key, leading, following)),
            (_, Err(unreadable)) | (Err(unreadable), Ok(_)) => Either::Right(Self::Diverged(unreadable)),
        }
    }

    fn without_deletion(self, stage: Stage) -> Self {
        match self {
            Self::Due(RecordChange { key, previous, desired: None }) => Self::diverged(stage, &key, None, RecordSet::unified(&previous)),
            kept @ (Self::Due(_) | Self::Refused(_) | Self::Diverged(_)) => kept,
        }
    }

    fn diverged(stage: Stage, key: &RecordKey, leading: Option<RecordSet>, following: Option<RecordSet>) -> Self {
        let copies = stage.directed(Copies { source: leading, destination: following });
        Self::Diverged(DnsError::Diverged { key: key.clone(), copies: Box::new(copies) })
    }
}

// --- [DELEGATIONS]

struct Observed {
    source: Option<ZoneClient>,
    destination: ZoneClient,
    delegation: Delegation,
    shares: Copies<Result<Share, DnsError>>,
}

struct Redelegation<'parent> {
    parent: &'parent ZoneClient,
    change: RecordChange,
    rows: Vec<Observation<Record>>,
}

impl Redelegation<'_> {
    async fn apply(self) -> Result<(), DnsError> { self.parent.managed()?.change(&self.parent.zone, &[self.change], &self.rows, None).await.map(drop) }
}

// --- [PROGRESS]

#[derive(Debug)]
pub enum Progress {
    Stage(Move),
    Wait { record: Move, after: Duration, reason: DnsError, is_blocked: bool },
    Left(Move),
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct MoveClient {
    accounts: Copies<Arc<dyn ZoneProvider>>,
    parent: Option<ZoneClient>,
    resolver: TokioResolver,
    interval: Duration,
}

impl MoveClient {
    pub fn new(accounts: Copies<Arc<dyn ZoneProvider>>, parent: Option<ZoneClient>) -> Result<Self, DnsError> { Ok(Self { accounts, parent, resolver: resolver()?, interval: Duration::from_mins(1) }) }

    #[must_use]
    pub fn with_resolver(self, resolver: TokioResolver) -> Self { Self { resolver, ..self } }

    #[must_use]
    pub fn with_interval(self, interval: Duration) -> Self { Self { interval, ..self } }

    #[must_use]
    pub fn reversed(self) -> Self { Self { accounts: self.accounts.swapped(), ..self } }

    fn zone_client(&self, provider: &Arc<dyn ZoneProvider>, zone: Observation<Zone>) -> ZoneClient {
        ZoneClient { zone, provider: Some(Arc::clone(provider)), servers: Servers::Listed, resolver: self.resolver.clone() }
    }

    fn zone_clients(&self, Copies { source, destination }: Copies<&Observation<Zone>>) -> Copies<ZoneClient> {
        Copies { source: self.zone_client(&self.accounts.source, source.clone()), destination: self.zone_client(&self.accounts.destination, destination.clone()) }
    }

    // --- [STAGES]

    pub async fn advance(&self, record: &Move) -> Result<Progress, DnsError> {
        match record.stage {
            Stage::Staging => self.fill(record).await,
            Stage::Delegating { lifetime } => self.delegate(record, lifetime).await,
            Stage::Draining { lifetime, until } => self.drain(record, lifetime, until).await,
            Stage::Left => Ok(Progress::Left(record.clone())),
        }
    }

    async fn fill(&self, record: &Move) -> Result<Progress, DnsError> {
        let observed = self.observe(record).await?;
        let source = observed.source.as_ref().ok_or_else(|| absent(&*self.accounts.source, &record.zones.source))?;
        let signer = match record.signer.observe(&observed.delegation, Timestamp::now()) {
            Ok(signer) => signer,
            Err(reason) => return Ok(self.wait(Some(source), record.clone(), reason, false)),
        };
        let current = Move { signer, ..record.clone() };
        let (capacity, comparison) = join(source.capacity(), self.difference(&current, &observed)).await;
        let (capacity, comparison) = (capacity?, comparison?);
        let signature = signer.obstacle(&observed.delegation, capacity.is_signed);
        let has_obstacles = signature.is_some() || !comparison.refused.is_empty() || !comparison.diverged.is_empty();
        if has_obstacles && matches!(observed.shares.destination, Ok(Share::None)) {
            let obstacles = signature.into_iter().chain(comparison.refused).chain(comparison.diverged).collect();
            return Ok(self.halt(Some(source), current, obstacles));
        }
        let Comparison { record, refused, diverged, .. } = match self.follow(record, &observed, comparison).await? {
            ControlFlow::Continue(comparison) => comparison,
            ControlFlow::Break(progress) => return Ok(progress),
        };
        let obstacles = signature.into_iter().chain(refused).chain(diverged).collect_vec();
        if !obstacles.is_empty() {
            return Ok(self.halt(Some(source), record, obstacles));
        }
        if let Some(reason) = unproven(&observed.destination, &record).await? {
            return Ok(self.wait(Some(source), record, reason, false));
        }
        match lifetime(&observed.delegation, matches!(observed.shares.source, Ok(Share::Whole)), Some(source)).await {
            Ok(lifetime) => Ok(Progress::Stage(Move { stage: Stage::Delegating { lifetime }, ..record })),
            Err(reason @ DnsError::Protocol { .. }) => Ok(self.wait(Some(source), record, reason, false)),
            Err(failure) => Err(failure),
        }
    }

    async fn delegate(&self, record: &Move, former: Duration) -> Result<Progress, DnsError> {
        let observed = self.observe(record).await?;
        let comparison = self.difference(record, &observed).await?;
        let Comparison { record: current, refused, diverged, .. } = match self.follow(record, &observed, comparison).await? {
            ControlFlow::Continue(comparison) => comparison,
            ControlFlow::Break(progress) => return Ok(progress),
        };
        let Observed { source, destination, delegation, shares } = observed;
        let source = source.as_ref();
        match shares.destination {
            Ok(Share::None) => (),
            Ok(Share::Part | Share::Whole) => return Ok(Progress::Stage(Move { stage: Stage::Draining { lifetime: former, until: None }, ..current })),
            Err(reason) => return Ok(self.wait(source, current, reason, false)),
        }
        let signer = match record.signer.observe(&delegation, Timestamp::now()) {
            Ok(signer) => signer,
            Err(reason) => return Ok(self.wait(source, current, reason, false)),
        };
        let lifetime = lifetime(&delegation, matches!(shares.source, Ok(Share::Whole)), source).await.map_or(former, |present| present.max(former));
        let current = Move { signer, stage: Stage::Delegating { lifetime }, ..current };
        let obstacles = signer.obstacle(&delegation, false).into_iter().chain(refused).chain(diverged).collect_vec();
        if !obstacles.is_empty() {
            return Ok(self.halt(source, current, obstacles));
        }
        match self.redelegation(record, &delegation.parent).await {
            Ok(None) => Ok(self.undelegated(source, current, delegation, false)),
            Ok(Some(redelegation)) => match unproven(&destination, &current).await? {
                Some(reason) => Ok(self.wait(source, current, reason, false)),
                None => redelegation.apply().await.map(|()| self.undelegated(source, current, delegation, false)),
            },
            Err(reason @ DnsError::Refused { .. }) => Ok(self.wait(source, current, reason, true)),
            Err(failure) => Err(failure),
        }
    }

    async fn drain(&self, record: &Move, lifetime: Duration, until: Option<Timestamp>) -> Result<Progress, DnsError> {
        let observed = self.observe(record).await?;
        let now = Timestamp::now();
        let (is_referred, refusal) = match self.redelegation(record, &observed.delegation.parent).await {
            Ok(None) => (true, None),
            Ok(Some(redelegation)) => redelegation.apply().await.map(|()| (false, None))?,
            Err(reason @ DnsError::Refused { .. }) => (false, Some(reason)),
            Err(failure) => return Err(failure),
        };
        let expiry = match (until, &observed.shares.source, &observed.shares.destination) {
            _ if !is_referred => None,
            (None, Ok(Share::None) | Err(_), Ok(Share::Whole)) => Some(now + lifetime),
            (Some(_), Ok(Share::Part | Share::Whole), _) | (Some(_), _, Ok(Share::None)) => None,
            (until, ..) => until,
        };
        if expiry != until {
            return Ok(Progress::Stage(Move { stage: Stage::Draining { lifetime, until: expiry }, ..record.clone() }));
        }
        let is_over = until.is_some_and(|until| until <= now);
        let comparison = self.difference(record, &observed).await?;
        let followed = if is_over { ControlFlow::Continue(comparison) } else { self.follow(record, &observed, comparison).await? };
        let Comparison { record: current, refused, diverged, .. } = match followed {
            ControlFlow::Continue(comparison) => comparison,
            ControlFlow::Break(progress) => return Ok(progress),
        };
        let Observed { source, delegation, shares, .. } = observed;
        let source = source.as_ref();
        let signer = record.signer.observe(&delegation, now).unwrap_or(record.signer);
        let current = Move { signer, ..current };
        let is_lasting = |obstacle: &DnsError| !matches!(obstacle, DnsError::Diverged { copies, .. } if copies.source.is_none());
        let obstacles = if is_over { diverged.into_iter().filter(is_lasting).collect_vec() } else { signer.obstacle(&delegation, false).into_iter().chain(refused).chain(diverged).collect_vec() };
        Ok(match (refusal, until, shares.destination) {
            (Some(reason), ..) => self.wait(source, current, reason, true),
            _ if !obstacles.is_empty() => self.halt(source, current, obstacles),
            (None, _, Err(reason)) => self.wait(source, current, reason, false),
            (None, Some(_), Ok(Share::Whole)) if is_over => Progress::Left(Move { changes: Copies::default(), stage: Stage::Left, ..current }),
            (None, Some(until), Ok(Share::Whole)) => {
                let reason = DnsError::Held { zone: current.domain().to_owned(), kind: RecordType::NS, until };
                self.wait(source, current, reason, false)
            }
            (None, _, Ok(share)) => self.undelegated(source, current, delegation, share != Share::None),
        })
    }

    pub async fn withdraw(&self, record: Move) -> Result<Option<Move>, DnsError> {
        let (delegation, shares) = self.delegation(&record.zones).await?;
        let is_delegated = match record.stage {
            Stage::Draining { .. } | Stage::Left => true,
            Stage::Staging | Stage::Delegating { .. } => record.was_delegated || self.names_destination(&record).await? || shares.destination? != Share::None,
        };
        if !is_delegated {
            return Ok(None);
        }
        let destination = self.find(&self.accounts.destination, &record.zones.destination, record.accounts.destination.as_deref()).await?;
        let stage = match (shares.source, destination.as_ref()) {
            (_, None) => Stage::Delegating { lifetime: delegation.referral_lifetime().unwrap_or_else(|_| record.stage.lifetime()) },
            (Ok(Share::Whole), former @ Some(_)) => Stage::Delegating { lifetime: lifetime(&delegation, true, former).await? },
            (Ok(Share::Part | Share::None) | Err(_), Some(_)) => Stage::Staging,
        };
        Ok(Some(Move { zones: record.zones.swapped(), accounts: record.accounts.swapped(), was_delegated: true, changes: record.changes.swapped(), stage, ..record }))
    }

    async fn names_destination(&self, record: &Move) -> Result<bool, DnsError> {
        let Some(parent) = &self.parent else { return Ok(false) };
        let (rows, servers) = (referral(parent, record).await?, record.zones.destination.observed.servers()?);
        Ok(rows.iter().filter_map(|row| row.observed.content.set()).flat_map(name_servers).any(|server| servers.contains(server)))
    }

    fn wait(&self, source: Option<&ZoneClient>, record: Move, reason: DnsError, is_blocked: bool) -> Progress {
        let left = if let Stage::Draining { until: Some(until), .. } = record.stage { remaining(until) } else { None };
        let reason = match source {
            Some(_) => reason,
            None => DnsError::Missing { zone: record.domain().to_owned(), source: Box::new(reason) },
        };
        Progress::Wait { record, after: left.map_or(self.interval, |left| left.min(self.interval)), reason, is_blocked }
    }

    fn halt(&self, source: Option<&ZoneClient>, record: Move, reasons: Vec<DnsError>) -> Progress {
        let is_blocked = reasons.iter().any(|reason| !matches!(reason.kind(), ErrorKind::ResourceBusy | ErrorKind::TimedOut));
        let zone = record.domain().to_owned();
        self.wait(source, record, DnsError::Unmovable { zone, reasons }, is_blocked)
    }

    fn undelegated(&self, source: Option<&ZoneClient>, record: Move, delegation: Delegation, is_visited: bool) -> Progress {
        let own = record.zones.source.observed.servers().unwrap_or_default();
        let is_shadowed = delegation.referrals.values().flatten().any(|referral| referral.serves_zone && !referral.servers.is_disjoint(&own));
        let reason = if is_shadowed {
            DnsError::refused(record.domain(), SHADOWED)
        } else {
            DnsError::Undelegated { servers: record.zones.destination.observed.name_servers.clone(), delegation: Box::new(delegation) }
        };
        self.wait(source, record, reason, is_shadowed || self.parent.is_none() && !is_visited)
    }

    // --- [RECORDS]

    pub async fn compare(&self, record: &Move) -> Result<Comparison, DnsError> {
        let Copies { source: former, destination: next } = record.accounts.each_ref().map(Option::as_deref);
        let source = self.find(&self.accounts.source, &record.zones.source, former);
        let destination = self.find(&self.accounts.destination, &record.zones.destination, next);
        let (source, destination) = join(source, destination).await;
        let source = source?.ok_or_else(|| absent(&*self.accounts.source, &record.zones.source))?;
        let destination = destination?.ok_or_else(|| absent(&*self.accounts.destination, &record.zones.destination))?;
        record.compare(Copies { source: &source, destination: &destination }).await
    }

    pub async fn apply(&self, comparison: &Comparison) -> Result<(), DnsError> {
        let Comparison { record, due, rows, .. } = comparison;
        let following = record.stage.directed(self.zone_clients(record.zones.each_ref())).destination;
        following.managed()?.change(&following.zone, due, rows, None).await.map(drop)
    }

    async fn difference(&self, record: &Move, Observed { source, destination, shares, .. }: &Observed) -> Result<Comparison, DnsError> {
        let Some(source) = source else { return Comparison::of_destination(record, destination).await };
        let comparison = record.compare(Copies { source, destination }).await?;
        Ok(match (record.stage, &shares.destination) {
            (Stage::Draining { .. } | Stage::Left, _) | (_, Ok(Share::None)) => comparison,
            (Stage::Staging | Stage::Delegating { .. }, _) => comparison.without_deletions(),
        })
    }

    async fn follow(&self, record: &Move, observed: &Observed, comparison: Comparison) -> Result<ControlFlow<Progress, Comparison>, DnsError> {
        if comparison.due.is_empty() {
            return Ok(ControlFlow::Continue(comparison));
        }
        if comparison.record != *record {
            return Ok(ControlFlow::Break(Progress::Stage(comparison.record)));
        }
        let rejection = match self.apply(&comparison).await {
            Ok(()) => None,
            Err(failure) if failure.is_rejected() => Some(failure),
            Err(failure) => return Err(failure),
        };
        let latest = self.difference(record, observed).await?;
        Ok(match rejection {
            _ if latest.due.is_empty() => ControlFlow::Continue(latest),
            _ if latest.due != comparison.due => ControlFlow::Break(Progress::Stage(latest.record)),
            Some(rejection) => ControlFlow::Continue(latest.with_refusal(rejection)),
            None => {
                let provider = record.stage.directed(self.accounts.each_ref()).destination.provider();
                let unlisted = provider.refuse(latest.due.iter().map(|change| &change.key).format(", "), Refusal::State("it accepted the change and still lists what stood there before"));
                ControlFlow::Continue(latest.with_refusal(unlisted.into()))
            }
        })
    }

    // --- [OBSERVATIONS]

    async fn observe(&self, record: &Move) -> Result<Observed, DnsError> {
        let Copies { source: former, destination: next } = record.accounts.each_ref().map(Option::as_deref);
        let source = self.find(&self.accounts.source, &record.zones.source, former);
        let destination = self.find(&self.accounts.destination, &record.zones.destination, next);
        let (source, destination, delegation) = join3(source, destination, self.delegation(&record.zones)).await;
        let destination = destination?.ok_or_else(|| absent(&*self.accounts.destination, &record.zones.destination))?;
        let (delegation, shares) = delegation?;
        Ok(Observed { source: source?, destination, delegation, shares })
    }

    async fn find(&self, provider: &Arc<dyn ZoneProvider>, zone: &Observation<Zone>, account: Option<&str>) -> Result<Option<ZoneClient>, DnsError> {
        let id = &zone.identity.id;
        match provider.find(Lookup::Id(id)).await?.filter(|found| found.is(provider.provider(), &zone.identity)) {
            Some(found) => Ok(Some(self.zone_client(provider, found))),
            None => Ok(provider.verify_scope(id, account, None).await.map(|()| None)?),
        }
    }

    async fn delegation(&self, zones: &Copies<Observation<Zone>>) -> Result<(Delegation, Copies<Result<Share, DnsError>>), DnsError> {
        let zones = zones.each_ref().map(|zone| &zone.observed);
        zones.map(Zone::require_public).transpose()?;
        let delegation = Delegation::read(&self.resolver, &zones.source.domain).await?;
        let (source, destination) = join(delegation.share(&self.resolver, zones.source), delegation.share(&self.resolver, zones.destination)).await;
        Ok((delegation, Copies { source, destination }))
    }

    async fn redelegation(&self, record: &Move, enclosing: &Name) -> Result<Option<Redelegation<'_>>, DnsError> {
        let Some(parent) = &self.parent else { return Ok(None) };
        let Copies { source, destination } = record.zones.each_ref().map(|zone| &zone.observed);
        let (rows, next) = (referral(parent, record).await?, destination.servers()?);
        let is_enclosing = parent.zone.observed.apex()? == *enclosing;
        let own = &source.servers()? | &next;
        let current = whole(&rows)?.filter(|set| is_enclosing && name_servers(set).all(|server| own.contains(server)));
        let current = current.ok_or_else(|| DnsError::refused(&source.domain, "the given parent zone delegates it to neither of the two copies"))?;
        let desired = destination.delegation(current.ttl())?;
        if desired == current {
            return Ok(None);
        }
        parent.check(&desired)?;
        let within = next.into_iter().filter(|server| desired.key().name.zone_of(server)).collect::<BTreeSet<_>>();
        let glue = within.iter().flat_map(|name| [RecordType::A, RecordType::AAAA].map(|kind| RecordKey { name: name.clone(), kind })).collect();
        let addressed = parent.records(Some(&glue)).await?.into_iter().filter(|row| glue.contains(&row.observed.key)).map(|row| row.observed.key.name).collect();
        let reason = "it is a name server of the destination inside the moving zone, so the parent zone has to hold its addresses first";
        within.difference(&addressed).next().map_or(Ok(()), |server| Err(DnsError::refused(server, reason)))?;
        Ok(Some(Redelegation { parent, change: RecordChange { key: desired.key().clone(), previous: vec![current], desired: Some(desired) }, rows }))
    }

    // --- [PUBLICATIONS]

    pub fn copied(&self, record: &Move, publication: &Publication) -> Result<Copies<Publication>, DnsError> {
        let zones = self.zone_clients(record.zones.each_ref());
        let is_own = |copy: &ZoneClient| copy.is(&publication.zone);
        (is_own(&zones.source) || is_own(&zones.destination)).ok_or_else(|| DnsError::refused(&publication.zone.observed, "the publication belongs to neither copy of the moving zone"))?;
        Ok(zones.map(|copy| if is_own(&copy) { publication.clone() } else { publication.mirror(&copy.zone, &copy.capabilities()) }))
    }

    fn mirrored(&self, Copies { source, destination }: &Copies<Publication>) -> Copies<Publication> {
        let capabilities = self.accounts.each_ref().map(|provider| provider.capabilities());
        Copies { source: source.clone().mirroring(destination, &capabilities.source), destination: destination.clone().mirroring(source, &capabilities.destination) }
    }

    #[must_use]
    pub fn revised(&self, publications: &Copies<Publication>, records: &[RecordSet]) -> Copies<Publication> {
        let revise = |publication: Publication, provider: &dyn ZoneProvider| {
            let capabilities = provider.capabilities();
            publication.revised(records.iter().map(|set| capabilities.writable(set)))
        };
        let Copies { source, destination } = self.mirrored(publications);
        Copies { source: revise(source, &*self.accounts.source), destination: revise(destination, &*self.accounts.destination) }
    }

    pub fn challenge(&self, record: &Move, owner: Uuid, location: &ChallengeLocation, proofs: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Copies<Publication>, DnsError> {
        let Copies { source, destination } = self.zone_clients(record.zones.each_ref());
        let strictest = if source.capabilities().ttl.minimum > destination.capabilities().ttl.minimum { source } else { destination };
        self.copied(record, &strictest.challenge(owner, location, proofs)?)
    }

    pub async fn advance_publications(&self, publications: &Copies<Publication>) -> Copies<Result<publications::Progress, DnsError>> {
        let current = self.mirrored(publications);
        let zones = self.zone_clients(current.each_ref().map(|publication| &publication.zone));
        let (source, destination) = join(zones.source.advance(&current.source), zones.destination.advance(&current.destination)).await;
        Copies { source, destination }
    }

    pub async fn publish<E: From<DnsError>>(
        &self,
        publications: &Copies<Publication>,
        within: Duration,
        record: impl AsyncFnMut(&Copies<Publication>) -> Result<(), E>,
    ) -> Copies<Result<Publication, E>> {
        let publications = self.mirrored(publications);
        let zones = self.zone_clients(publications.each_ref().map(|publication| &publication.zone));
        let stored = Mutex::new((publications.clone(), record));
        let publish = async |copy: &ZoneClient, publication: Publication, place: fn(&mut Copies<Publication>) -> &mut Publication| {
            let store = async |stage: &Publication| {
                let mut stored = stored.lock().await;
                let (copies, record) = &mut *stored;
                *place(copies) = stage.clone();
                record(copies).await
            };
            copy.publish(publication, within, store).await
        };
        let source = publish(&zones.source, publications.source, |copies| &mut copies.source);
        let destination = publish(&zones.destination, publications.destination, |copies| &mut copies.destination);
        let (source, destination) = join(source, destination).await;
        Copies { source, destination }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn move_refusals(&self, destination: &dyn ZoneProvider) -> Result<Vec<DnsError>, DnsError> {
        self.zone.observed.require_public()?;
        let (rows, capacity, delegation) = join3(self.contents(), self.capacity(), Delegation::read(&self.resolver, &self.zone.observed.domain)).await;
        let (rows, capacity, delegation) = (rows?, capacity?, delegation?);
        let capabilities = Capabilities { proxies: false, ..destination.capabilities() };
        let sets = rows.into_iter().into_group_map_by(|row| row.observed.key.clone()).into_iter().sorted_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let check = |rows: &[Observation<Record>]| whole(rows)?.map_or(Ok(()), |set| self.check_set(destination, &capabilities, &set));
        let refused = sets.filter_map(|(_, rows)| check(&rows).err());
        let signature = DelegationSigner::Absent.observe(&delegation, Timestamp::now())?.obstacle(&delegation, capacity.is_signed);
        Ok(signature.into_iter().chain(refused).collect())
    }
}

fn absent(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> DnsError {
    provider.provider().refuse(format_args!("zone {} of {}", zone.identity.id, zone.observed.domain), Refusal::Absent).into()
}

async fn unproven(destination: &ZoneClient, record: &Move) -> Result<Option<DnsError>, DnsError> {
    let cuts = record.records.iter().map(RecordSet::key).filter(|key| key.kind == RecordType::NS).map(|key| &key.name).collect_vec();
    let is_answered = |key: &RecordKey| cuts.iter().all(|cut| !cut.zone_of(&key.name) || **cut == key.name && [RecordType::DS, RecordType::NS].contains(&key.kind));
    let expected = record.records.iter().filter(|set| is_answered(set.key())).cloned().map(Expectation::Published).collect();
    let unproven = destination.propagation(expected).await?.into_iter().filter(|proof| !proof.is_proven()).collect_vec();
    Ok((!unproven.is_empty()).then(|| DnsError::Unconfirmed { zone: destination.zone.observed.domain.clone(), unproven, source: None }))
}

async fn referral(parent: &ZoneClient, record: &Move) -> Result<Vec<Observation<Record>>, DnsError> {
    let key = RecordKey { name: record.zones.source.observed.apex()?, kind: RecordType::NS };
    let rows = parent.records(Some(&BTreeSet::from([key.clone()]))).await?;
    Ok(rows.into_iter().filter(|row| row.observed.key == key).collect())
}

fn whole(rows: &[Observation<Record>]) -> Result<Option<RecordSet>, DnsError> { rows.iter().map(|row| row.observed.set()).collect::<Result<Vec<_>, _>>().map(RecordSet::unified) }

fn name_servers(set: &RecordSet) -> impl Iterator<Item = &Name> { set.values().iter().filter_map(|value| if let RData::NS(NS(server)) = value { Some(server) } else { None }) }

async fn lifetime(delegation: &Delegation, is_whole: bool, former: Option<&ZoneClient>) -> Result<Duration, DnsError> {
    let referred = delegation.referral_lifetime()?;
    let Some(former) = former else { return Ok(referred) };
    let own = Duration::from_secs(former.apex_ttls().await?.name_servers.into());
    let served = match delegation.apex_lifetime() {
        Err(_) if is_whole => own,
        served => served?.max(own),
    };
    Ok(referred + served)
}

fn remaining(until: Timestamp) -> Option<Duration> { Duration::try_from(until.duration_since(Timestamp::now())).ok().filter(|left| !left.is_zero()) }
