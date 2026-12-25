use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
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
pub(super) struct Published {
    gateway: Id<{ Kind::Machine }>,
    publication: Publication,
}

impl Published {
    pub(super) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(PUBLISHED, self) }
}

pub(super) struct Names<'route> {
    pub environment: &'route Environment,
    pub accounts: &'route Accounts,
    pub host: &'route Domain,
    pub declared: &'route DnsZone,
    pub zone: &'route ZoneClient,
    pub gateway: &'route Id<{ Kind::Machine }>,
    pub owner: Uuid,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl Names<'_> {
    pub(super) fn addresses(&self, origins: &[IpAddr], ttl: Option<NonZero<u32>>, state: &Snapshot) -> Result<Vec<RecordSet>, DeploymentError> {
        let address = Segment::Route(self.host.clone()).into();
        let previous = standing(state, &address)?.unwrap_or_default();
        let sets = RecordSet::addresses(self.host.as_ref(), Ttl::Automatic, origins.iter().copied())?.into_iter().map(|set| {
            let kept = || previous.iter().find(|held| held.key() == set.key()).map(RecordSet::ttl);
            let lifetime = ttl.map(|value| Ttl::Seconds(value.get())).or_else(kept).or_else(|| self.zone.chooses_ttl().then_some(Ttl::Automatic));
            Ok(set.clone().with_ttl(lifetime.ok_or_else(|| refused(&address, format!("needs a DNS TTL for its new records of {}", set.key())))?)?)
        });
        sets.collect()
    }

    pub(super) async fn publish(&self, desired: Vec<RecordSet>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Published, DeploymentError> {
        let Self { zone, owner, .. } = *self;
        let bound = zone.zone().clone();
        let address = &step.change.address.clone();
        let (standing, sent) = (state.output::<Published>(address, PUBLISHED)?, step.receipt::<Published>()?);
        let is_served = standing.iter().chain(&sent).all(|held| zone.is(&held.publication.zone));
        is_served.ok_or_else(|| refused(address, "has records in a different zone than the one that serves it now"))?;
        let (publication, resumed) = match (sent.map(|sent| sent.publication), standing.map(|held| held.publication)) {
            (Some(sent), _) if sent.desired == desired => (sent, true),
            (Some(sent), _) => {
                let untouched = Publication { desired: sent.previous.clone(), ..sent.clone() };
                if holds(zone, &untouched, false).await.unwrap_or(false) {
                    (Publication { desired, ..sent }, false)
                } else {
                    zone.settle(&sent, true, step.remaining()?).await?;
                    (sent.next(Timestamp::now(), desired), false)
                }
            }
            (None, Some(held)) => (held.next(agreed(state, address), desired), false),
            (None, None) => (Publication::new(bound.clone(), owner, desired), false),
        };
        let published = Published { gateway: self.gateway.clone(), publication: Publication { zone: bound, owner, ..publication } };
        let sending = &published.publication;
        if resumed || sending.previous != sending.desired || !holds(zone, sending, false).await? {
            step.remaining()?;
            step.submit(&published).await?;
        }
        zone.settle(sending, resumed, step.remaining()?).await?;
        Ok(published)
    }

    pub(super) async fn leave_edge(&self, Published { publication, .. }: &Published, state: &Snapshot) -> Result<(), DeploymentError> {
        let Self { environment, accounts, host, declared, zone, owner, .. } = *self;
        let rules = accounts.cache_rules(declared, zone.zone())?.filter(|_| publication.previous.iter().any(RecordSet::is_proxied));
        let Some(rules) = rules else { return Ok(()) };
        rules.withdraw(host.as_ref(), owner).await?;
        super::edge::withdraw(environment, accounts, state, declared, host).await
    }
}

pub(crate) async fn confirm(environment: &Environment, accounts: &Accounts, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let sent = step.receipt::<Published>()?.ok_or_else(|| refused(address, "has no recorded publication"))?;
    let (_, bound) = serving(address, environment, accounts, &sent.publication.zone).await?;
    let is_served = holds(&bound, &sent.publication, true).await? && matches!(bound.confirm(&sent.publication, &[], CONFIRMS_WITHIN).await?, Progress::Finished | Progress::Expired);
    is_served.ok_or_else(|| refused(address, "is not served by its zone yet. Run `apply` to continue it"))?;
    Ok(sent.outputs()?)
}

pub(super) fn standing(state: &Snapshot, address: &Address) -> Result<Option<Vec<RecordSet>>, DeploymentError> {
    Ok(state.output::<Published>(address, PUBLISHED)?.map(|held| held.publication.desired))
}

fn agreed(state: &Snapshot, address: &Address) -> Timestamp { state.record(address).and_then(|record| record.standing.as_ref()?.ended).unwrap_or_else(Timestamp::now) }

pub(crate) fn expiry(state: &Snapshot, concerns: impl Fn(&Address) -> bool) -> Result<Option<Duration>, DeploymentError> {
    let standing = state.records.iter().filter(|(address, _)| concerns(address)).filter_map(|(_, record)| record.standing.as_ref());
    let remaining = standing.filter_map(|request| {
        let agreed = request.ended?;
        let held = evidence::<Published>(request, PUBLISHED).transpose()?;
        held.map(|held| Duration::try_from(held.publication.cached_until(agreed)?.duration_since(Timestamp::now())).ok()).transpose()
    });
    remaining.process_results(|remaining| remaining.max())
}

async fn holds(bound: &ZoneClient, publication: &Publication, resumed: bool) -> Result<bool, DeploymentError> {
    let is_external = bound.zone().observed.provider.is_none();
    Ok(is_external || bound.plan(publication.owner, &publication.previous, &publication.desired, resumed).await?.changes().is_empty())
}

// --- [WITHDRAWAL]

pub(crate) async fn withdrawn<'docker>(
    environment: &Environment,
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    address: &Address,
    state: &Snapshot,
    is_served: bool,
) -> Result<Option<BTreeSet<RecordSet>>, DeploymentError> {
    let Some(Published { gateway, publication }) = withdrawal(address, state)? else { return Ok(None) };
    if !is_served {
        unrouted(project, docker(&gateway), address).await?;
    }
    let (_, bound) = serving(address, environment, accounts, &publication.zone).await?;
    let plan = bound.plan(publication.owner, &publication.previous, &[], true).await?;
    Ok(Some(plan.changes().iter().filter_map(|change| if let RecordChange::Delete(record) = change { Some(record.clone()) } else { None }).collect()))
}

pub(crate) async fn withdraw<'docker>(
    environment: &Environment,
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let Some(leaving) = withdrawal(address, state)? else { return Ok(Outputs::default()) };
    let publication = &leaving.publication;
    let (zone, bound) = serving(address, environment, accounts, &publication.zone).await?;
    let is_sent = step.receipt::<Published>()?.is_some();
    let host = if is_sent && holds(&bound, publication, true).await? {
        host_of(address)?
    } else {
        step.remaining()?;
        let host = unrouted(project, docker(&leaving.gateway), address).await?;
        step.submit(&leaving).await?;
        host
    };
    bound.settle(publication, is_sent, step.remaining()?).await?;
    let names = Names { environment, accounts, host: &host, declared: zone, zone: &bound, gateway: &leaving.gateway, owner: ownership::owner(project) };
    names.leave_edge(&leaving, state).await.map(|()| Outputs::default())
}

fn withdrawal(address: &Address, state: &Snapshot) -> Result<Option<Published>, DeploymentError> {
    let managed = state.output::<Published>(address, PUBLISHED)?.filter(|held| held.publication.zone.observed.provider.is_some());
    Ok(managed.map(|Published { gateway, publication }| Published { gateway, publication: publication.next(agreed(state, address), Vec::new()) }))
}

async fn unrouted(project: &Project, docker: Option<&Docker>, address: &Address) -> Result<Domain, DeploymentError> {
    let (docker, host) = (docker.ok_or_else(|| refused(address, "cannot be withdrawn while its ingress machine is unavailable"))?, host_of(address)?);
    let is_routed = super::active_public(docker, project, &host).await?;
    (!is_routed).then_some(host).ok_or_else(|| refused(address, "is still routed by the proxy"))
}

fn host_of(address: &Address) -> Result<Domain, DeploymentError> {
    match address.segments() {
        [Segment::Route(host)] => Ok(host.clone()),
        _ => Err(refused(address, "names no public host")),
    }
}

// --- [ZONES]

fn declared(environment: &Environment) -> impl Iterator<Item = &DnsZone> { environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref())) }

pub(crate) fn adopted(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    declared(environment).filter_map(|zone| Some((zone.id().into(), zone, zone.managed()?.0))).filter(|(_, _, origin)| matches!(origin, Origin::Adopt(_)))
}

pub(crate) async fn acquire(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let (bound, origin) = recorded(accounts, address, &step.request.work).await?;
    let created = async |_: &mut Step<'_, Address, DeploymentError>| Err(refused(address, "is found by its domain, and nothing adopts it"));
    let (held, _) = obtain::<Zone>(bound.managed()?, address, &origin, state.acquired(address, &origin)?, step, created).await?;
    Ok(object(&held, &origin)?)
}

pub(crate) async fn release(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    if let Some((bound, held)) = held(accounts, state, address).await? {
        step.remove::<Zone>(bound.managed()?, &held).await?;
    }
    Ok(Outputs::default())
}

pub(crate) async fn others(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
    let Some((bound, _)) = held(accounts, state, address).await? else { return Ok(BTreeSet::new()) };
    let published = state.standing().filter(|held| held.kind() == Kind::Route).map(|route| standing(state, route)).collect::<Result<Vec<_>, _>>()?;
    let known = published.into_iter().flatten().flatten().map(|set| set.key().clone()).collect();
    Ok(bound.other_records(&known).await?.iter().map(ToString::to_string).collect())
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
    let mut failure = None;
    for zone in declared(environment).filter(|zone| zone.id().domain.as_ref().eq_ignore_ascii_case(&authority.observed.domain)).sorted().dedup() {
        match accounts.zone_client(zone).await {
            Ok(bound) if bound.is(authority) => return Ok((zone, bound)),
            Ok(_) => {}
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.map_or_else(|| refused(address, format!("has records in {}, which no declared zone names", authority.observed)), DeploymentError::from))
}
