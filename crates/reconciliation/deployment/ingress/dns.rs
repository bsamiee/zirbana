use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_document::dns::Zone;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::{Domain, Name};
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::dns::{Authority, BoundZone, ChangeId, Observation, Plan, RData, RecordError, RecordSet, RecordType, Ttl, edge, observe, plan, propagation, resume, withdrawal};

use crate::error::DeploymentError;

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

pub(super) enum Destination<'a> {
    Direct { origins: &'a [IpAddr], ttl: Option<NonZero<u32>> },
    Records(Vec<RecordSet>),
}

pub(super) async fn published(
    (project, owner): (&Project, &Id<{ Kind::Machine }>),
    (host, zone): (&Domain, &Zone),
    target: Destination<'_>,
    (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
    revision: Revision,
    accounts: &Accounts<'_>,
    within: Duration,
) -> Result<(), DeploymentError> {
    let id = OperationId { revision, action: OperationAction::Publish, target: OperationTarget::Route(host.clone()) };
    let bound = BoundZone::connect(zone, accounts).await.map_err(io::Error::other)?;
    let observed = bound.observation();
    let external = matches!(zone, Zone::External { .. });
    let held = state
        .journal()
        .iter()
        .filter(|(key, operation)| *key != &id && key.target == id.target && matches!(key.action, OperationAction::Publish | OperationAction::Retire) && operation.outcome() == Some(&OperationOutcome::Applied))
        .max_by_key(|(key, operation)| (operation.at(), key.revision.id))
        .filter(|(key, _)| key.action == OperationAction::Publish)
        .map(|(_, operation)| operation.receipts());
    let previous = match held.and_then(|receipts| receipts.first()).map(decode).transpose()?.flatten() {
        Some(Evidence::Intent(prior)) if prior.authority.same_authority(observed) => match held.and_then(|receipts| receipts.last()).map(decode).transpose()?.flatten() {
            Some(Evidence::Published { desired, .. }) => desired,
            _ => Vec::new(),
        },
        Some(_) => return Err(super::refused(owner.name(), format!("the DNS authority for {host} differs from the recorded owner"))),
        None => Vec::new(),
    };
    let desired = match target {
        Destination::Direct { origins, ttl } => addresses(host, zone, origins, ttl, &previous, owner.name())?,
        Destination::Records(records) => records,
    };
    let current = state.journal().get(&id);
    let settled = current.and_then(|operation| operation.outcome()).is_some();
    let published = matches!(current.and_then(|operation| operation.receipts().last()).map(decode).transpose()?.flatten(), Some(Evidence::Published { .. }));
    let saved = current.and_then(|operation| operation.receipts().first()).map(decode).transpose()?.flatten();
    let owned = project.to_string();
    let proposal = match saved {
        Some(Evidence::Intent(intent)) if intent.authority.same_authority(observed) && intent.desired == desired =>
            OptionFuture::from((!external).then(|| bound.diff(&owned, &intent.previous, &desired, true))).await.transpose().map_err(io::Error::other)?,
        Some(_) => return Err(super::refused(owner.name(), format!("the pending DNS publication for {host} has a different authority or destination"))),
        None => {
            let planned = OptionFuture::from((!external).then(|| bound.diff(&owned, &previous, &desired, false))).await.transpose().map_err(io::Error::other)?;
            let evidence = Evidence::Intent(Intent { authority: observed.clone(), previous, desired: desired.clone() });
            lock.intend(state, &id, Timestamp::now(), Some(owner.clone())).await?;
            lock.receive(state, &id, NativeReceipt::Route { state: serde_json::to_value(&evidence)? }).await?;
            planned
        }
    };
    let changes = match proposal {
        Some(proposal) if !proposal.edits().is_empty() && !settled => changes(bound.apply(&proposal).await, state, lock, &id).await?,
        Some(proposal) if !proposal.edits().is_empty() => return Err(super::refused(owner.name(), format!("the settled DNS publication for {host} has drifted"))),
        _ => Vec::new(),
    };
    if !published || !changes.is_empty() {
        let observed = Evidence::Published { desired: desired.clone(), changes };
        lock.receive(state, &id, NativeReceipt::Route { state: serde_json::to_value(&observed)? }).await?;
    }
    for record in &desired {
        super::await_observation(within, async || {
            let evidence = propagation(observed, record, within).await.map_err(io::Error::other)?;
            evidence.ready().then_some(Some(())).ok_or_else(|| super::refused(owner.name(), format!("authoritative DNS has not confirmed {}: {evidence:?}", record.key())))
        })
        .await?;
    }
    lock.finish(state, &id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(())
}

// --- [RETIREMENT] -----------------------------------------------------------------------

pub(crate) fn obsolete<'state>(
    state: &'state EnvironmentState,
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
        .reduce(|held, _, candidate| match (candidate.1.at(), candidate.0.revision.id) > (held.1.at(), held.0.revision.id) {
            true => candidate,
            false => held,
        });
    latest.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).filter_map(move |(domain, (published, record))| match published.action {
        OperationAction::Publish => Some((
            domain,
            (|| {
                let owner = record
                    .machine()
                    .cloned()
                    .ok_or_else(|| DeploymentError::Destination { name: domain.to_string(), reason: "the recorded publication does not name its ingress machine".to_owned() })?;
                let [first, .., last] = record.receipts() else { return Err(super::refused(owner.name(), format!("the DNS publication for {domain} has incomplete evidence"))) };
                let (Some(Evidence::Intent(Intent { authority, .. })), Some(Evidence::Published { desired: records, .. })) = (decode(first)?, decode(last)?) else {
                    return Err(super::refused(owner.name(), format!("the recorded DNS evidence for {domain} disagrees with publication")));
                };
                match authority.authority {
                    Authority::External => Ok(None),
                    _ => {
                        let operation = state
                            .journal()
                            .iter()
                            .filter(|(id, operation)| id.target == published.target && id.action == OperationAction::Retire && operation.outcome().is_none())
                            .max_by_key(|(_, operation)| operation.at())
                            .map_or_else(|| OperationId { revision, action: OperationAction::Retire, target: published.target.clone() }, |(id, _)| id.clone());
                        Ok(Some(DnsRetirement { operation, published: published.clone(), owner, authority, records }))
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

    pub(crate) async fn proposal(&self, named: &Environment, docker: &Docker, project: &Project, accounts: &Accounts<'_>) -> Result<Plan, DeploymentError> {
        let host = self.host()?;
        (!super::active_public(docker, project, host).await?).then_some(()).ok_or_else(|| super::refused(self.owner.name(), format!("the proxy still routes {host}")))?;
        let zone = self.zone(named)?;
        let proposed = plan(zone, accounts, &project.to_string(), &self.records, &[]).await.map_err(io::Error::other)?;
        proposed.observation().same_authority(&self.authority).then_some(proposed).ok_or_else(|| super::refused(self.owner.name(), format!("the DNS authority differs for {host}")))
    }

    pub(crate) async fn remove(
        &self,
        (named, project): (&Environment, &Project),
        proposal: Plan,
        accounts: &Accounts<'_>,
        (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
        within: Duration,
    ) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let zone = self.zone(named)?;
        let id = &self.operation;
        let before = NativeReceipt::Route { state: serde_json::to_value(Evidence::Intent(Intent { authority: self.authority.clone(), previous: self.records.clone(), desired: Vec::new() }))? };
        let prior = state.journal().get(id);
        let saved = prior.and_then(|held| held.receipts().first());
        (saved.is_none_or(|read| read == &before)).then_some(()).ok_or_else(|| super::refused(self.owner.name(), format!("the recorded DNS retirement differs for {host}")))?;
        let _request = lock.intend(state, id, Timestamp::now(), Some(self.owner.clone())).await?;
        lock.receive(state, id, before).await?;
        let changes = changes(proposal.apply(accounts).await, state, lock, id).await?;
        match changes.as_slice() {
            [] => (),
            [_, ..] => {
                let receipt = NativeReceipt::Route { state: serde_json::to_value(Evidence::Published { desired: Vec::new(), changes })? };
                lock.receive(state, id, receipt).await?;
            }
        }
        for old in &self.records {
            super::await_observation(within, async || {
                let absent = withdrawal(&self.authority, old, within).await.map_err(io::Error::other)?;
                Ok(absent.withdrawn().then_some(()))
            })
            .await?;
        }
        let remaining = resume(zone, accounts, &project.to_string(), &self.records, &[]).await.map_err(io::Error::other)?;
        (remaining.observation().same_authority(&self.authority) && remaining.edits().is_empty())
            .then_some(())
            .ok_or_else(|| super::refused(self.owner.name(), format!("DNS still serves retained records for {host}")))?;
        retire_cache(zone, &self.authority, host, &project.to_string(), &self.records, accounts).await?;
        lock.complete(state, id, NativeReceipt::Removed, Timestamp::now()).await?;
        Ok(())
    }

    fn zone<'environment>(&self, named: &'environment Environment) -> Result<&'environment Zone, DeploymentError> { authority_zone(named, &self.authority) }
}

pub(crate) async fn repair(
    (named, project): (&Environment, &Project),
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    operation: &OperationId,
    within: Duration,
) -> Result<bool, DeploymentError> {
    let Some(record) = state.journal().get(operation) else { return Ok(false) };
    let Some(Evidence::Intent(Intent { authority, previous, desired })) = record.receipts().first().map(decode).transpose()?.flatten() else { return Ok(false) };
    let already_observed = matches!(record.receipts().last().map(decode).transpose()?.flatten(), Some(Evidence::Published { .. }));
    let zone = authority_zone(named, &authority)?;
    let visible = match authority.authority {
        Authority::External => observe(zone, accounts).await.map_err(io::Error::other)?.same_authority(&authority),
        _ => {
            let plan = resume(zone, accounts, &project.to_string(), &previous, &desired).await.map_err(io::Error::other)?;
            plan.observation().same_authority(&authority) && plan.edits().is_empty()
        }
    };
    match (visible, operation.action) {
        (true, OperationAction::Publish) => {
            for record in &desired {
                match propagation(&authority, record, within).await.map_err(io::Error::other)?.ready() {
                    true => (),
                    false => return Ok(false),
                }
            }
            match already_observed {
                true => (),
                false => lock.receive(state, operation, NativeReceipt::Route { state: serde_json::to_value(Evidence::Published { desired, changes: Vec::new() })? }).await?,
            }
        }
        (true, OperationAction::Retire) if !matches!(authority.authority, Authority::External) => {
            for record in &previous {
                match withdrawal(&authority, record, within).await.map_err(io::Error::other)?.withdrawn() {
                    true => (),
                    false => return Ok(false),
                }
            }
            let OperationTarget::Route(host) = &operation.target else { return Ok(false) };
            retire_cache(zone, &authority, host, &project.to_string(), &previous, accounts).await?;
            lock.receive(state, operation, NativeReceipt::Removed).await?;
        }
        _ => return Ok(false),
    }
    lock.finish(state, operation, OperationOutcome::Applied, Timestamp::now()).await.map(|()| true).map_err(DeploymentError::from)
}

async fn retire_cache(zone: &Zone, authority: &Observation, host: &Domain, owner: &str, records: &[RecordSet], accounts: &Accounts<'_>) -> Result<(), DeploymentError> {
    match &authority.authority {
        Authority::Cloudflare { account, zone: native, .. } if records.iter().filter(|set| set.is_proxied()).flat_map(RecordSet::values).any(|value| {
            matches!(value, RData::CNAME(target) if target.0.to_ascii().ends_with(".cfargotunnel.com."))
        }) => {
            let token = accounts.scope(zone.credential_scope()).token(zirbana_document::provider::cloudflare::CREDENTIAL, &authority.domain).map_err(io::Error::other)?;
            let client = edge::Client::new(account.parse().map_err(io::Error::other)?, native.clone(), token.to_owned().into()).map_err(io::Error::other)?;
            let name = zirbana_vendors::dns::Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
            client.cache(&name, owner, edge::Cache::Retire).await.map_err(io::Error::other)?;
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
        .filter(|zone| zone.id().domain.as_ref() == authority.domain && matches!(zone, Zone::External { .. }) == matches!(authority.authority, Authority::External))
        .unique_by(|zone| zone.id())
        .exactly_one()
        .map_err(|_| super::refused(named.id.name(), format!("retain one declaration for DNS authority {}", authority.domain)))
}

async fn changes(
    result: Result<zirbana_vendors::dns::Receipt, RecordError>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    id: &OperationId,
) -> Result<Vec<ChangeId>, DeploymentError> {
    match result {
        Ok(receipt) => Ok(receipt.changes),
        Err(RecordError::Partial { completed, source }) => {
            lock.receive(state, id, NativeReceipt::Route { state: serde_json::to_value(Evidence::Partial(completed))? }).await?;
            Err(io::Error::other(source).into())
        }
        Err(source) => Err(io::Error::other(source).into()),
    }
}

fn decode(receipt: &NativeReceipt) -> Result<Option<Evidence>, serde_json::Error> {
    match receipt {
        NativeReceipt::Route { state } => serde_json::from_value(state.clone()).map(Some),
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
            RecordSet::new(name.clone(), ttl, values).map_err(|error| io::Error::other(error).into())
        })
        .collect()
}
