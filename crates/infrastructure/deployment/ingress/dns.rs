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
use zirbana_accounts::{Observation, Operation, Progress};
use zirbana_dns::DnsError;
use zirbana_dns::changes::RecordPlan;
use zirbana_dns::publications::Publication;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_docker::{Docker, Project};
use zirbana_state::records::Revision;

use crate::accounts::Accounts;
use crate::journal::{self, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, ownership};

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
enum Evidence {
    Intent(Box<Publication>),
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

fn evidence(entry: Option<&journal::Operation>) -> Result<(Option<Publication>, Option<Evidence>), DeploymentError> {
    let receipts = entry.into_iter().flat_map(journal::Operation::receipts).filter_map(|receipt| if let NativeReceipt::Route { state } = receipt { Some(state) } else { None });
    receipts.map(serde_path_to_error::deserialize).try_fold((None, None), |(intent, _), receipt| {
        Ok(match receipt? {
            Evidence::Intent(stated) => (Some(*stated), None),
            sent => (intent, Some(sent)),
        })
    })
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsRetirement {
    pub published: OperationId,
    pub operation: OperationId,
    pub owner: Id<{ Kind::Machine }>,
    pub publication: Publication,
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
    claim: &Claim,
    revision: Revision,
    accounts: &Accounts,
    within: Duration,
) -> Result<(), DeploymentError> {
    let deadline = super::observation_deadline(within)?;
    let publication = OperationId { revision, target: OperationTarget::Route(host.clone()), action: OperationAction::Publish };
    let bound = accounts.zone_client(zone).await?;
    let observed = bound.zone();
    let external = matches!(zone, DnsZone::External { .. });
    let holder = ownership::owner(project);
    let unfinished = claim.state().journal().unsettled_for(&publication.target, publication.action).filter(|(prior, _)| *prior != &publication).map(|(prior, _)| prior.clone());
    for id in unfinished.into_iter().chain([publication]) {
        let state = claim.state();
        let journal = state.journal();
        let current = journal.get(&id);
        if let Some(OperationOutcome::Rejected { reason }) = current.and_then(|operation| operation.outcome()) {
            return Err(super::refused(owner.name(), format!("the DNS publication for {host} was rejected: {reason}")));
        }
        let (saved, sent) = evidence(current)?;
        let unchanged = || super::refused(owner.name(), format!("the pending DNS publication for {host} has a different authority or destination"));
        let (previous, accepted) = match saved {
            Some(intent) if bound.is(&intent.zone) => (intent.previous, Some(intent.desired)),
            Some(_) => return Err(unchanged()),
            None => {
                let held = journal.latest_where(&id.target, |key, entry| {
                    key != &id && matches!(key.action, OperationAction::Publish | OperationAction::Retire) && entry.outcome() == Some(&OperationOutcome::Applied)
                });
                let previous = match held.filter(|(key, _)| key.action == OperationAction::Publish) {
                    None => Vec::new(),
                    Some((_, operation)) => {
                        let (prior, desired) = recorded(operation, owner.name(), host)?;
                        bound.is(&prior.zone).then_some(desired).ok_or_else(|| super::refused(owner.name(), format!("the DNS authority for {host} differs from the recorded owner")))?
                    }
                };
                (previous, None)
            }
        };
        let desired = match &target {
            Destination::Direct { origins, ttl } => addresses(host, &bound, origins, *ttl, &previous, owner.name())?,
            Destination::Records(records) => records.clone(),
        };
        let settled = current.and_then(|operation| operation.outcome()) == Some(&OperationOutcome::Applied);
        if !settled {
            super::observe_until(deadline, async || finished(&bound, sent.as_ref().map_or(&[], Evidence::operations)).await).await?;
        }
        let is_replaced = !settled && sent.is_none() && accepted.as_ref().is_some_and(|held| *held != desired) && {
            let held = OptionFuture::from((!external).then(|| bound.plan(holder, &previous, &previous, false))).await.transpose();
            held.is_ok_and(|held| held.is_none_or(|plan| plan.changes().is_empty()))
        };
        if is_replaced {
            let next = OperationId { revision, ..id.clone() };
            claim.update(|draft| draft.journal_mut().replace(&id, &next, Timestamp::now(), Some(owner.clone()))).await?;
            if next != id {
                continue;
            }
        }
        let accepted = accepted.filter(|_| !is_replaced);
        let is_accepted = accepted.is_some();
        let pending = Publication { zone: observed.clone(), owner: holder, previous, desired: accepted.unwrap_or_else(|| desired.clone()) };
        let proposal = OptionFuture::from((!external).then(|| bound.plan(holder, &pending.previous, &pending.desired, is_accepted))).await.transpose()?;
        let changes = proposal.filter(|plan| !plan.changes().is_empty());
        if pending.desired != desired && (id.revision == revision || changes.is_some() || external) {
            return Err(unchanged());
        }
        if !is_accepted {
            let evidence = Evidence::Intent(Box::new(pending.clone()));
            claim.dispatch(&id, Timestamp::now(), Some(owner.clone()), NativeReceipt::Route { state: serde_json::to_value(&evidence)? }).await?;
        }
        (changes.is_none() || !settled).ok_or_else(|| super::refused(owner.name(), format!("the settled DNS publication for {host} has drifted")))?;
        let operations = match changes {
            None if matches!(sent, Some(Evidence::Published { .. })) => Vec::new(),
            plan => apply(&bound, plan.as_ref(), claim, &id, &pending.desired).await?,
        };
        super::observe_until(deadline, async || confirmed(&bound, &pending, &operations, deadline).await).await?;
        claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?;
    }
    Ok(())
}

async fn confirmed(bound: &ZoneClient, publication: &Publication, operations: &[Operation], deadline: Instant) -> Result<Option<()>, DeploymentError> {
    settled(bound, bound.confirm(publication, operations, deadline.saturating_duration_since(Instant::now())).await?)
}

// --- [RETIREMENT] ----------------------------------------------------------------------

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
        .reduce(|held, _, candidate| if candidate.1.sequence() > held.1.sequence() { candidate } else { held });
    latest.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).filter_map(move |(domain, (published, record))| match published.action {
        OperationAction::Publish => Some((
            domain,
            (|| {
                let owner = record
                    .machine()
                    .cloned()
                    .ok_or_else(|| DeploymentError::Destination { name: domain.to_string(), reason: "the recorded publication does not name its ingress machine".to_owned() })?;
                let (held, records) = recorded(record, owner.name(), domain)?;
                match held.zone.observed.provider {
                    None => Ok(None),
                    Some(_) => {
                        let operation = state
                            .journal()
                            .unsettled_for(&published.target, OperationAction::Retire)
                            .map_or_else(|| OperationId { revision, target: published.target.clone(), action: OperationAction::Retire }, |(id, _)| id.clone());
                        let publication = Publication { previous: records, desired: Vec::new(), ..held };
                        Ok(Some(DnsRetirement { published: published.clone(), operation, owner, publication }))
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
        if let Some(outcome) = prior.and_then(|operation| operation.outcome()) {
            return Err(super::refused(self.owner.name(), format!("the DNS retirement for {} is already settled ({outcome:?})", self.host()?)));
        }
        match evidence(prior)?.0 {
            Some(intent) if (&intent.zone.identity, &intent.previous) == (&self.publication.zone.identity, &self.publication.previous) && intent.desired.is_empty() => Ok(true),
            Some(_) => Err(super::refused(self.owner.name(), format!("the recorded DNS retirement differs for {}", self.host()?))),
            None => Ok(false),
        }
    }

    pub(crate) async fn proposal(&self, named: &Environment, docker: &Docker, project: &Project, accounts: &Accounts, state: &Snapshot) -> Result<RecordPlan, DeploymentError> {
        let host = self.host()?;
        (!super::active_public(docker, project, host).await?).then_some(()).ok_or_else(|| super::refused(self.owner.name(), format!("the proxy still routes {host}")))?;
        let dispatched = self.dispatched(state)?;
        let (_, bound) = serving(named, accounts, &self.publication.zone).await?;
        let (_, sent) = evidence(state.journal().get(&self.operation))?;
        finished(&bound, sent.as_ref().map_or(&[], Evidence::operations)).await?.ok_or_else(|| super::refused(self.owner.name(), format!("the DNS provider is still withdrawing {host}")))?;
        Ok(bound.plan(ownership::owner(project), &self.publication.previous, &[], dispatched).await?)
    }

    pub(crate) async fn remove(&self, (named, project): (&Environment, &Project), proposal: RecordPlan, accounts: &Accounts, claim: &Claim, within: Duration) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let id = &self.operation;
        if !self.dispatched(&claim.state())? {
            let before = NativeReceipt::Route { state: serde_json::to_value(Evidence::Intent(Box::new(self.publication.clone())))? };
            claim.dispatch(id, Timestamp::now(), Some(self.owner.clone()), before).await?;
        }
        let (zone, bound) = serving(named, accounts, &self.publication.zone).await?;
        let deadline = super::observation_deadline(within)?;
        let operations = apply(&bound, Some(&proposal), claim, id, &[]).await?;
        super::observe_until(deadline, async || confirmed(&bound, &self.publication, &operations, deadline).await).await?;
        let remaining = bound.plan(ownership::owner(project), &self.publication.previous, &[], true).await?;
        remaining.changes().is_empty().ok_or_else(|| super::refused(self.owner.name(), format!("DNS still serves retained records for {host}")))?;
        retire_edge((named, project), (zone, bound.zone()), host, &self.publication.previous, accounts, &claim.state()).await?;
        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
        Ok(())
    }
}

pub(crate) async fn repair((named, project): (&Environment, &Project), accounts: &Accounts, claim: &Claim, operation: &OperationId, within: Duration) -> Result<bool, DeploymentError> {
    let OperationTarget::Route(host) = &operation.target else { return Ok(false) };
    if !matches!(operation.action, OperationAction::Publish | OperationAction::Retire) {
        return Ok(false);
    }
    let state = claim.state();
    let Some(entry) = state.journal().get(operation).filter(|entry| entry.outcome().is_none()) else { return Ok(false) };
    if entry.receipts().is_empty() {
        let reason = "DNS reconciliation stopped before recording a change".to_owned();
        claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
        return Ok(true);
    }
    let (Some(publication), sent) = evidence(Some(entry))? else { return Ok(false) };
    let external = publication.zone.observed.provider.is_none();
    if operation.action == OperationAction::Retire && external {
        return Ok(false);
    }
    let (zone, bound) = serving(named, accounts, &publication.zone).await?;
    if finished(&bound, sent.as_ref().map_or(&[], Evidence::operations)).await?.is_none() {
        return Ok(false);
    }
    if !external && !bound.plan(ownership::owner(project), &publication.previous, &publication.desired, true).await?.changes().is_empty() {
        return Ok(false);
    }
    if confirmed(&bound, &publication, &[], super::observation_deadline(within)?).await?.is_none() {
        return Ok(false);
    }
    if operation.action == OperationAction::Publish {
        if !matches!(sent, Some(Evidence::Published { .. })) {
            receive(claim, operation, Evidence::Published { desired: publication.desired, operations: Vec::new() }).await?;
        }
        claim.finish(operation, OperationOutcome::Applied, Timestamp::now()).await?;
    } else {
        retire_edge((named, project), (zone, bound.zone()), host, &publication.previous, accounts, &claim.state()).await?;
        claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await?;
    }
    Ok(true)
}

async fn retire_edge(
    (named, project): (&Environment, &Project),
    (zone, authority): (&DnsZone, &Observation<Zone>),
    host: &Domain,
    records: &[RecordSet],
    accounts: &Accounts,
    state: &Snapshot,
) -> Result<(), DeploymentError> {
    match accounts.cache_rules(zone, authority)?.filter(|_| records.iter().any(RecordSet::is_proxied)) {
        Some(rules) => {
            rules.delete(host.as_ref(), ownership::owner(project)).await?;
            super::edge::withdraw((named, project), accounts, state, authority, host).await
        }
        None => Ok(()),
    }
}

async fn serving<'environment>(named: &'environment Environment, accounts: &Accounts, authority: &Observation<Zone>) -> Result<(&'environment DnsZone, ZoneClient), DeploymentError> {
    let declared = named.zone.iter().chain(named.routes.iter().filter_map(|route| route.zone.as_ref()));
    let mut failure = None;
    for zone in declared.filter(|zone| zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.observed.domain)).collect::<BTreeSet<_>>() {
        match accounts.zone_client(zone).await {
            Ok(bound) if bound.is(authority) => return Ok((zone, bound)),
            Ok(_) => {}
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.map_or_else(|| super::refused(named.id.name(), format!("no declared zone is {}, which holds the records", authority.observed)), DeploymentError::from))
}

fn recorded(entry: &journal::Operation, owner: &Name, domain: &Domain) -> Result<(Publication, Vec<RecordSet>), DeploymentError> {
    match evidence(Some(entry))? {
        (Some(intent), Some(Evidence::Published { desired, .. })) => Ok((intent, desired)),
        _ => Err(super::refused(owner, format!("the recorded DNS evidence for {domain} disagrees with publication"))),
    }
}

async fn apply(bound: &ZoneClient, plan: Option<&RecordPlan>, claim: &Claim, id: &OperationId, desired: &[RecordSet]) -> Result<Vec<Operation>, DeploymentError> {
    let applied = match plan {
        Some(plan) => bound.apply(plan).await,
        None => Ok(Vec::new()),
    };
    match applied {
        Ok(operations) => {
            receive(claim, id, Evidence::Published { desired: desired.to_vec(), operations: operations.clone() }).await?;
            Ok(operations)
        }
        Err(DnsError::Partial { completed, operations, source }) => {
            receive(claim, id, Evidence::Partial { completed, operations: operations.clone() }).await?;
            Err(DnsError::Partial { completed, operations, source }.into())
        }
        Err(error) => Err(error.into()),
    }
}

async fn receive(claim: &Claim, id: &OperationId, evidence: Evidence) -> Result<(), DeploymentError> { Ok(claim.receive(id, NativeReceipt::Route { state: serde_json::to_value(evidence)? }).await?) }

async fn finished(bound: &ZoneClient, operations: &[Operation]) -> Result<Option<()>, DeploymentError> { settled(bound, bound.progress(operations).await?) }

fn settled(bound: &ZoneClient, progress: Progress) -> Result<Option<()>, DeploymentError> {
    match progress {
        Progress::Finished | Progress::Expired => Ok(Some(())),
        Progress::Pending { .. } => Ok(None),
        Progress::Awaiting(reason) | Progress::Failed { reason } => Err(DeploymentError::Destination { name: bound.zone().observed.domain.clone(), reason }),
    }
}

fn addresses(host: &Domain, zone: &ZoneClient, origins: &[IpAddr], ttl: Option<NonZero<u32>>, previous: &[RecordSet], owner: &Name) -> Result<Vec<RecordSet>, DeploymentError> {
    let ttl_of = |set: &RecordSet| {
        ttl.map(|value| Ttl::Seconds(value.get()))
            .or_else(|| previous.iter().find(|held| held.key() == set.key()).map(RecordSet::ttl))
            .or_else(|| zone.chooses_ttl().then_some(Ttl::Automatic))
            .ok_or_else(|| super::refused(owner, format!("new records of {} require a DNS TTL", set.key())))
    };
    let sets = RecordSet::addresses(host.as_ref(), Ttl::Automatic, origins.iter().copied())?;
    sets.into_iter().map(|set| ttl_of(&set).and_then(|lifetime| Ok(set.with_ttl(lifetime)?))).collect()
}
