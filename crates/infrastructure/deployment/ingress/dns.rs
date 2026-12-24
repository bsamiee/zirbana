use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::names::Domain;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Observation, Progress, Recorded};
use zirbana_dns::changes::RecordChange;
use zirbana_dns::publications::Publication;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::execution::{Outputs, Step};

use crate::accounts::Accounts;
use crate::release::evidence;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::obtain;
use crate::{DeploymentError, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const PUBLISHED: &str = "published";

const CONFIRMS_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    gateway: Id<{ Kind::Machine }>,
    publication: Publication,
}

pub(super) enum Destination<'addresses> {
    Direct { origins: &'addresses [IpAddr], ttl: Option<NonZero<u32>> },
    Records(Vec<RecordSet>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

pub(super) async fn publish(
    (project, gateway): (&Project, &Id<{ Kind::Machine }>),
    (host, zone): (&Domain, &DnsZone),
    target: Destination<'_>,
    accounts: &Accounts,
    (step, state): (&mut Step<'_, Address, DeploymentError>, &Snapshot),
    within: Duration,
) -> Result<Outputs, DeploymentError> {
    let (address, owner) = (&step.change.address.clone(), ownership::owner(project));
    let bound = accounts.zone_client(zone).await?;
    let is_served = |held: &Published| bound.is(&held.publication.zone).ok_or_else(|| refused(address, "has records in a different zone than the one that serves it now"));
    let standing = published(state, address)?;
    standing.as_ref().map_or(Ok(()), is_served)?;
    let previous = standing.map_or_default(|held| held.publication.desired);
    let desired = match target {
        Destination::Direct { origins, ttl } => addresses(address, host, &bound, origins, ttl, &previous)?,
        Destination::Records(records) => records,
    };
    let sent = step.receipt::<Published>()?;
    sent.as_ref().map_or(Ok(()), is_served)?;
    let (publication, resumed) = match sent.map(|sent| sent.publication) {
        Some(sent) if sent.desired == desired => (sent, true),
        Some(sent) => {
            let is_untouched = zone_holds(&bound, &Publication { desired: sent.previous.clone(), ..sent.clone() }, false).await.unwrap_or(false);
            if !is_untouched {
                bound.settle(&sent, true, within).await?;
            }
            (Publication { zone: bound.zone().clone(), owner, previous: if is_untouched { sent.previous } else { sent.desired }, desired }, false)
        }
        None => (Publication { zone: bound.zone().clone(), owner, previous, desired }, false),
    };
    if resumed || publication.previous != publication.desired || !zone_holds(&bound, &publication, false).await? {
        step.idle(ready(())).await?;
        step.submit(&Published { gateway: gateway.clone(), publication: publication.clone() }).await?;
    }
    bound.settle(&publication, resumed, within).await?;
    Ok(Outputs::default().with(PUBLISHED, &Published { gateway: gateway.clone(), publication })?)
}

pub(crate) async fn confirm(environment: &Environment, accounts: &Accounts, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let sent = step.receipt::<Published>()?.ok_or_else(|| refused(address, "has no recorded publication"))?;
    let (_, bound) = serving(address, environment, accounts, &sent.publication.zone).await?;
    let is_served = zone_holds(&bound, &sent.publication, true).await? && matches!(bound.confirm(&sent.publication, &[], CONFIRMS_WITHIN).await?, Progress::Finished | Progress::Expired);
    is_served.ok_or_else(|| refused(address, "is not served by its zone yet. Run `apply` to continue it"))?;
    Ok(Outputs::default().with(PUBLISHED, &sent)?)
}

fn published(state: &Snapshot, address: &Address) -> Result<Option<Published>, DeploymentError> { state.output(address, PUBLISHED) }

pub(super) fn earlier(state: &Snapshot, address: &Address) -> Result<Option<Vec<RecordSet>>, DeploymentError> {
    Ok(published(state, address)?.map(|held| held.publication.desired).filter(|records| !records.is_empty()))
}

pub(crate) fn outdated(state: &Snapshot) -> Result<Option<Timestamp>, DeploymentError> {
    const AUTOMATIC: SignedDuration = SignedDuration::from_mins(5);
    let changed = state.records.values().filter_map(|record| Some((record.standing.as_ref()?.ended?, evidence::<Published>(record.standing.as_ref()?, PUBLISHED).transpose()?)));
    let expiries = changed.map(|(ended, held)| {
        let Publication { previous, desired, .. } = held?.publication;
        let replaced = previous.iter().filter(|records| !records.is_proxied() && !desired.contains(records));
        let lifetime = replaced.map(|records| if let Ttl::Seconds(seconds) = records.ttl() { SignedDuration::from_secs(seconds.into()) } else { AUTOMATIC }).max();
        Ok(lifetime.map(|lifetime| ended + lifetime))
    });
    expiries.filter_map(Result::transpose).process_results(|expiries| expiries.max())
}

async fn zone_holds(bound: &ZoneClient, publication: &Publication, resumed: bool) -> Result<bool, DeploymentError> {
    let is_external = bound.zone().observed.provider.is_none();
    Ok(is_external || bound.plan(publication.owner, &publication.previous, &publication.desired, resumed).await?.changes().is_empty())
}

// --- [WITHDRAWAL]

pub(crate) async fn withdrawn<'docker>(
    environment: &Environment,
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    (address, state): (&Address, &Snapshot),
) -> Result<Option<BTreeSet<RecordSet>>, DeploymentError> {
    let Some(Published { gateway, publication }) = withdrawal(address, state)? else { return Ok(None) };
    require_unrouted(project, docker(&gateway), address).await?;
    let (_, bound) = serving(address, environment, accounts, &publication.zone).await?;
    let plan = bound.plan(publication.owner, &publication.previous, &[], true).await?;
    Ok(Some(plan.changes().iter().filter_map(|change| if let RecordChange::Delete(record) = change { Some(record.clone()) } else { None }).collect()))
}

pub(crate) async fn withdraw<'docker>(
    environment: &Environment,
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    (step, state): (&mut Step<'_, Address, DeploymentError>, &Snapshot),
    within: Duration,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let Some(Published { gateway, publication }) = withdrawal(address, state)? else { return Ok(Outputs::default()) };
    let (zone, bound) = serving(address, environment, accounts, &publication.zone).await?;
    let is_sent = step.receipt::<Published>()?.is_some();
    if !(is_sent && zone_holds(&bound, &publication, true).await?) {
        step.idle(ready(())).await?;
        require_unrouted(project, docker(&gateway), address).await?;
        step.submit(&Published { gateway, publication: publication.clone() }).await?;
    }
    bound.settle(&publication, is_sent, within).await?;
    if let (Some(rules), host) = (accounts.cache_rules(zone, bound.zone())?.filter(|_| publication.previous.iter().any(RecordSet::is_proxied)), host_of(address)?) {
        rules.withdraw(host.as_ref(), ownership::owner(project)).await?;
        super::edge::withdraw(environment, accounts, state, zone, &host).await?;
    }
    Ok(Outputs::default())
}

fn withdrawal(address: &Address, state: &Snapshot) -> Result<Option<Published>, DeploymentError> {
    let managed = published(state, address)?.filter(|held| held.publication.zone.observed.provider.is_some());
    Ok(managed.map(|Published { gateway, publication }| Published { gateway, publication: Publication { previous: publication.desired, desired: Vec::new(), ..publication } }))
}

async fn require_unrouted(project: &Project, docker: Option<&Docker>, address: &Address) -> Result<(), DeploymentError> {
    let docker = docker.ok_or_else(|| refused(address, "cannot be withdrawn while its ingress machine is unavailable"))?;
    let is_routed = super::active_public(docker, project, &host_of(address)?).await?;
    (!is_routed).ok_or_else(|| refused(address, "is still routed by the proxy"))
}

fn host_of(address: &Address) -> Result<Domain, DeploymentError> {
    match address.segments() {
        [Segment::Route(host)] => Ok(host.clone()),
        _ => Err(refused(address, "names no public host")),
    }
}

// --- [ZONES]

pub(crate) fn adopted(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    let zones = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    zones.filter_map(|zone| Some((zone.id().into(), zone, zone.managed()?.0))).filter(|(_, _, origin)| matches!(origin, Origin::Adopt(_)))
}

pub(crate) async fn acquire(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let (bound, origin) = recorded(accounts, address, &step.request.work).await?;
    let created = async |_: &mut Step<'_, Address, DeploymentError>| Err(refused(address, "is found by its domain, and nothing adopts it"));
    let (held, _) = obtain::<Zone>(bound.managed()?, (address, &origin, state.acquired(address, &origin)?), step, created).await?;
    Ok(object(&held, &origin)?)
}

pub(crate) async fn release(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    if let Some((bound, held)) = held(accounts, state, address).await? {
        step.remove::<Zone>(bound.managed()?, &held).await?;
    }
    Ok(Outputs::default())
}

pub(crate) async fn held(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<Option<(ZoneClient, Recorded)>, DeploymentError> {
    let work = state.record(address).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
    let Some((work, held)) = work.zip(state.held(address)?) else { return Ok(None) };
    let (bound, _) = recorded(accounts, address, work).await?;
    let is_same = bound.zone().is(bound.managed()?.provider(), &held.identity);
    is_same.then_some(Some((bound, held))).ok_or_else(|| refused(address, "has a different native identity from the recorded one"))
}

async fn recorded(accounts: &Accounts, address: &Address, work: &Value) -> Result<(ZoneClient, Origin), DeploymentError> {
    let zone = serde_path_to_error::deserialize::<_, DnsZone>(work)?;
    let (origin, _) = zone.managed().ok_or_else(|| refused(address, "is served outside the selected providers"))?;
    Ok((accounts.zone_client(&zone).await?, origin.clone()))
}

async fn serving<'environment>(
    address: &Address,
    environment: &'environment Environment,
    accounts: &Accounts,
    authority: &Observation<Zone>,
) -> Result<(&'environment DnsZone, ZoneClient), DeploymentError> {
    let declared = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    let mut failure = None;
    for zone in declared.filter(|zone| zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.observed.domain)).sorted().dedup() {
        match accounts.zone_client(zone).await {
            Ok(bound) if bound.is(authority) => return Ok((zone, bound)),
            Ok(_) => {}
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.map_or_else(|| refused(address, format!("has records in {}, which no declared zone names", authority.observed)), DeploymentError::from))
}

fn addresses(address: &Address, host: &Domain, zone: &ZoneClient, origins: &[IpAddr], ttl: Option<NonZero<u32>>, previous: &[RecordSet]) -> Result<Vec<RecordSet>, DeploymentError> {
    let ttl_of = |set: &RecordSet| {
        ttl.map(|value| Ttl::Seconds(value.get()))
            .or_else(|| previous.iter().find(|held| held.key() == set.key()).map(RecordSet::ttl))
            .or_else(|| zone.chooses_ttl().then_some(Ttl::Automatic))
            .ok_or_else(|| refused(address, format!("needs a DNS TTL for its new records of {}", set.key())))
    };
    let sets = RecordSet::addresses(host.as_ref(), Ttl::Automatic, origins.iter().copied())?;
    sets.into_iter().map(|set| ttl_of(&set).and_then(|lifetime| Ok(set.with_ttl(lifetime)?))).collect()
}
