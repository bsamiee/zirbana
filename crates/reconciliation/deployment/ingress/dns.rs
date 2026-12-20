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
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_document::dns::Zone;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::{Domain, Name};
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::dns::{Authority, BoundZone, ChangeId, Observation, Plan, RData, RecordSet, RecordType, Ttl, observe, propagation, resume, withdrawal};
use zirbana_vendors::edge;
use zirbana_vendors::VendorsError;

use crate::DeploymentError;

// --- [EVIDENCE] -------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Intent {
    authority: Observation,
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
    pub authority: Observation,
    pub records: Vec<RecordSet>,
}

// --- [PUBLICATION] ----------------------------------------------------------------------

pub(super) enum Destination<'addresses> {
    Direct { origins: &'addresses [IpAddr], ttl: Option<NonZero<u32>> },
    Records(Vec<RecordSet>),
}

pub(super) async fn published(
    (project, owner): (&Project, &Id<{ Kind::Machine }>),
    (host, zone): (&Domain, &Zone),
    target: Destination<'_>,
    claim: &mut Claim<'_>,
    revision: Revision,
    accounts: &Accounts,
    within: Duration,
) -> Result<(), DeploymentError> {
    let id = OperationId { revision, action: OperationAction::Publish, target: OperationTarget::Route(host.clone()) };
    let current = claim.state().journal().get(&id);
    if let Some(OperationOutcome::Rejected { reason }) = current.and_then(Operation::outcome) {
        return Err(super::refused(owner.name(), format!("the DNS publication for {host} was rejected: {reason}")));
    }
    let bound = BoundZone::connect(zone, accounts).await?;
    let observed = bound.observation();
    let external = matches!(zone, Zone::External { .. });
    let held = claim
        .state()
        .journal()
        .latest_where(&id.target, |key, operation| {
            key != &id && matches!(key.action, OperationAction::Publish | OperationAction::Retire) && operation.outcome() == Some(&OperationOutcome::Applied)
        })
        .filter(|(key, _)| key.action == OperationAction::Publish)
        .map(|(_, operation)| operation.receipts());
    let previous = match held {
        None => Vec::new(),
        Some(receipts) => {
            let (prior, desired) = recorded(receipts, owner.name(), host)?;
            prior
                .authority
                .same_authority(observed)
                .then_some(desired)
                .ok_or_else(|| super::refused(owner.name(), format!("the DNS authority for {host} differs from the recorded owner")))?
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
        Some(Evidence::Intent(intent)) if intent.authority.same_authority(observed) && intent.desired == desired =>
            OptionFuture::from((!external).then(|| bound.diff(&project_id, &intent.previous, &desired, true))).await.transpose()?,
        Some(_) => return Err(super::refused(owner.name(), format!("the pending DNS publication for {host} has a different authority or destination"))),
        None => {
            let planned = OptionFuture::from((!external).then(|| bound.diff(&project_id, &previous, &desired, false))).await.transpose()?;
            let evidence = Evidence::Intent(Intent { authority: observed.clone(), previous, desired: desired.clone() });
            claim.dispatch(&id, Timestamp::now(), Some(owner.clone()), NativeReceipt::Route { state: serde_json::to_value(&evidence)? }).await?;
            planned
        }
    };
    let changes = match proposal {
        Some(proposal) if !proposal.edits().is_empty() && !settled => changes(bound.apply(&proposal).await, claim, &id).await?,
        Some(proposal) if !proposal.edits().is_empty() => return Err(super::refused(owner.name(), format!("the settled DNS publication for {host} has drifted"))),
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
            evidence.ready().then_some(Some(())).ok_or_else(|| super::refused(owner.name(), format!("authoritative DNS has not confirmed {}: {evidence:?}", record.key())))
        })
        .await?;
    }
    claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(())
}

// --- [RETIREMENT] -----------------------------------------------------------------------

pub(crate) fn obsolete<'state>(
    state: &'state Snapshot,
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
                match authority.authority {
                    Authority::External => Ok(None),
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

    fn dispatched(&self, state: &Snapshot) -> Result<bool, DeploymentError> {
        let prior = state.journal().get(&self.operation);
        if let Some(outcome) = prior.and_then(Operation::outcome) {
            return Err(super::refused(self.owner.name(), format!("the DNS retirement for {} is already settled ({outcome:?})", self.host()?)));
        }
        match prior.and_then(|held| held.receipts().first()).map(decode).transpose()?.flatten() {
            Some(Evidence::Intent(intent)) if intent.authority.same_authority(&self.authority) && intent.previous == self.records && intent.desired.is_empty() => Ok(true),
            Some(_) => Err(super::refused(self.owner.name(), format!("the recorded DNS retirement differs for {}", self.host()?))),
            None => Ok(false),
        }
    }

    pub(crate) async fn proposal(&self, named: &Environment, docker: &Docker, project: &Project, accounts: &Accounts, state: &Snapshot) -> Result<Plan, DeploymentError> {
        let host = self.host()?;
        (!super::active_public(docker, project, host).await?).then_some(()).ok_or_else(|| super::refused(self.owner.name(), format!("the proxy still routes {host}")))?;
        let zone = self.zone(named)?;
        let dispatched = self.dispatched(state)?;
        let bound = BoundZone::connect(zone, accounts).await?;
        let proposed = bound.diff(&project.to_string(), &self.records, &[], dispatched).await?;
        proposed.observation().same_authority(&self.authority).then_some(proposed).ok_or_else(|| super::refused(self.owner.name(), format!("the DNS authority differs for {host}")))
    }

    pub(crate) async fn remove(
        &self,
        (named, project): (&Environment, &Project),
        proposal: Plan,
        accounts: &Accounts,
        claim: &mut Claim<'_>,
        within: Duration,
    ) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let zone = self.zone(named)?;
        let id = &self.operation;
        let authority = proposal.observation().clone();
        if !self.dispatched(claim.state())? {
            let before = NativeReceipt::Route { state: serde_json::to_value(Evidence::Intent(Intent { authority: self.authority.clone(), previous: self.records.clone(), desired: Vec::new() }))? };
            claim.dispatch(id, Timestamp::now(), Some(self.owner.clone()), before).await?;
        }
        let changes = changes(proposal.apply(accounts).await, claim, id).await?;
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
                Ok(absent.withdrawn().then_some(()))
            })
            .await?;
        }
        let remaining = resume(zone, accounts, &project.to_string(), &self.records, &[]).await?;
        (remaining.observation().same_authority(&self.authority) && remaining.edits().is_empty())
            .then_some(())
            .ok_or_else(|| super::refused(self.owner.name(), format!("DNS still serves retained records for {host}")))?;
        retire_cache(zone, &authority, host, &project.to_string(), &self.records, accounts).await?;
        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
        Ok(())
    }

    fn zone<'environment>(&self, named: &'environment Environment) -> Result<&'environment Zone, DeploymentError> { authority_zone(named, &self.authority) }
}

pub(crate) async fn repair(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    claim: &mut Claim<'_>,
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
    if operation.action == OperationAction::Retire && matches!(authority.authority, Authority::External) {
        return Ok(false);
    }
    let already_observed = matches!(entry.receipts().last().map(decode).transpose()?.flatten(), Some(Evidence::Published { .. }));
    let zone = authority_zone(named, &authority)?;
    let current = match authority.authority {
        Authority::External => observe(zone, accounts).await?,
        _ => {
            let plan = resume(zone, accounts, &project.to_string(), &previous, &desired).await?;
            if !plan.edits().is_empty() { return Ok(false) }
            plan.observation().clone()
        }
    };
    if !current.same_authority(&authority) {
        return Ok(false);
    }
    let deadline = super::observation_deadline(within)?;
    match operation.action {
        OperationAction::Publish => {
            for record in &desired {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !propagation(&current, record, remaining).await?.ready() { return Ok(false) }
            }
            if !already_observed { claim.receive(operation, NativeReceipt::Route { state: serde_json::to_value(Evidence::Published { desired, changes: Vec::new() })? }).await? }
            claim.finish(operation, OperationOutcome::Applied, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        OperationAction::Retire => {
            for record in &previous {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !withdrawal(&current, record, remaining).await?.withdrawn() { return Ok(false) }
            }
            retire_cache(zone, &current, host, &project.to_string(), &previous, accounts).await?;
            claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        _ => Ok(false),
    }
}

async fn retire_cache(zone: &Zone, authority: &Observation, host: &Domain, owner: &str, records: &[RecordSet], accounts: &Accounts) -> Result<(), DeploymentError> {
    match &authority.authority {
        Authority::Cloudflare { .. } if records.iter().filter(|set| set.is_proxied()).flat_map(RecordSet::values).any(|value| {
            matches!(value, RData::CNAME(target) if target.0.to_ascii().ends_with(".cfargotunnel.com."))
        }) => {
            let selected = accounts.scope(zone.credential_scope());
            let client = edge::Client::connect(authority, &selected)?;
            let name = zirbana_vendors::dns::Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
            client.cache(&name, owner, edge::Cache::Retire).await?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn authority_zone<'environment>(named: &'environment Environment, authority: &Observation) -> Result<&'environment Zone, DeploymentError> {
    named
        .zone
        .iter()
        .chain(named.routes.iter().filter_map(|route| route.zone.as_ref()))
        .filter(|zone| matches_authority(zone, authority))
        .all_equal_value()
        .map_err(|_| super::refused(named.id.name(), format!("retain one declaration for DNS authority {}", authority.domain)))
}

fn matches_authority(zone: &Zone, authority: &Observation) -> bool {
    zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.domain)
        && match (zone, &authority.authority) {
            (Zone::External { .. }, Authority::External) | (Zone::Digitalocean(_), Authority::Digitalocean) => true,
            (Zone::Cloudflare(zone), Authority::Cloudflare { account, .. }) => zone.account.as_deref().is_none_or(|expected| expected == account.as_str()),
            (Zone::Aws(zone), Authority::Aws { zone: hosted }) => zone.hosted_zone.strip_prefix("/hostedzone/").unwrap_or(&zone.hosted_zone) == hosted.as_str(),
            (Zone::Google(zone), Authority::Google { project, zone: managed, native_id }) => {
                zone.project == *project && (zone.managed_zone == *managed || native_id.is_some_and(|id| zone.managed_zone == id.to_string()))
            }
            (Zone::Azure(zone), Authority::Azure { resource }) => {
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

async fn changes(
    result: Result<zirbana_vendors::dns::Receipt, VendorsError>,
    claim: &mut Claim<'_>,
    id: &OperationId,
) -> Result<Vec<ChangeId>, DeploymentError> {
    match result {
        Ok(receipt) => Ok(receipt.changes),
        Err(VendorsError::Partial { completed, source }) => {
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

fn addresses(host: &Domain, zone: &Zone, origins: &[IpAddr], ttl: Option<NonZero<u32>>, previous: &[RecordSet], owner: &Name) -> Result<Vec<RecordSet>, DeploymentError> {
    let name = zirbana_vendors::dns::Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
    let groups: BTreeMap<RecordType, Vec<RData>> = origins.iter().copied().map(RData::from).into_group_map_by(RData::record_type).into_iter().collect();
    groups
        .into_iter()
        .map(|(kind, values)| {
            let ttl = ttl
                .map(|value| Ttl::Seconds(value.get()))
                .or_else(|| previous.iter().find(|set| set.key().kind == kind).map(RecordSet::ttl))
                .or_else(|| matches!(zone, Zone::Cloudflare(_) | Zone::External { .. }).then_some(Ttl::Automatic))
                .ok_or_else(|| super::refused(owner, format!("new {kind} records for {host} require a DNS TTL")))?;
            RecordSet::new(name.clone(), ttl, values).map_err(DeploymentError::from)
        })
        .collect()
}
