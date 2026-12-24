use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::names::{Domain, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Operation, Progress};
use zirbana_dns::DnsError;
use zirbana_dns::changes::RecordPlan;
use zirbana_dns::propagation::propagation;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_docker::{Docker, Project};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::dns::chooses_ttl;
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
    Published {
        desired: Vec<RecordSet>,
        #[serde(default)]
        operations: Vec<Operation>,
    },
    Partial {
        completed: usize,
        operations: Vec<Operation>,
    },
}

impl Evidence {
    fn operations(&self) -> &[Operation] {
        match self {
            Self::Published { operations, .. } | Self::Partial { operations, .. } => operations,
            Self::Intent(_) => &[],
        }
    }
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
    let deadline = super::observation_deadline(within)?;
    let publication = OperationId { revision, action: OperationAction::Publish, target: OperationTarget::Route(host.clone()) };
    let bound = accounts.zone_client(zone).await?;
    let observed = bound.zone();
    let external = matches!(zone, DnsZone::External { .. });
    let project_id = project.to_string();
    let unfinished = claim.state().journal().unsettled_for(&publication.target, publication.action).filter(|(prior, _)| *prior != &publication).map(|(prior, _)| prior.clone());
    for id in unfinished.into_iter().chain([publication]) {
        let journal = claim.state().journal();
        let current = journal.get(&id);
        if let Some(OperationOutcome::Rejected { reason }) = current.and_then(|operation| operation.outcome()) {
            return Err(super::refused(owner.name(), format!("the DNS publication for {host} was rejected: {reason}")));
        }
        let saved = current.and_then(|operation| operation.receipts().first()).map(decode).transpose()?.flatten();
        let unchanged = || super::refused(owner.name(), format!("the pending DNS publication for {host} has a different authority or destination"));
        let (previous, accepted) = match saved {
            Some(Evidence::Intent(intent)) if intent.authority.is_same(observed) => (intent.previous, Some(intent.desired)),
            Some(_) => return Err(unchanged()),
            None => {
                let held = journal.latest_where(&id.target, |key, entry| {
                    key != &id && matches!(key.action, OperationAction::Publish | OperationAction::Retire) && entry.outcome() == Some(&OperationOutcome::Applied)
                });
                let previous = match held.filter(|(key, _)| key.action == OperationAction::Publish) {
                    None => Vec::new(),
                    Some((_, operation)) => {
                        let (prior, desired) = recorded(operation.receipts(), owner.name(), host)?;
                        prior.authority.is_same(observed).then_some(desired).ok_or_else(|| super::refused(owner.name(), format!("the DNS authority for {host} differs from the recorded owner")))?
                    }
                };
                (previous, None)
            }
        };
        let desired = match &target {
            Destination::Direct { origins, ttl } => addresses(host, zone, origins, *ttl, &previous, owner.name())?,
            Destination::Records(records) => records.clone(),
        };
        let settled = current.and_then(|operation| operation.outcome()) == Some(&OperationOutcome::Applied);
        let last = current.and_then(|operation| operation.receipts().last()).map(decode).transpose()?.flatten();
        if !settled {
            wait(&bound, last.as_ref().map_or(&[], Evidence::operations), deadline).await?;
        }
        let pending = accepted.as_ref().unwrap_or(&desired);
        let proposal = OptionFuture::from((!external).then(|| bound.plan(&project_id, &previous, pending, accepted.is_some()))).await.transpose()?;
        let changes = proposal.filter(|plan| !plan.changes().is_empty());
        if pending != &desired && (id.revision == revision || changes.is_some() || external) {
            return Err(unchanged());
        }
        if accepted.is_none() {
            let evidence = Evidence::Intent(Intent { authority: observed.clone(), previous: previous.clone(), desired: desired.clone() });
            claim.dispatch(&id, Timestamp::now(), Some(owner.clone()), NativeReceipt::Route { state: serde_json::to_value(&evidence)? }).await?;
        }
        (changes.is_none() || !settled).ok_or_else(|| super::refused(owner.name(), format!("the settled DNS publication for {host} has drifted")))?;
        match changes {
            Some(plan) => apply(&bound, Some(&plan), claim, &id, pending, deadline).await?,
            None if !matches!(last, Some(Evidence::Published { .. })) => apply(&bound, None, claim, &id, pending, deadline).await?,
            None => (),
        }
        confirm(observed, &previous, pending, owner.name(), deadline).await?;
        claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?;
    }
    Ok(())
}

async fn confirm(authority: &Zone, previous: &[RecordSet], desired: &[RecordSet], owner: &Name, deadline: Instant) -> Result<(), DeploymentError> {
    for (record, withdraw) in answers(previous, desired) {
        super::observe_until(deadline, async || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let evidence = propagation(authority, record, remaining).await?;
            let reached = if withdraw { evidence.is_withdrawn() } else { evidence.is_published() };
            reached.then_some(Some(())).ok_or_else(|| super::refused(owner, format!("authoritative DNS has not confirmed {}: {evidence:?}", record.key())))
        })
        .await?;
    }
    Ok(())
}

fn answers<'sets>(previous: &'sets [RecordSet], desired: &'sets [RecordSet]) -> impl Iterator<Item = (&'sets RecordSet, bool)> {
    let addresses = |set: &RecordSet| !set.is_proxied() && set.values().iter().all(|data| data.ip_addr().is_some());
    let retired = previous.iter().filter(move |set| addresses(set) && desired.iter().all(|new| addresses(new) && new.key() != set.key()));
    desired.iter().map(|set| (set, false)).chain(retired.map(|set| (set, true)))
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
        .reduce(|held, _, candidate| if candidate.1.sequence() > held.1.sequence() { candidate } else { held });
    latest.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).filter_map(move |(domain, (published, record))| match published.action {
        OperationAction::Publish => Some((
            domain,
            (|| {
                let owner = record
                    .machine()
                    .cloned()
                    .ok_or_else(|| DeploymentError::Destination { name: domain.to_string(), reason: "the recorded publication does not name its ingress machine".to_owned() })?;
                let (Intent { authority, .. }, records) = recorded(record.receipts(), owner.name(), domain)?;
                match authority.provider {
                    None => Ok(None),
                    Some(_) => {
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
        if let Some(outcome) = prior.and_then(|operation| operation.outcome()) {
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
        let dispatched = self.dispatched(state)?;
        let (_, bound) = serving(named, accounts, &self.authority).await?;
        let last = state.journal().get(&self.operation).and_then(|entry| entry.receipts().last()).map(decode).transpose()?.flatten();
        finished(&bound, last.as_ref().map_or(&[], Evidence::operations)).await?.ok_or_else(|| super::refused(self.owner.name(), format!("the DNS provider is still withdrawing {host}")))?;
        Ok(bound.plan(&project.to_string(), &self.records, &[], dispatched).await?)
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
        let id = &self.operation;
        if !self.dispatched(claim.state())? {
            let before = NativeReceipt::Route { state: serde_json::to_value(Evidence::Intent(Intent { authority: self.authority.clone(), previous: self.records.clone(), desired: Vec::new() }))? };
            claim.dispatch(id, Timestamp::now(), Some(self.owner.clone()), before).await?;
        }
        let (zone, bound) = serving(named, accounts, &self.authority).await?;
        let deadline = super::observation_deadline(within)?;
        apply(&bound, Some(&proposal), claim, id, &[], deadline).await?;
        for old in &self.records {
            super::observe_until(deadline, async || {
                let remaining = deadline.saturating_duration_since(Instant::now());
                Ok(propagation(bound.zone(), old, remaining).await?.is_withdrawn().then_some(()))
            })
            .await?;
        }
        let remaining = bound.plan(&project.to_string(), &self.records, &[], true).await?;
        remaining.changes().is_empty().ok_or_else(|| super::refused(self.owner.name(), format!("DNS still serves retained records for {host}")))?;
        retire_edge((named, project), (zone, bound.zone()), host, &self.records, accounts, claim.state()).await?;
        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
        Ok(())
    }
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
    if operation.action == OperationAction::Retire && authority.provider.is_none() {
        return Ok(false);
    }
    let last = entry.receipts().last().map(decode).transpose()?.flatten();
    let (zone, bound) = serving(named, accounts, &authority).await?;
    if finished(&bound, last.as_ref().map_or(&[], Evidence::operations)).await?.is_none() {
        return Ok(false);
    }
    let current = bound.zone();
    let external = authority.provider.is_none();
    let owner = project.to_string();
    if !external && !bound.plan(&owner, &previous, &desired, true).await?.changes().is_empty() {
        return Ok(false);
    }
    let deadline = super::observation_deadline(within)?;
    match operation.action {
        OperationAction::Publish => {
            for (record, withdraw) in answers(&previous, &desired) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(false);
                }
                let evidence = propagation(current, record, remaining).await?;
                let reached = if withdraw { evidence.is_withdrawn() } else { evidence.is_published() };
                if !reached {
                    return Ok(false);
                }
            }
            if !matches!(last, Some(Evidence::Published { .. })) {
                receive(claim, operation, Evidence::Published { desired, operations: Vec::new() }).await?;
            }
            claim.finish(operation, OperationOutcome::Applied, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        OperationAction::Retire => {
            for record in &previous {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !propagation(current, record, remaining).await?.is_withdrawn() {
                    return Ok(false);
                }
            }
            retire_edge((named, project), (zone, current), host, &previous, accounts, claim.state()).await?;
            claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
        }
        _ => Ok(false),
    }
}

async fn retire_edge(
    (named, project): (&Environment, &Project),
    (zone, authority): (&DnsZone, &Zone),
    host: &Domain,
    records: &[RecordSet],
    accounts: &Accounts,
    state: &Snapshot<Deployed>,
) -> Result<(), DeploymentError> {
    match accounts.cache_rules(zone, authority)?.filter(|_| records.iter().any(RecordSet::is_proxied)) {
        Some(rules) => {
            rules.delete(host.as_ref(), &project.to_string()).await?;
            super::edge::withdraw((named, project), accounts, state, authority, host).await
        }
        None => Ok(()),
    }
}

async fn serving<'environment>(named: &'environment Environment, accounts: &Accounts, authority: &Zone) -> Result<(&'environment DnsZone, ZoneClient), DeploymentError> {
    let declared = named.zone.iter().chain(named.routes.iter().filter_map(|route| route.zone.as_ref()));
    let mut failure = None;
    for zone in declared.filter(|zone| zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.domain)).collect::<BTreeSet<_>>() {
        match accounts.zone_client(zone).await {
            Ok(bound) if bound.zone().is_same(authority) => return Ok((zone, bound)),
            Ok(_) => {}
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.map_or_else(|| super::refused(named.id.name(), format!("no declared zone is {authority}, which holds the records")), DeploymentError::from))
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

async fn apply(bound: &ZoneClient, plan: Option<&RecordPlan>, claim: &mut Claim<'_, Deployed>, id: &OperationId, desired: &[RecordSet], deadline: Instant) -> Result<(), DeploymentError> {
    let operations = match plan {
        Some(plan) => bound.apply(plan).await,
        None => Ok(Vec::new()),
    };
    let operations = match operations {
        Ok(operations) => operations,
        Err(DnsError::Partial { completed, operations, source }) => {
            receive(claim, id, Evidence::Partial { completed, operations: operations.clone() }).await?;
            return Err(DnsError::Partial { completed, operations, source }.into());
        }
        Err(error) => return Err(error.into()),
    };
    receive(claim, id, Evidence::Published { desired: desired.to_vec(), operations: operations.clone() }).await?;
    wait(bound, &operations, deadline).await
}

async fn receive(claim: &mut Claim<'_, Deployed>, id: &OperationId, evidence: Evidence) -> Result<(), DeploymentError> {
    Ok(claim.receive(id, NativeReceipt::Route { state: serde_json::to_value(evidence)? }).await?)
}

async fn finished(bound: &ZoneClient, operations: &[Operation]) -> Result<Option<()>, DeploymentError> {
    for operation in operations {
        match bound.status(operation).await? {
            Progress::Finished | Progress::Expired => {}
            Progress::Pending { .. } => return Ok(None),
            Progress::Awaiting(reason) | Progress::Failed { reason } => return Err(DeploymentError::Destination { name: bound.zone().id.clone(), reason }),
        }
    }
    Ok(Some(()))
}

async fn wait(bound: &ZoneClient, operations: &[Operation], deadline: Instant) -> Result<(), DeploymentError> {
    match operations {
        [] => Ok(()),
        _ => super::observe_until(deadline, async || finished(bound, operations).await).await,
    }
}

fn decode(receipt: &NativeReceipt) -> Result<Option<Evidence>, serde_path_to_error::Error<serde_json::Error>> {
    match receipt {
        NativeReceipt::Route { state } => serde_path_to_error::deserialize(state).map(Some),
        _ => Ok(None),
    }
}

fn addresses(host: &Domain, zone: &DnsZone, origins: &[IpAddr], ttl: Option<NonZero<u32>>, previous: &[RecordSet], owner: &Name) -> Result<Vec<RecordSet>, DeploymentError> {
    let ttl_of = |set: &RecordSet| {
        ttl.map(|value| Ttl::Seconds(value.get()))
            .or_else(|| previous.iter().find(|held| held.key() == set.key()).map(RecordSet::ttl))
            .or_else(|| chooses_ttl(zone).then_some(Ttl::Automatic))
            .ok_or_else(|| super::refused(owner, format!("new records of {} require a DNS TTL", set.key())))
    };
    let sets = RecordSet::addresses(host.as_ref(), Ttl::Automatic, origins.iter().copied())?;
    sets.into_iter().map(|set| ttl_of(&set).and_then(|lifetime| Ok(set.with_ttl(lifetime)?))).collect()
}
