use core::{iter, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io::ErrorKind, sync::Arc};

use futures::future::{OptionFuture, join, join3};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Lookup, Observation, Refusal};

use crate::capabilities::Capabilities;
use crate::changes::RecordChange;
use crate::delegation::{Delegation, Share};
use crate::errors::DnsError;
use crate::name_servers::{Servers, resolver};
use crate::propagation::Expectation;
use crate::publications::{self, Progress, Publication};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Content, Record, SIGNED, Zone, ZoneClient, ZoneProvider};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COPIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copies<T> {
    pub source: T,
    pub destination: T,
}

impl<T> Copies<T> {
    pub(crate) const fn each_ref(&self) -> Copies<&T> { Copies { source: &self.source, destination: &self.destination } }

    pub fn map<U>(self, mut change: impl FnMut(T) -> U) -> Copies<U> { Copies { source: change(self.source), destination: change(self.destination) } }

    fn swapped(self) -> Self { Self { source: self.destination, destination: self.source } }
}

impl<T, E> Copies<Result<T, E>> {
    pub(crate) fn transpose(self) -> Result<Copies<T>, E> { Ok(Copies { source: self.source?, destination: self.destination? }) }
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
    pub was_delegated: bool,
    pub signer: DelegationSigner,
    pub records: BTreeSet<RecordSet>,
    pub attempted: Copies<BTreeSet<RecordSet>>,
    pub lifetime: Duration,
    pub stage: Stage,
}

impl Move {
    pub fn new(source: &ZoneClient, destination: &ZoneClient) -> Result<Self, DnsError> {
        let zones = Copies { source, destination };
        let Copies { source: former, destination: next } = zones.map(|copy| &copy.zone.observed);
        next.serves(&former.domain).ok_or_else(|| DnsError::refused(next, "the copy to move to serves another domain"))?;
        zones.map(ZoneClient::managed).transpose()?;
        let reason = "both copies have a name server in common, so its parent zone cannot tell them apart";
        former.servers()?.is_disjoint(&next.servers()?).ok_or_else(|| DnsError::refused(&former.domain, reason))?;
        let zones = zones.map(|copy| copy.zone.clone());
        Ok(Self { zones, was_delegated: false, signer: DelegationSigner::Absent, records: BTreeSet::new(), attempted: Copies::default(), lifetime: Duration::ZERO, stage: Stage::Staging })
    }

    fn domain(&self) -> &str { &self.zones.source.observed.domain }

    fn undelegated(&self, delegation: Delegation) -> DnsError {
        let own = self.zones.source.observed.servers().unwrap_or_default();
        if delegation.referrals.values().flatten().any(|referral| referral.serves_zone && !referral.servers.is_disjoint(&own)) {
            let reason = "the name servers of its parent zone hold the source too and answer from it, whatever the parent zone delegates. Delete the source once the parent zone names the destination";
            return DnsError::refused(self.domain(), reason);
        }
        DnsError::Undelegated { servers: self.zones.destination.observed.name_servers.clone(), delegation: Box::new(delegation) }
    }

    async fn compare(&self, zones: Copies<&ZoneClient>, keeps_deleted: bool) -> Result<Comparison, DnsError> {
        let stage = self.stage;
        let Copies { source: leading, destination: following } = stage.directed(zones);
        let (origin, target) = join(leading.contents(), following.contents()).await;
        let (origin, target) = (by_key(origin?), by_key(target?));
        let agreed = self.records.iter().map(|set| (set.key(), set)).collect::<BTreeMap<_, _>>();
        let attempted = stage.directed(self.attempted.each_ref()).destination;
        let is_emptied = origin.is_empty() && !agreed.is_empty();
        let keys = iter::chain(origin.keys(), target.keys()).chain(agreed.keys().copied()).collect::<BTreeSet<_>>();
        let (equal, different): (Vec<_>, BTreeMap<_, _>) = keys.into_iter().partition_map(|key| {
            let [desired, held] = [&origin, &target].map(|rows| rows.get(key).map_or_default(Vec::as_slice));
            let ours = attempted.iter().filter(|set| set.key() == key).collect_vec();
            let is_ours = !ours.is_empty() && held.iter().all(|row| row.observed.content.set().is_some_and(|set| set.is_part_of(ours.iter().copied())));
            let follows = |held: &Option<RecordSet>| is_ours || held.as_ref() == agreed.get(key).copied();
            match (whole(desired), whole(held)) {
                (Ok(desired), Ok(held)) if desired == held => Either::Left(desired),
                (Ok(desired), Ok(current)) if follows(&current) && (desired.is_some() || !is_emptied) => Either::Right((key, Ok(RecordChange { key: key.clone(), previous: held.to_vec(), desired }))),
                (Err(content), Ok(current)) if follows(&current) => Either::Right((key, Err(content.bound(key)))),
                (desired, held) => {
                    let copies = Copies { source: desired, destination: held }.map(|whole| whole.map_or_else(Some, |set| set.map(Content::Set)));
                    Either::Right((key, Err(DnsError::Diverged { key: key.clone(), copies: Box::new(stage.directed(copies)) })))
                }
            }
        });
        let records = equal.into_iter().flatten().chain(different.keys().filter_map(|key| agreed.get(key).copied().cloned())).collect();
        let unsettled = attempted.iter().filter(|set| different.contains_key(set.key())).cloned().collect::<BTreeSet<_>>();
        let is_written = |difference: &Result<RecordChange, DnsError>| difference.as_ref().is_ok_and(|change| change.desired.is_some() || !keeps_deleted);
        let blocked = different.iter().filter(|(_, difference)| !is_written(difference)).map(|(key, _)| &key.name).collect::<BTreeSet<_>>();
        let (due, obstacles): (Vec<RecordChange>, Vec<_>) = different.into_values().partition_result();

        let due = due.into_iter().filter(|change| !blocked.contains(&change.key.name)).collect_vec();
        let refusals = following.refusals(&due).await?;
        let refused = refusals.iter().map(|refusal| if let DnsError::Unsupported { key, .. } = refusal { Some(&key.name) } else { None }).collect::<Option<BTreeSet<_>>>();
        let due = due.into_iter().filter(|change| refused.as_ref().is_some_and(|names| !names.contains(&change.key.name))).collect_vec();
        let sent = due.iter().flat_map(|change| change.previous.iter().filter_map(|row| row.observed.content.set()).chain(&change.desired));
        let sent = sent.filter(|set| !set.is_part_of(&unsettled)).cloned().collect_vec();
        let attempted = stage.directed(Copies { source: BTreeSet::new(), destination: unsettled.into_iter().chain(sent).collect() });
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

// --- [TURNS]

struct Observed<'client> {
    at: Timestamp,
    source: Option<ZoneClient>,
    destination: ZoneClient,
    delegation: Delegation,
    shares: Copies<Result<Share, DnsError>>,
    signer: Result<DelegationSigner, DnsError>,
    referral: Result<Option<(&'client ZoneClient, RecordChange)>, DnsError>,
}

impl Observed<'_> {
    const fn is_reached(&self) -> bool { !matches!(self.shares.destination, Ok(Share::None)) }

    const fn is_former(&self) -> bool { matches!(self.shares.source, Ok(Share::Whole)) }

    fn stage(&self, record: &Move) -> Stage {
        let Stage::Draining { until } = record.stage else { return record.stage };
        let until = match (&self.referral, until, &self.shares.source, &self.shares.destination) {
            (Ok(Some(_)) | Err(DnsError::Refused { .. }), ..) | (Ok(None), Some(_), Ok(Share::Part | Share::Whole), _) | (Ok(None), Some(_), _, Ok(Share::None)) => None,
            (Ok(None), None, Ok(Share::None) | Err(_), Ok(Share::Whole)) => Some(self.at + record.lifetime),
            (Ok(None) | Err(_), until, ..) => until,
        };
        Stage::Draining { until }
    }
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

    pub fn reversed(self) -> Self { Self { accounts: self.accounts.swapped(), ..self } }

    fn zone_client(&self, provider: &Arc<dyn ZoneProvider>, zone: Observation<Zone>) -> ZoneClient {
        ZoneClient { zone, provider: Some(Arc::clone(provider)), servers: Servers::Listed, resolver: self.resolver.clone(), mirror: None }
    }

    fn zone_clients(&self, Copies { source, destination }: &Copies<Observation<Zone>>) -> Copies<ZoneClient> {
        Copies { source: self.zone_client(&self.accounts.source, source.clone()), destination: self.zone_client(&self.accounts.destination, destination.clone()) }
    }

    // --- [STAGES]

    pub async fn advance(&self, record: Move) -> Result<(Move, Progress), DnsError> {
        if record.stage == Stage::Left {
            return Ok((record, Progress::Done));
        }
        let observed = self.observe(&record).await?;
        let stage = observed.stage(&record);
        if let (Stage::Draining { .. }, Ok(Some((parent, change)))) = (stage, &observed.referral) {
            parent.send(slice::from_ref(change), None).await?;
        }
        if stage != record.stage {
            return Ok((Move { stage, ..record }, Progress::Stage));
        }

        let Observed { at, source, delegation, signer, .. } = &observed;
        let lifetime = match stage {
            Stage::Delegating if !observed.is_reached() => lifetime(delegation, observed.is_former(), source.as_ref()).await.map_or(record.lifetime, |present| present.max(record.lifetime)),
            Stage::Staging | Stage::Delegating | Stage::Draining { .. } | Stage::Left => record.lifetime,
        };
        let capacity = OptionFuture::from(source.as_ref().filter(|_| stage == Stage::Staging).map(ZoneClient::capacity)).await.transpose()?;
        let signature = signer.as_ref().ok().and_then(|signer| signer.obstacle(delegation, capacity.is_some_and(|capacity| capacity.is_signed)));
        let record = Move { signer: signer.as_ref().copied().unwrap_or(record.signer), lifetime, ..record };
        let Comparison { record, due, obstacles } = self.follow(&record, &observed, signer.is_ok() && signature.is_none()).await?;
        if !due.is_empty() {
            return Ok((record, Progress::Stage));
        }

        let until = if let Stage::Draining { until } = stage { until } else { None };
        let is_lasting = |obstacle: &DnsError| until.is_none_or(|until| until > *at) || matches!(obstacle, DnsError::Diverged { copies, .. } if copies.source.is_some());
        let obstacles = signature.into_iter().chain(obstacles).filter(is_lasting).collect_vec();
        let after = until.and_then(|until| Duration::try_from(until.duration_since(*at)).ok()).filter(|left| !left.is_zero());
        let (is_reached, is_missing) = (observed.is_reached(), source.is_none());
        let reason = match self.next(&record, observed, obstacles).await {
            Ok(next) if next.stage == Stage::Left => return Ok((next, Progress::Done)),
            Ok(next) => return Ok((next, Progress::Stage)),
            Err(reason) => reason,
        };
        let is_blocked = match &reason {
            DnsError::Protocol { .. } | DnsError::Unconfirmed { .. } | DnsError::Held { .. } => false,
            DnsError::Refused { .. } => true,
            DnsError::Unmovable { reasons, .. } => reasons.iter().any(|reason| !matches!(reason.kind(), ErrorKind::ResourceBusy | ErrorKind::TimedOut)),
            DnsError::Undelegated { .. } => self.parent.is_none() && !is_reached,
            DnsError::Provider(_) | DnsError::Unsupported { .. } | DnsError::Partial { .. } | DnsError::Diverged { .. } | DnsError::Missing { .. } => return Err(reason),
        };
        let reason = if is_missing { DnsError::Missing { zone: record.domain().to_owned(), source: Box::new(reason) } } else { reason };
        Ok((record, Progress::Wait { after, reason, is_blocked }))
    }

    async fn next(&self, record: &Move, observed: Observed<'_>, obstacles: Vec<DnsError>) -> Result<Move, DnsError> {
        let is_former = observed.is_former();
        let Observed { at, source, destination, delegation, shares, signer, referral } = observed;
        let movable = || obstacles.is_empty().ok_or_else(|| DnsError::Unmovable { zone: record.domain().to_owned(), reasons: obstacles });
        match record.stage {
            Stage::Staging => {
                signer?;
                movable()?;
                prove(&destination, record).await?;
                let lifetime = lifetime(&delegation, is_former, source.as_ref()).await?;
                Ok(Move { lifetime, stage: Stage::Delegating, ..record.clone() })
            }
            Stage::Delegating => match shares.destination? {
                Share::Part | Share::Whole => Ok(Move { stage: Stage::Draining { until: None }, ..record.clone() }),
                Share::None => {
                    signer?;
                    movable()?;
                    if let Some((parent, change)) = referral? {
                        prove(&destination, record).await?;
                        parent.send(&[change], None).await?;
                    }
                    Err(record.undelegated(delegation))
                }
            },
            Stage::Draining { until } => {
                referral?;
                movable()?;
                match (until, shares.destination?) {
                    (Some(until), Share::Whole) if until <= at => Ok(Move { attempted: Copies::default(), stage: Stage::Left, ..record.clone() }),
                    (Some(until), Share::Whole) => Err(DnsError::Held { zone: record.domain().to_owned(), kind: RecordType::NS, until }),
                    (None, Share::Whole) | (_, Share::Part | Share::None) => Err(record.undelegated(delegation)),
                }
            }
            Stage::Left => Ok(record.clone()),
        }
    }

    pub async fn withdraw(&self, record: Move) -> Result<Move, DnsError> {
        let (delegation, shares) = self.delegation(&record.zones).await?;
        let is_delegated = match record.stage {
            Stage::Draining { .. } | Stage::Left => true,
            Stage::Staging | Stage::Delegating => record.was_delegated || self.names_destination(&record).await? || shares.destination? != Share::None,
        };
        let (stage, lifetime) = if is_delegated {
            match (shares.source, self.find(&self.accounts.destination, &record.zones.destination).await?) {
                (_, None) => (Stage::Delegating, delegation.referral_lifetime().unwrap_or(record.lifetime)),
                (Ok(Share::Whole), former @ Some(_)) => (Stage::Delegating, lifetime(&delegation, true, former.as_ref()).await?),
                (Ok(Share::Part | Share::None) | Err(_), Some(_)) => (Stage::Staging, Duration::ZERO),
            }
        } else {
            (Stage::Left, record.lifetime)
        };
        Ok(Move { zones: record.zones.swapped(), was_delegated: is_delegated, attempted: record.attempted.swapped(), lifetime, stage, ..record })
    }

    async fn names_destination(&self, record: &Move) -> Result<bool, DnsError> {
        let Some(parent) = &self.parent else { return Ok(false) };
        let (rows, servers) = (referral(parent, record).await?, record.zones.destination.observed.servers()?);
        Ok(rows.iter().filter_map(|row| row.observed.content.set()).flat_map(name_servers).any(|server| servers.contains(server)))
    }

    // --- [RECORDS]

    pub async fn compare(&self, record: &Move) -> Result<Comparison, DnsError> {
        let (source, destination) = join(self.find(&self.accounts.source, &record.zones.source), self.find(&self.accounts.destination, &record.zones.destination)).await;
        let source = source?.ok_or_else(|| absent(&*self.accounts.source, &record.zones.source))?;
        let destination = destination?.ok_or_else(|| absent(&*self.accounts.destination, &record.zones.destination))?;
        record.compare(Copies { source: &source, destination: &destination }, false).await
    }

    pub async fn apply(&self, Comparison { record, due, .. }: &Comparison) -> Result<(), DnsError> {
        record.stage.directed(self.zone_clients(&record.zones)).destination.send(due, None).await.map(drop)
    }

    async fn difference(&self, record: &Move, observed: &Observed<'_>) -> Result<Comparison, DnsError> {
        let destination = &observed.destination;
        if let Some(source) = &observed.source {
            let keeps_deleted = observed.is_reached() && matches!(record.stage, Stage::Staging | Stage::Delegating);
            return record.compare(Copies { source, destination }, keeps_deleted).await;
        }
        let held = by_key(destination.contents().await?).into_values().filter_map(|rows| whole(&rows).ok()?).collect::<BTreeSet<_>>();
        let records = if held.is_empty() { record.records.clone() } else { held };
        Ok(Comparison { record: Move { records, attempted: Copies::default(), ..record.clone() }, due: Vec::new(), obstacles: Vec::new() })
    }

    async fn follow(&self, record: &Move, observed: &Observed<'_>, is_unsigned: bool) -> Result<Comparison, DnsError> {
        let comparison = self.difference(record, observed).await?;
        let is_due = match record.stage {
            Stage::Staging => observed.is_reached() || is_unsigned && comparison.obstacles.is_empty(),
            Stage::Delegating | Stage::Left => true,
            Stage::Draining { until } => until.is_none_or(|until| until > observed.at),
        };
        if !is_due {
            return Ok(Comparison { record: record.clone(), due: Vec::new(), ..comparison });
        }
        if comparison.due.is_empty() || comparison.record != *record {
            return Ok(comparison);
        }
        let rejection = match self.apply(&comparison).await {
            Ok(()) => None,
            Err(failure) if failure.is_rejected() => Some(failure),
            Err(failure) => return Err(failure),
        };
        let latest = self.difference(record, observed).await?;
        if latest.due != comparison.due {
            return Ok(latest);
        }
        let provider = record.stage.directed(self.accounts.each_ref()).destination.provider();
        let unlisted = || provider.refuse(latest.due.iter().map(|change| &change.key).format(", "), Refusal::State("it accepted the change and still lists what stood there before")).into();
        let refusal = rejection.unwrap_or_else(unlisted);
        Ok(Comparison { due: Vec::new(), obstacles: latest.obstacles.into_iter().chain([refusal]).collect(), ..latest })
    }

    // --- [OBSERVATIONS]

    async fn observe(&self, record: &Move) -> Result<Observed<'_>, DnsError> {
        let Copies { source: former, destination: next } = record.zones.each_ref();
        let (source, destination, delegation) = join3(self.find(&self.accounts.source, former), self.find(&self.accounts.destination, next), self.delegation(&record.zones)).await;
        let destination = destination?.ok_or_else(|| absent(&*self.accounts.destination, next))?;
        let (delegation, shares) = delegation?;
        let source = match source? {
            None if record.stage == Stage::Staging => return Err(absent(&*self.accounts.source, former)),
            source => source,
        };
        let referral = match record.stage {
            Stage::Staging | Stage::Left => Ok(None),
            Stage::Delegating | Stage::Draining { .. } => self.redelegation(record, &delegation.parent).await,
        };
        let at = Timestamp::now();
        let signer = record.signer.observe(&delegation, at);
        Ok(Observed { at, source, destination, delegation, shares, signer, referral })
    }

    async fn find(&self, provider: &Arc<dyn ZoneProvider>, zone: &Observation<Zone>) -> Result<Option<ZoneClient>, DnsError> {
        let id = &zone.identity.id;
        match provider.find(Lookup::Id(id)).await?.filter(|found| found.identity == zone.identity) {
            Some(found) => Ok(Some(self.zone_client(provider, found))),
            None => Ok(provider.verify_scope(id, zone.observed.account.as_deref(), None).await.map(|()| None)?),
        }
    }

    async fn delegation(&self, zones: &Copies<Observation<Zone>>) -> Result<(Delegation, Copies<Result<Share, DnsError>>), DnsError> {
        let zones = zones.each_ref().map(|zone| &zone.observed);
        zones.map(Zone::require_public).transpose()?;
        let delegation = Delegation::read(&self.resolver, &zones.source.domain).await?;
        let (source, destination) = join(delegation.share(&self.resolver, zones.source), delegation.share(&self.resolver, zones.destination)).await;
        Ok((delegation, Copies { source, destination }))
    }

    async fn redelegation(&self, record: &Move, enclosing: &Name) -> Result<Option<(&ZoneClient, RecordChange)>, DnsError> {
        let Some(parent) = &self.parent else { return Ok(None) };
        let Copies { source, destination } = record.zones.each_ref().map(|zone| &zone.observed);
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

    pub fn publisher(&self, record: &Move, zone: &Observation<Zone>) -> Result<ZoneClient, DnsError> {
        let Copies { source, destination } = self.zone_clients(&record.zones);
        let (own, mirror) = if source.is(zone) { (source, destination) } else { (destination, source) };
        own.is(zone).ok_or_else(|| DnsError::refused(&zone.observed, "it is neither copy of the moving zone"))?;
        Ok(ZoneClient { mirror: Some(Box::new(mirror)), ..own })
    }

    pub fn arrived(&self, record: &Move, publication: &Publication) -> Result<Publication, DnsError> {
        let publication = Publication { mirror: None, ..self.publisher(record, &record.zones.destination)?.aligned(publication)? };
        let is_copied = publication.stage == publications::Stage::Unsent && publication.attempted.is_none() && publication.former == publication.records;
        Ok(if is_copied { Publication { stage: publications::Stage::Served, ..publication } } else { publication })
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
        let signature = DelegationSigner::Absent.observe(&delegation, Timestamp::now())?.obstacle(&delegation, capacity.is_signed);
        Ok(signature.into_iter().chain(refused).collect())
    }
}

// --- [ABSENCE]

fn absent(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> DnsError {
    provider.provider().refuse(format_args!("zone {} of {}", zone.identity.id, zone.observed.domain), Refusal::Absent).into()
}

// --- [PROOFS]

async fn prove(destination: &ZoneClient, record: &Move) -> Result<(), DnsError> {
    let cuts = record.records.iter().map(RecordSet::key).filter(|key| key.kind == RecordType::NS).map(|key| &key.name).collect_vec();
    let is_answered = |key: &RecordKey| cuts.iter().all(|cut| !cut.zone_of(&key.name) || **cut == key.name && [RecordType::DS, RecordType::NS].contains(&key.kind));
    let expected = record.records.iter().filter(|set| is_answered(set.key())).cloned().map(Expectation::Published).collect();
    let unproven = destination.propagation(expected).await?.into_iter().filter(|proof| !proof.is_proven()).collect_vec();
    unproven.is_empty().ok_or_else(|| DnsError::Unconfirmed { zone: destination.zone.observed.domain.clone(), unproven, source: None })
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
