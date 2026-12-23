use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::names::{Domain, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Id, Kind};
use zirbana_dns::{ChangeId, DnsError, RData, RecordPlan, RecordSet, RecordType, Ttl, Zone, ZoneIdentity, propagation, withdrawal};
use zirbana_docker::{Docker, Project};
use zirbana_edge::cache_rules::cloudflare::CacheRules;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::record::Deployed;

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Intent {
    authority: Zone,
    previous: Vec<RecordSet>,
    desired: Vec<RecordSet>,
}

#[derive(Serialize, Deserialize)]
enum Evidence {
    Intent(Intent),
    Partial(Vec<ChangeId>),
    Published { desired: Vec<RecordSet>, changes: Vec<ChangeId> },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsRetirement {
    pub published: OperationId,
    pub operation: OperationId,
    pub owner: Id<{ Kind::Machine }>,
    pub authority: Zone,
    pub records: Vec<RecordSet>,
}

// --- [PUBLICATION] ---------------------------------------------------------------------

pub(super) enum Destination<'addresses> {
    Direct { origins: &'addresses [IpAddr], ttl: Option<NonZero<u32>> },
    Records(Vec<RecordSet>),
}

pub(super) async fn published(
    (project, owner): (&Project, &Id<{ Kind::Machine }>),
    (host, zone): (&Domain, &DnsZone),
    target: Destination<'_>,
    claim: &mut Claim<'_, Deployed>,
    revision: Revision,
    accounts: &Accounts,
    within: Duration,
) -> Result<(), DeploymentError> {
    let id = OperationId { revision, action: OperationAction::Publish, target: OperationTarget::Route(host.clone()) };
    let current = claim.state().journal().get(&id);
    if let Some(OperationOutcome::Rejected { reason }) = current.and_then(Operation::outcome) {
        return Err(super::refused(owner.name(), format!("the DNS publication for {host} was rejected: {reason}")));
    }
    let bound = accounts.zone_client(zone).await?;
    let observed = bound.zone();
    let external = matches!(zone, DnsZone::External { .. });
    let held = claim
        .state()
        .journal()
        .latest_where(&id.target, |key, operation| key != &id && matches!(key.action, OperationAction::Publish | OperationAction::Retire) && operation.outcome() == Some(&OperationOutcome::Applied))
        .filter(|(key, _)| key.action == OperationAction::Publish)
        .map(|(_, operation)| operation.receipts());
    let previous = match held {
        None => Vec::new(),
        Some(receipts) => {
            let (prior, desired) = recorded(receipts, owner.name(), host)?;
            prior.authority.is_same(observed).then_some(desired).ok_or_else(|| super::refused(owner.name(), format!("the DNS authority for {host} differs from the recorded owner")))?
        }
    };
    let desired = match target {
        Destination::Direct { origins, ttl } => addresses(host, zone, origins, ttl, &previous, owner.name())?,
        Destination::Records(records) => records,
    };
    let settled = current.and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
    let published = matches!(current.and_then(|operation| operation.receipts().last()).map(decode).transpose()?.flatten(), Some(Evidence::Published { .. }));
    let saved = current.and_then(|operation| operation.receipts().first()).map(decode).transpose()?.flatten();
    let project_id = project.to_string();
    let proposal = match saved {
        Some(Evidence::Intent(intent)) if intent.authority.is_same(observed) && intent.desired == desired =>
            OptionFuture::from((!external).then(|| bound.plan(&project_id, &intent.previous, &desired, true))).await.transpose()?,
        Some(_) => return Err(super::refused(owner.name(), format!("the pending DNS publication for {host} has a different authority or destination"))),
        None => {
            let planned = OptionFuture::from((!external).then(|| bound.plan(&project_id, &previous, &desired, false))).await.transpose()?;
            let evidence = Evidence::Intent(Intent { authority: observed.clone(), previous, desired: desired.clone() });
            claim.dispatch(&id, Timestamp::now(), Some(owner.clone()), NativeReceipt::Route { state: serde_json::to_value(&evidence)? }).await?;
            planned
        }
    };
    let changes = match proposal {
        Some(proposal) if !proposal.changes().is_empty() && !settled => changes(bound.apply(&proposal).await, claim, &id).await?,
        Some(proposal) if !proposal.changes().is_empty() => return Err(super::refused(owner.name(), format!("the settled DNS publication for {host} has drifted"))),
        _ => Vec::new(),
    };
    if !published || !changes.is_empty() {
        let published_route = Evidence::Published { desired: desired.clone(), changes };
        claim.receive(&id, NativeReceipt::Route { state: serde_json::to_value(&published_route)? }).await?;
    }
    let deadline = super::observation_deadline(within)?;
    for record in &desired {
        super::observe_until(deadline, async || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let evidence = propagation(observed, record, remaining).await?;
            evidence.is_published().then_some(Some(())).ok_or_else(|| super::refused(owner.name(), format!("authoritative DNS has not confirmed {}: {evidence:?}", record.key())))
        })
        .await?;
    }
    claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(())
}

// --- [RETIREMENT] ----------------------------------------------------------------------

pub(crate) fn obsolete<'state>(
    state: &'state Snapshot<Deployed>,
    declared: &BTreeSet<Domain>,
    revision: Revision,
) -> impl Iterator<Item = (&'state Domain, Result<Option<DnsRetirement>, DeploymentError>)> + use<'state> {
    let latest = state
        .journal()
        .iter()
        .filter_map(|(id, record)| match (&id.target, id.action, record.outcome()) {
            (OperationTarget::Route(domain), OperationAction::Publish | OperationAction::Retire, Some(OperationOutcome::Applied)) if !declared.contains(domain) => Some((domain, (id, record))),
            _ => None,
        })
        .into_grouping_map()
        .reduce(|held, _, candidate| if (candidate.1.at(), candidate.0.revision) > (held.1.at(), held.0.revision) { candidate } else { held });
    latest.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).filter_map(move |(domain, (published, record))| match published.action {
        OperationAction::Publish => Some((
            domain,
            (|| {
                let owner = record
                    .machine()
                    .cloned()
                    .ok_or_else(|| DeploymentError::Destination { name: domain.to_string(), reason: "the recorded publication does not name its ingress machine".to_owned() })?;
                let (Intent { authority, .. }, records) = recorded(record.receipts(), owner.name(), domain)?;
                match authority.identity {
                    ZoneIdentity::External => Ok(None),
                    _ => {
                        let operation = state
                            .journal()
                            .unsettled_for(&published.target, OperationAction::Retire)
                            .map_or_else(|| OperationId { revision, action: OperationAction::Retire, target: published.target.clone() }, |(id, _)| id.clone());
                        Ok(Some(DnsRetirement { published: published.clone(), operation, owner, authority, records }))
                    }
                }
            })(),
        )),
        _ => None,
    })
}

impl DnsRetirement {
    pub(crate) fn host(&self) -> Result<&Domain, DeploymentError> {
        match &self.published.target {
            OperationTarget::Route(host) => Ok(host),
            _ => Err(super::refused(self.owner.name(), "DNS retirement requires an original publication")),
        }
    }

    fn dispatched(&self, state: &Snapshot<Deployed>) -> Result<bool, DeploymentError> {
        let prior = state.journal().get(&self.operation);
        if let Some(outcome) = prior.and_then(Operation::outcome) {
            return Err(super::refused(self.owner.name(), format!("the DNS retirement for {} is already settled ({outcome:?})", self.host()?)));
        }
        match prior.and_then(|held| held.receipts().first()).map(decode).transpose()?.flatten() {
            Some(Evidence::Intent(intent)) if intent.authority.is_same(&self.authority) && intent.previous == self.records && intent.desired.is_empty() => Ok(true),
            Some(_) => Err(super::refused(self.owner.name(), format!("the recorded DNS retirement differs for {}", self.host()?))),
            None => Ok(false),
        }
    }

    pub(crate) async fn proposal(&self, named: &Environment, docker: &Docker, project: &Project, accounts: &Accounts, state: &Snapshot<Deployed>) -> Result<RecordPlan, DeploymentError> {
        let host = self.host()?;
        (!super::active_public(docker, project, host).await?).then_some(()).ok_or_else(|| super::refused(self.owner.name(), format!("the proxy still routes {host}")))?;
        let zone = self.zone(named)?;
        let dispatched = self.dispatched(state)?;
        let bound = accounts.zone_client(zone).await?;
        let proposed = bound.plan(&project.to_string(), &self.records, &[], dispatched).await?;
        proposed.zone().is_same(&self.authority).then_some(proposed).ok_or_else(|| super::refused(self.owner.name(), format!("the DNS authority differs for {host}")))
    }

    pub(crate) async fn remove(
        &self,
        (named, project): (&Environment, &Project),
        proposal: RecordPlan,
        accounts: &Accounts,
        claim: &mut Claim<'_, Deployed>,
        within: Duration,
    ) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let zone = self.zone(named)?;
        let id = &self.operation;
        let authority = proposal.zone().clone();
        if !self.dispatched(claim.state())? {
            let before = NativeReceipt::Route { state: serde_json::to_value(Evidence::Intent(Intent { authority: self.authority.clone(), previous: self.records.clone(), desired: Vec::new() }))? };
            claim.dispatch(id, Timestamp::now(), Some(self.owner.clone()), before).await?;
        }
        let bound = accounts.zone_client(zone).await?;
        let changes = changes(bound.apply(&proposal).await, claim, id).await?;
        match changes.as_slice() {
            [] => (),
            [_, ..] => {
                let receipt = NativeReceipt::Route { state: serde_json::to_value(Evidence::Published { desired: Vec::new(), changes })? };
                claim.receive(id, receipt).await?;
            }
        }
        let deadline = super::observation_deadline(within)?;
        for old in &self.records {
            super::observe_until(deadline, async || {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let absent = withdrawal(&authority, old, remaining).await?;
                Ok(absent.is_withdrawn().then_some(()))
            })
            .await?;
        }
        let remaining = bound.plan(&project.to_string(), &self.records, &[], true).await?;
        (remaining.zone().is_same(&self.authority) && remaining.changes().is_empty())
            .then_some(())
            .ok_or_else(|| super::refused(self.owner.name(), format!("DNS still serves retained records for {host}")))?;
        retire_cache(zone, &authority, host, &project.to_string(), &self.records, accounts).await?;
        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
        Ok(())
    }

    fn zone<'environment>(&self, named: &'environment Environment) -> Result<&'environment DnsZone, DeploymentError> { authority_zone(named, &self.authority) }
}

pub(crate) async fn repair(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    claim: &mut Claim<'_, Deployed>,
    operation: &OperationId,
    within: Duration,
) -> Result<bool, DeploymentError> {
    let OperationTarget::Route(host) = &operation.target else { return Ok(false) };
    if !matches!(operation.action, OperationAction::Publish | OperationAction::Retire) {
        return Ok(false);
    }
    let Some(entry) = claim.state().journal().get(operation).filter(|entry| entry.outcome().is_none()) else { return Ok(false) };
    if entry.receipts().is_empty() {
        let reason = "DNS reconciliation stopped before recording a change".to_owned();
        claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
        return Ok(true);
    }
    let Some(Evidence::Intent(Intent { authority, previous, desired })) = entry.receipts().first().map(decode).transpose()?.flatten() else { return Ok(false) };
    if operation.action == OperationAction::Retire && matches!(authority.identity, ZoneIdentity::External) {
        return Ok(false);
    }
    let already_observed = matches!(entry.receipts().last().map(decode).transpose()?.flatten(), Some(Evidence::Published { .. }));
    let zone = authority_zone(named, &authority)?;
    let bound = accounts.zone_client(zone).await?;
    let current = bound.zone();
    if !current.is_same(&authority) {
        return Ok(false);
    }
    let external = matches!(authority.identity, ZoneIdentity::External);
    let owner = project.to_string();
    if !external && !bound.plan(&owner, &previous, &desired, true).await?.changes().is_empty() {
        let untouched = operation.action == OperationAction::Publish && bound.plan(&owner, &previous, &previous, true).await?.changes().is_empty();
        return if untouched { rejected(claim, operation).await } else { Ok(false) };
    }
    let deadline = super::observation_deadline(within)?;
    match operation.action {
        OperationAction::Publish => {
            for record in &desired {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !propagation(current, record, remaining).await?.is_published() {
                    return if external { rejected(claim, operation).await } else { Ok(false) };
                }
            }
            if !already_observed {
                claim.receive(operation, NativeReceipt::Route { state: serde_json::to_value(Evidence::Published { desired, changes: Vec::new() })? }).await?
            }
            claim.finish(operation, OperationOutcome::Applied, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        OperationAction::Retire => {
            for record in &previous {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !withdrawal(current, record, remaining).await?.is_withdrawn() {
                    return Ok(false);
                }
            }
            retire_cache(zone, current, host, &owner, &previous, accounts).await?;
            claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        _ => Ok(false),
    }
}

async fn rejected(claim: &mut Claim<'_, Deployed>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let reason = "the zone serves the records from before this release".to_owned();
    claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
    Ok(true)
}

async fn retire_cache(zone: &DnsZone, authority: &Zone, host: &Domain, owner: &str, records: &[RecordSet], accounts: &Accounts) -> Result<(), DeploymentError> {
    match &authority.identity {
        ZoneIdentity::Cloudflare { zone: remote, .. }
            if records.iter().filter(|set| set.is_proxied()).flat_map(RecordSet::values).any(|value| matches!(value, RData::CNAME(target) if target.0.to_ascii().ends_with(".cfargotunnel.com."))) =>
        {
            let rules = CacheRules::new(accounts.scope(zone.credential_scope()).cloudflare(zone.id())?, remote.clone());
            rules.delete(host.as_ref(), owner).await?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn authority_zone<'environment>(named: &'environment Environment, authority: &Zone) -> Result<&'environment DnsZone, DeploymentError> {
    named
        .zone
        .iter()
        .chain(named.routes.iter().filter_map(|route| route.zone.as_ref()))
        .filter(|zone| matches_authority(zone, authority))
        .all_equal_value()
        .map_err(|_| super::refused(named.id.name(), format!("retain one declaration for DNS authority {}", authority.domain)))
}

fn matches_authority(zone: &DnsZone, authority: &Zone) -> bool {
    zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.domain)
        && match (zone, &authority.identity) {
            (DnsZone::External { .. }, ZoneIdentity::External) | (DnsZone::Digitalocean(_), ZoneIdentity::Digitalocean) => true,
            (DnsZone::Cloudflare(zone), ZoneIdentity::Cloudflare { account, .. }) => zone.account.as_deref().is_none_or(|expected| expected == account.as_str()),
            (DnsZone::Aws(zone), ZoneIdentity::Route53 { zone: hosted }) => zone.hosted_zone.strip_prefix("/hostedzone/").unwrap_or(&zone.hosted_zone) == hosted.as_str(),
            (DnsZone::Google(zone), ZoneIdentity::CloudDns { project, zone: managed, id }) =>
                zone.project == *project && (zone.managed_zone == *managed || id.is_some_and(|id| zone.managed_zone == id.to_string())),
            (DnsZone::Azure(zone), ZoneIdentity::AzureDns { resource }) => {
                let expected = format!("/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Network/dnsZones/{}", zone.subscription, zone.resource_group, zone.id.domain);
                resource.eq_ignore_ascii_case(&expected)
            }
            _ => false,
        }
}

fn recorded(receipts: &[NativeReceipt], owner: &Name, domain: &Domain) -> Result<(Intent, Vec<RecordSet>), DeploymentError> {
    let [first, .., last] = receipts else {
        return Err(super::refused(owner, format!("the DNS publication for {domain} has incomplete evidence")));
    };
    match (decode(first)?, decode(last)?) {
        (Some(Evidence::Intent(intent)), Some(Evidence::Published { desired, .. })) => Ok((intent, desired)),
        _ => Err(super::refused(owner, format!("the recorded DNS evidence for {domain} disagrees with publication"))),
    }
}

async fn changes(result: Result<Vec<ChangeId>, DnsError>, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<Vec<ChangeId>, DeploymentError> {
    match result {
        Ok(changes) => Ok(changes),
        Err(DnsError::Partial { completed, source }) => {
            claim.receive(id, NativeReceipt::Route { state: serde_json::to_value(Evidence::Partial(completed))? }).await?;
            Err((*source).into())
        }
        Err(source) => Err(source.into()),
    }
}

fn decode(receipt: &NativeReceipt) -> Result<Option<Evidence>, serde_path_to_error::Error<serde_json::Error>> {
    match receipt {
        NativeReceipt::Route { state } => serde_path_to_error::deserialize(state).map(Some),
        _ => Ok(None),
    }
}

fn addresses(host: &Domain, zone: &DnsZone, origins: &[IpAddr], ttl: Option<NonZero<u32>>, previous: &[RecordSet], owner: &Name) -> Result<Vec<RecordSet>, DeploymentError> {
    let name = zirbana_dns::Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
    let groups: BTreeMap<RecordType, Vec<RData>> = origins.iter().copied().map(RData::from).into_group_map_by(RData::record_type).into_iter().collect();
    groups
        .into_iter()
        .map(|(kind, values)| {
            let ttl = ttl
                .map(|value| Ttl::Seconds(value.get()))
                .or_else(|| previous.iter().find(|set| set.key().kind == kind).map(RecordSet::ttl))
                .or_else(|| matches!(zone, DnsZone::Cloudflare(_) | DnsZone::External { .. }).then_some(Ttl::Automatic))
                .ok_or_else(|| super::refused(owner, format!("new {kind} records for {host} require a DNS TTL")))?;
            RecordSet::new(name.clone(), ttl, values).map_err(DeploymentError::from)
        })
        .collect()
}
