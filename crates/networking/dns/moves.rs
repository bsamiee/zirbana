use core::{iter, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io::ErrorKind, sync::Arc};

use futures::future::{join, join3};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use zirbana_accounts::{Limits, Lookup, Observation, PollingBackoff, Refusal};

use crate::capabilities::Capabilities;
use crate::changes::RecordChange;
use crate::delegation::{Delegation, Referrals, Share};
use crate::errors::DnsError;
use crate::name_servers::{Servers, resolver};
use crate::propagation::Expectation;
use crate::publications::Progress;
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Content, Record, SIGNED, Zone, ZoneClient, ZoneProvider};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copies<T> {
    pub source: T,
    pub destination: T,
}

impl<T> Copies<T> {
    pub fn map<U>(self, mut change: impl FnMut(T) -> U) -> Copies<U> { Copies { source: change(self.source), destination: change(self.destination) } }

    fn swapped(self) -> Self { Self { source: self.destination, destination: self.source } }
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
        let ttl = delegation.ds_ttl.as_ref().map_err(|reason| DnsError::protocol(format_args!("read whether a DS record signs {}", delegation.referrals.apex))(reason.clone()))?;
        Ok(match (self, *ttl) {
            (_, Some(ttl)) => Self::Present { ttl },
            (Self::Present { ttl }, None) => Self::Expiring { until: now + Duration::from_secs(ttl.into()) },
            (Self::Expiring { until }, None) if until > now => self,
            (Self::Absent | Self::Expiring { .. }, None) => Self::Absent,
        })
    }

    fn obstacle(self, Referrals { apex, parent, .. }: &Referrals, is_signed: bool) -> Option<DnsError> {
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
    Delegating,
    Draining { until: Option<Timestamp> },
    Left,
}

impl Stage {
    fn directed<T>(self, copies: Copies<T>) -> Copies<T> {
        match self {
            Self::Staging | Self::Delegating => copies,
            Self::Draining { .. } | Self::Left => copies.swapped(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Move {
    pub zones: Copies<Observation<Zone>>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub is_returning: bool,
    pub was_delegated: bool,
    pub signer: DelegationSigner,
    pub records: BTreeSet<RecordSet>,
    pub attempted: BTreeSet<RecordSet>,
    pub lifetime: Duration,
    pub stage: Stage,
}

impl Move {
    pub fn new(source: &ZoneClient, destination: &ZoneClient) -> Result<Self, DnsError> {
        let [former, next] = [source, destination].map(|copy| &copy.zone.observed);
        next.serves(&former.domain).ok_or_else(|| DnsError::refused(next, "the copy to move to serves another domain"))?;
        [source, destination].into_iter().try_for_each(|copy| copy.managed().map(drop))?;
        let reason = "both copies have a name server in common, so its parent zone cannot tell them apart";
        former.servers()?.is_disjoint(&next.servers()?).ok_or_else(|| DnsError::refused(&former.domain, reason))?;
        let zones = Copies { source, destination }.map(|copy| copy.zone.clone());
        let (records, attempted) = (BTreeSet::new(), BTreeSet::new());
        Ok(Self { zones, is_returning: false, was_delegated: false, signer: DelegationSigner::Absent, records, attempted, lifetime: Duration::ZERO, stage: Stage::Staging })
    }

    pub const fn home(&self) -> &Observation<Zone> { if self.is_returning { &self.zones.destination } else { &self.zones.source } }

    fn domain(&self) -> &str { &self.zones.source.observed.domain }

    fn undelegated(&self, delegation: Delegation) -> DnsError {
        let own = self.zones.source.observed.servers().unwrap_or_default();
        if delegation.referrals.by_server.values().flatten().any(|referral| referral.serves_zone && !referral.servers.is_disjoint(&own)) {
            let reason = "the name servers of its parent zone hold the source too and answer from it, whatever the parent zone delegates. Delete the source once the parent zone names the destination";
            return DnsError::refused(self.domain(), reason);
        }
        DnsError::Undelegated { servers: self.zones.destination.observed.name_servers.clone(), delegation: Box::new(delegation) }
    }

    async fn compare(&self, source: Option<&ZoneClient>, destination: &ZoneClient, visited: Share) -> Result<Comparison, DnsError> {
        let Some(source) = source else {
            let held = by_key(destination.contents().await?).into_values().filter_map(|rows| whole(&rows).ok()?).collect::<BTreeSet<_>>();
            let records = if held.is_empty() { self.records.clone() } else { held };
            return Ok(Comparison { record: Self { records, attempted: BTreeSet::new(), ..self.clone() }, due: Vec::new(), obstacles: Vec::new() });
        };
        let Copies { source: leading, destination: following } = self.stage.directed(Copies { source, destination });
        let (origin, target) = join(leading.contents(), following.contents()).await;
        let (origin, target) = (by_key(origin?), by_key(target?));
        let agreed = self.records.iter().map(|set| (set.key(), set)).collect::<BTreeMap<_, _>>();
        let is_emptied = origin.is_empty() && !agreed.is_empty();
        let keeps_deleted = is_emptied || visited != Share::None && matches!(self.stage, Stage::Staging | Stage::Delegating);
        let keys = iter::chain(origin.keys(), target.keys()).chain(agreed.keys().copied()).collect::<BTreeSet<_>>();
        let (equal, different): (Vec<_>, BTreeMap<_, _>) = keys.into_iter().partition_map(|key| {
            let [desired, held] = [&origin, &target].map(|rows| rows.get(key).map_or_default(Vec::as_slice));
            let ours = self.attempted.iter().filter(|set| set.key() == key).collect_vec();
            let is_ours = !ours.is_empty() && held.iter().all(|row| row.observed.content.set().is_some_and(|set| set.is_part_of(ours.iter().copied())));
            let follows = |held: &Option<RecordSet>| is_ours || held.as_ref() == agreed.get(key).copied();
            match (whole(desired), whole(held)) {
                (Ok(desired), Ok(held)) if desired == held => Either::Left(desired),
                (Ok(desired), Ok(current)) if follows(&current) && (desired.is_some() || !keeps_deleted) =>
                    Either::Right((key, Ok(RecordChange { key: key.clone(), previous: held.to_vec(), desired }))),
                (Err(content), Ok(current)) if follows(&current) => Either::Right((key, Err(content.bound(key)))),
                (desired, held) => {
                    let copies = Copies { source: desired, destination: held }.map(|whole| whole.map_or_else(Some, |set| set.map(Content::Set)));
                    Either::Right((key, Err(DnsError::Diverged { key: key.clone(), copies: Box::new(self.stage.directed(copies)) })))
                }
            }
        });
        let records = equal.into_iter().flatten().chain(different.keys().filter_map(|key| agreed.get(key).copied().cloned())).collect();
        let unsettled = self.attempted.iter().filter(|set| different.contains_key(set.key())).cloned().collect::<BTreeSet<_>>();
        let blocked = different.iter().filter(|(_, difference)| difference.is_err()).map(|(key, _)| &key.name).collect::<BTreeSet<_>>();
        let (due, obstacles): (Vec<RecordChange>, Vec<_>) = different.into_values().partition_result();

        let due = due.into_iter().filter(|change| !blocked.contains(&change.key.name)).collect_vec();
        let refusals = following.refusals(&due).await?;
        let refused = refusals.iter().map(|refusal| if let DnsError::Unsupported { key, .. } = refusal { Some(&key.name) } else { None }).collect::<Option<BTreeSet<_>>>();
        let due = due.into_iter().filter(|change| refused.as_ref().is_some_and(|names| !names.contains(&change.key.name))).collect_vec();
        let sent = due.iter().flat_map(|change| change.previous.iter().filter_map(|row| row.observed.content.set()).chain(&change.desired));
        let attempted = unsettled.into_iter().chain(sent.cloned()).collect();
        Ok(Comparison { record: Self { records, attempted, ..self.clone() }, due, obstacles: obstacles.into_iter().chain(refusals).collect() })
    }
}

// --- [COMPARISONS]

#[derive(Debug)]
pub struct Comparison {
    pub record: Move,
    pub due: Vec<RecordChange>,
    pub obstacles: Vec<DnsError>,
}

// --- [OBSERVATIONS]

struct Observed<'client> {
    is_over: bool,
    source: Option<ZoneClient>,
    destination: ZoneClient,
    visited: Share,
    signature: Option<DnsError>,
    referral: Result<Option<(&'client ZoneClient, RecordChange)>, DnsError>,
    next: Result<Stage, DnsError>,
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct MoveClient {
    accounts: Copies<Arc<dyn ZoneProvider>>,
    parent: Option<ZoneClient>,
    resolver: TokioResolver,
}

impl MoveClient {
    pub fn new(accounts: Copies<Arc<dyn ZoneProvider>>, parent: Option<ZoneClient>) -> Result<Self, DnsError> { Ok(Self { accounts, parent, resolver: resolver()? }) }

    pub fn with_resolver(self, resolver: TokioResolver) -> Self { Self { resolver, ..self } }

    fn zone_clients(&self, record: &Move) -> Copies<ZoneClient> {
        let accounts = if record.is_returning { self.accounts.clone().swapped() } else { self.accounts.clone() };
        let client = |provider, zone: &Observation<Zone>| ZoneClient { zone: zone.clone(), provider: Some(provider), servers: Servers::Listed, resolver: self.resolver.clone(), beside: None };
        Copies { source: client(accounts.source, &record.zones.source), destination: client(accounts.destination, &record.zones.destination) }
    }

    // --- [STAGES]

    pub async fn begin(&self, domain: &str, ids: Copies<Option<&str>>) -> Result<Move, DnsError> {
        let open = |account: &Arc<dyn ZoneProvider>, id| ZoneClient::open(Arc::clone(account), domain, id);
        let (source, destination) = join(open(&self.accounts.source, ids.source), open(&self.accounts.destination, ids.destination)).await;
        Move::new(&source?, &destination?)
    }

    pub async fn lead<E: From<DnsError>>(&self, mut current: Move, pause: Duration, mut record: impl AsyncFnMut(&Move, &Progress) -> Result<(), E>) -> Result<Move, E> {
        loop {
            let (next, progress) = self.advance(current).await?;
            record(&next, &progress).await?;
            match progress {
                Progress::Stage => (),
                Progress::Wait { after, .. } => sleep(after.unwrap_or(pause)).await,
                Progress::Done => return Ok(next),
            }
            current = next;
        }
    }

    pub async fn advance(&self, record: Move) -> Result<(Move, Progress), DnsError> {
        if record.stage == Stage::Left {
            return Ok((record, Progress::Done));
        }
        let (record, Observed { is_over, source, destination, visited, signature, referral, next }) = self.observe(record).await?;
        if let (Stage::Draining { .. }, Ok(Some((parent, change)))) = (record.stage, &referral) {
            parent.send(slice::from_ref(change), None).await?;
        }
        let comparison = record.compare(source.as_ref(), &destination, visited).await?;
        let is_ready = record.stage != Stage::Staging || visited != Share::None || next.is_ok() && signature.is_none() && comparison.obstacles.is_empty();
        let (record, obstacles) = match comparison {
            Comparison { obstacles, .. } if is_over || !is_ready => (record, obstacles),
            Comparison { record, due, obstacles } if due.is_empty() => (record, obstacles),
            comparison if comparison.record != record => return Ok((comparison.record, Progress::Stage)),
            comparison => match self.apply(&comparison).await {
                Ok(()) => {
                    let after = Some(PollingBackoff::from(Limits::default().pauses).within(None, Duration::MAX));
                    return Ok((record, Progress::Wait { after, reason: destination.unconfirmed(Vec::new(), None), is_blocked: false }));
                }
                Err(rejection) if rejection.is_rejected() => (record, comparison.obstacles.into_iter().chain([rejection]).collect()),
                Err(failure) => return Err(failure),
            },
        };
        let is_entered = record.stage == Stage::Delegating && visited != Share::None;
        let is_lasting = |obstacle: &DnsError| !is_entered && (!is_over || matches!(obstacle, DnsError::Diverged { copies, .. } if copies.source.is_some()));
        let reasons = signature.into_iter().chain(obstacles).filter(is_lasting).collect_vec();
        let entering = async {
            reasons.is_empty().ok_or_else(|| DnsError::Unmovable { zone: record.domain().to_owned(), reasons })?;
            let referral = referral?.filter(|_| record.stage == Stage::Delegating);
            if referral.is_some() || matches!(next, Ok(Stage::Delegating)) {
                prove(&destination, &record).await?;
            }
            if let Some((parent, change)) = referral {
                parent.send(&[change], None).await?;
            }
            next
        };
        let reason = match entering.await {
            Ok(stage) => return Ok((Move { attempted: BTreeSet::new(), stage, ..record }, Progress::Stage)),
            Err(reason) => reason,
        };
        let is_blocked = match &reason {
            DnsError::Undelegated { .. } => self.parent.is_none() && visited == Share::None,
            DnsError::Protocol { .. } | DnsError::Unconfirmed { .. } | DnsError::Held { .. } | DnsError::Refused { .. } | DnsError::Unmovable { .. } => reason.kind() == ErrorKind::InvalidInput,
            DnsError::Provider(_) | DnsError::Unsupported { .. } | DnsError::Partial { .. } | DnsError::Diverged { .. } | DnsError::Missing { .. } => return Err(reason),
        };
        let reason = if source.is_none() { DnsError::Missing { zone: record.domain().to_owned(), source: Box::new(reason) } } else { reason };
        Ok((record, Progress::Wait { after: None, reason, is_blocked }))
    }

    pub async fn withdraw(&self, record: Move) -> Result<Move, DnsError> {
        let (delegation, shares) = self.delegation(&record.zones).await?;
        let is_draining = matches!(record.stage, Stage::Draining { .. } | Stage::Left);
        let was_delegated = is_draining || record.was_delegated || self.names_destination(&record).await? || shares.destination? != Share::None;
        let (stage, lifetime) = if was_delegated {
            match (shares.source, self.zone_clients(&record).destination.found().await?) {
                (_, None) => (Stage::Delegating, delegation.referral_lifetime().unwrap_or(record.lifetime)),
                (Ok(Share::Whole), former @ Some(_)) => (Stage::Delegating, lifetime(&delegation, true, former.as_ref()).await?),
                (Ok(Share::Part | Share::None) | Err(_), Some(_)) => (Stage::Staging, Duration::ZERO),
            }
        } else {
            (Stage::Left, record.lifetime)
        };
        let attempted = if is_draining { record.attempted } else { BTreeSet::new() };
        Ok(Move { zones: record.zones.swapped(), is_returning: !record.is_returning, was_delegated, attempted, lifetime, stage, ..record })
    }

    async fn names_destination(&self, record: &Move) -> Result<bool, DnsError> {
        let Some(parent) = &self.parent else { return Ok(false) };
        let (rows, servers) = (referral(parent, record).await?, record.zones.destination.observed.servers()?);
        Ok(rows.iter().filter_map(|row| row.observed.content.set()).flat_map(name_servers).any(|server| servers.contains(server)))
    }

    // --- [RECORDS]

    pub async fn compare(&self, record: &Move) -> Result<Comparison, DnsError> {
        let zones = self.zone_clients(record);
        let (source, destination) = join(zones.source.present(), zones.destination.present()).await;
        record.compare(Some(&source?), &destination?, Share::None).await
    }

    pub async fn apply(&self, Comparison { record, due, .. }: &Comparison) -> Result<(), DnsError> { record.stage.directed(self.zone_clients(record)).destination.send(due, None).await.map(drop) }

    // --- [OBSERVATIONS]

    async fn observe(&self, record: Move) -> Result<(Move, Observed<'_>), DnsError> {
        let zones = self.zone_clients(&record);
        let (source, destination, delegation) = join3(zones.source.found(), zones.destination.present(), self.delegation(&record.zones)).await;
        let ((source, destination), (delegation, shares), at) = ((source?, destination?), delegation?, Timestamp::now());
        let is_signed = match (record.stage, &source) {
            (Stage::Staging, None) => return zones.source.absent(),
            (Stage::Staging, Some(source)) => source.capacity().await?.is_signed,
            (Stage::Delegating | Stage::Draining { .. } | Stage::Left, _) => false,
        };
        let (visited, is_former) = (shares.destination.as_ref().copied().unwrap_or(Share::Part), matches!(shares.source, Ok(Share::Whole)));
        let read = record.signer.observe(&delegation, at);
        let signer = read.as_ref().copied().unwrap_or(record.signer);
        let signature = signer.obstacle(&delegation.referrals, is_signed);

        let (stage, lifetime, referral, next) = match record.stage {
            Stage::Staging => {
                let present = lifetime(&delegation, is_former, source.as_ref()).await;
                (record.stage, present.as_ref().copied().unwrap_or(record.lifetime), Ok(None), read.and(present).map(|_| Stage::Delegating))
            }
            Stage::Delegating if visited == Share::None => {
                let present = lifetime(&delegation, is_former, source.as_ref()).await.map_or(record.lifetime, |present| present.max(record.lifetime));
                let (referral, reason) = match read {
                    Ok(_) => (self.redelegation(&record, &delegation.referrals.parent).await, record.undelegated(delegation)),
                    Err(unread) => (Ok(None), unread),
                };
                (record.stage, present, referral, Err(reason))
            }
            Stage::Delegating => (record.stage, record.lifetime, Ok(None), shares.destination.map(|_| Stage::Draining { until: None })),
            Stage::Draining { until } => {
                let referral = self.redelegation(&record, &delegation.referrals.parent).await;
                let until = match (&referral, &shares.source, &shares.destination) {
                    (Ok(Some(_)) | Err(DnsError::Refused { .. }), ..) | (Ok(None), Ok(Share::Part | Share::Whole), _) | (Ok(None), _, Ok(Share::None)) => None,
                    (Ok(None), _, Ok(Share::Whole)) => until.or(Some(at + record.lifetime)),
                    (Ok(None), _, Ok(Share::Part) | Err(_)) | (Err(_), ..) => until,
                };
                let next = shares.destination.and_then(|share| match until.filter(|_| share == Share::Whole) {
                    Some(until) if until <= at => Ok(Stage::Left),
                    Some(until) => Err(DnsError::Held { zone: record.domain().to_owned(), kind: RecordType::NS, until }),
                    None => Err(record.undelegated(delegation)),
                });
                (Stage::Draining { until }, record.lifetime, referral, next)
            }
            Stage::Left => (record.stage, record.lifetime, Ok(None), Ok(record.stage)),
        };
        let is_over = matches!(stage, Stage::Draining { until: Some(until) } if until <= at);
        Ok((Move { signer, lifetime, stage, ..record }, Observed { is_over, source, destination, visited, signature, referral, next }))
    }

    async fn delegation(&self, zones: &Copies<Observation<Zone>>) -> Result<(Delegation, Copies<Result<Share, DnsError>>), DnsError> {
        let [source, destination] = [&zones.source, &zones.destination].map(|zone| &zone.observed);
        [source, destination].into_iter().try_for_each(Zone::require_public)?;
        let delegation = Delegation::read(&self.resolver, &source.domain).await?;
        let (source, destination) = join(delegation.share(&self.resolver, source), delegation.share(&self.resolver, destination)).await;
        Ok((delegation, Copies { source, destination }))
    }

    async fn redelegation(&self, record: &Move, enclosing: &Name) -> Result<Option<(&ZoneClient, RecordChange)>, DnsError> {
        let Some(parent) = &self.parent else { return Ok(None) };
        let [source, destination] = [&record.zones.source, &record.zones.destination].map(|zone| &zone.observed);
        let (previous, next) = (referral(parent, record).await?, destination.servers()?);
        let is_enclosing = parent.zone.observed.apex()? == *enclosing;
        let own = &source.servers()? | &next;
        let current = whole(&previous).ok().flatten().filter(|set| is_enclosing && name_servers(set).all(|server| own.contains(server)));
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
        Ok(Some((parent, RecordChange { key: desired.key().clone(), previous, desired: Some(desired) })))
    }

    // --- [PUBLICATIONS]

    pub fn publisher(&self, record: &Move) -> ZoneClient {
        let Copies { source, destination } = self.zone_clients(record);
        let (home, beside) = if record.is_returning { (destination, source) } else { (source, destination) };
        ZoneClient { beside: Some(Box::new(beside)), ..home }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn move_refusals(&self, destination: &dyn ZoneProvider) -> Result<Vec<DnsError>, DnsError> {
        self.zone.observed.require_public()?;
        let (rows, capacity, delegation) = join3(self.contents(), self.capacity(), Delegation::read(&self.resolver, &self.zone.observed.domain)).await;
        let (rows, capacity, delegation) = (rows?, capacity?, delegation?);
        let capabilities = Capabilities { proxies: false, ..destination.capabilities() };
        let check = |key: &RecordKey, rows: &[Observation<Record>]| match whole(rows) {
            Ok(set) => set.map_or(Ok(()), |set| self.check_set(Some(destination), &capabilities, &set)),
            Err(content) => Err(content.bound(key)),
        };
        let refused = by_key(rows).into_iter().filter_map(|(key, rows)| check(&key, &rows).err());
        let signature = DelegationSigner::Absent.observe(&delegation, Timestamp::now())?.obstacle(&delegation.referrals, capacity.is_signed);
        Ok(signature.into_iter().chain(refused).collect())
    }

    // --- [ZONES]

    async fn found(&self) -> Result<Option<Self>, DnsError> {
        let (provider, id) = (self.managed()?, &self.zone.identity.id);
        match provider.find(Lookup::Id(id)).await?.filter(|found| found.identity == self.zone.identity) {
            Some(zone) => Ok(Some(Self { zone, ..self.clone() })),
            None => Ok(provider.verify_scope(id, self.zone.observed.account.as_deref(), None).await.map(|()| None)?),
        }
    }

    async fn present(&self) -> Result<Self, DnsError> { self.found().await?.map_or_else(|| self.absent(), Ok) }

    fn absent<T>(&self) -> Result<T, DnsError> {
        let Observation { identity, observed: Zone { domain, .. }, .. } = &self.zone;
        Err(self.managed()?.provider().refuse(format_args!("zone {} of {domain}", identity.id), Refusal::Absent).into())
    }
}

// --- [PROOFS]

async fn prove(destination: &ZoneClient, record: &Move) -> Result<(), DnsError> {
    let cuts = record.records.iter().map(RecordSet::key).filter(|key| key.kind == RecordType::NS).map(|key| &key.name).collect_vec();
    let is_answered = |key: &RecordKey| cuts.iter().all(|cut| !cut.zone_of(&key.name) || **cut == key.name && [RecordType::DS, RecordType::NS].contains(&key.kind));
    let expected = record.records.iter().filter(|set| is_answered(set.key())).cloned().map(Expectation::Published).collect();
    let unproven = destination.unproven(expected).await?;
    unproven.is_empty().ok_or_else(|| destination.unconfirmed(unproven, None))
}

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

// --- [RECORDS]

async fn referral(parent: &ZoneClient, record: &Move) -> Result<Vec<Observation<Record>>, DnsError> {
    let key = RecordKey { name: record.zones.source.observed.apex()?, kind: RecordType::NS };
    let rows = parent.records(Some(&BTreeSet::from([key.clone()]))).await?;
    Ok(rows.into_iter().filter(|row| row.observed.key == key).collect())
}

fn by_key(rows: Vec<Observation<Record>>) -> BTreeMap<RecordKey, Vec<Observation<Record>>> { rows.into_iter().into_group_map_by(|row| row.observed.key.clone()).into_iter().collect() }

fn whole(rows: &[Observation<Record>]) -> Result<Option<RecordSet>, Content> {
    rows.iter().map(|row| row.observed.content.set().ok_or_else(|| row.observed.content.clone())).collect::<Result<Vec<_>, _>>().map(RecordSet::unified)
}

fn name_servers(set: &RecordSet) -> impl Iterator<Item = &Name> { set.values().iter().filter_map(|value| if let RData::NS(NS(server)) = value { Some(server) } else { None }) }
