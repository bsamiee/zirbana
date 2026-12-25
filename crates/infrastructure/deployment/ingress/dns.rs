use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Domain;
use zirbana::provider::{self, DnsZone};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Identity, Recorded, Refusal};
use zirbana_dns::DnsError;
use zirbana_dns::changes::{RecordChange, RecordPlan};
use zirbana_dns::publications::Publication;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;

use super::edge;
use crate::accounts::{AccountError, Accounts};
use crate::changes::within;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::obtain;
use crate::{DeploymentError, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const PUBLISHED: &str = "published";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Published {
    gateway: Id<{ Kind::Machine }>,
    declared: DnsZone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    publication: Publication,
}

impl Published {
    pub(super) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(PUBLISHED, self) }
}

pub(super) struct Names<'route> {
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

    pub(super) async fn publish(&self, desired: Vec<RecordSet>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<(Published, Vec<RecordSet>), DeploymentError> {
        let Self { zone, owner, .. } = *self;
        let address = &step.change.address.clone();
        let (standing, sent) = (state.output::<Published>(address, PUBLISHED)?, step.receipt::<Published>()?);
        let elsewhere = standing.iter().chain(&sent).map(|held| &held.publication.zone).find(|held| !zone.is(held));
        let moved = |held: &Zone| format!("has records in {held}, where {} serves it now. Leave the route out, withdraw it with `destroy` and declare it again", zone.zone().observed);
        elsewhere.map_or(Ok(()), |held| Err(refused(address, moved(&held.observed))))?;
        let replaced = earlier(standing.as_ref(), sent.as_ref()).cloned().collect();
        let account = match standing.iter().chain(&sent).find_map(|held| held.account.clone()) {
            None => zone.account().await?,
            known => known,
        };
        let is_resumed = sent.as_ref().is_some_and(|sent| sent.publication.desired == desired);
        let publication = match (&sent, standing) {
            (Some(Published { publication, .. }), _) if is_resumed => publication.clone(),
            (Some(Published { publication, .. }), _) => {
                let plan = zone.plan(publication, true).await?;
                if is_begun(&plan) { zone.settle(&plan, step.remaining()?).await?.next(desired) } else { Publication { desired, ..publication.clone() } }
            }
            (None, Some(held)) => held.publication.next(desired),
            (None, None) => Publication::new(zone.zone().clone(), owner, desired),
        };
        let publication = Publication { zone: zone.zone().clone(), owner, ..publication };
        let plan = zone.plan(&publication, is_resumed).await?;
        let is_due = publication.previous != publication.desired || !plan.changes().is_empty();
        let sending = Published { gateway: self.gateway.clone(), declared: located(self.declared, &publication.zone.identity.id), account, publication };
        if is_due && sent.as_ref() != Some(&sending) {
            step.remaining()?;
            step.submit(&sending).await?;
        }
        Ok((Published { publication: zone.settle(&plan, step.remaining()?).await?, ..sending }, replaced))
    }

    pub(super) async fn leave_edge(&self, replaced: &[RecordSet], state: &Snapshot) -> Result<(), DeploymentError> {
        let Self { accounts, host, declared, zone, owner, .. } = *self;
        let rules = replaced.iter().any(RecordSet::is_proxied).then(|| accounts.cache_rules(declared, zone.zone())).transpose()?.flatten();
        let Some(rules) = rules else { return Ok(()) };
        let (uncached, unrouted) = tokio::join!(rules.withdraw(host.as_ref(), owner), edge::withdraw(accounts, state, declared, host));
        DeploymentError::all(uncached.err().map(DeploymentError::from).into_iter().chain(unrouted.err()))
    }
}

pub(crate) async fn confirm(accounts: &Accounts, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let sent = step.receipt::<Published>()?.ok_or_else(|| refused(address, "has no recorded publication"))?;
    let (standing, publication) = (recorded(step.standing())?, &sent.publication);
    let bound = accounts.zone_client(&sent.declared).await?;
    let is_written = bound.plan(publication, true).await?.changes().is_empty();
    let leaves_edge = earlier(standing.as_ref(), Some(&sent)).any(RecordSet::is_proxied) && !publication.desired.iter().any(RecordSet::is_proxied);
    (is_written && !leaves_edge).ok_or_else(|| refused(address, "is between two publications. Run `apply` to continue it"))?;
    let confirmed = bound.confirm(publication, &[], within(address)).await?;
    Ok(Published { publication: confirmed, ..sent }.outputs()?)
}

pub(super) fn standing(state: &Snapshot, address: &Address) -> Result<Option<Vec<RecordSet>>, DeploymentError> {
    Ok(state.output::<Published>(address, PUBLISHED)?.map(|held| held.publication.desired))
}

pub(crate) fn expiry(state: &Snapshot, concerns: impl Fn(&Address) -> bool) -> Result<Option<Duration>, DeploymentError> {
    let concerned = state.records.iter().filter(|(address, _)| concerns(address)).map(|(_, record)| recorded(record.outputs().or_else(|| record.removed())));
    let latest = concerned.process_results(|held| held.flatten().filter_map(|held| held.publication.cached_until()).max())?;
    Ok(latest.and_then(|until| Duration::try_from(until.duration_since(Timestamp::now())).ok()))
}

fn recorded(outputs: Option<&Outputs>) -> Result<Option<Published>, DeploymentError> {
    Ok(outputs.and_then(|outputs| outputs.values.get(PUBLISHED)).map(serde_path_to_error::deserialize).transpose()?)
}

fn earlier<'held>(standing: Option<&'held Published>, sent: Option<&'held Published>) -> impl Iterator<Item = &'held RecordSet> {
    let sent = sent.into_iter().flat_map(|held| iter::chain(&held.publication.previous, &held.publication.desired));
    standing.into_iter().flat_map(|held| &held.publication.desired).chain(sent)
}

fn is_begun(plan: &RecordPlan) -> bool {
    let (Publication { zone, previous, desired, .. }, changes) = (plan.publication(), plan.changes());
    let reached = desired.iter().filter(|set| changes.iter().all(|change| change.key() != set.key()));
    zone.observed.provider.is_some() && changes.iter().filter_map(RecordChange::previous).chain(reached).any(|set| !previous.contains(set))
}

// --- [WITHDRAWAL]

pub(crate) async fn withdrawn<'docker>(
    project: &Project,
    accounts: &Accounts,
    gateway: impl Fn(&Id<{ Kind::Machine }>) -> Result<Option<&'docker Docker>, DeploymentError>,
    address: &Address,
    state: &Snapshot,
) -> Result<Option<BTreeSet<RecordSet>>, DeploymentError> {
    let Some(leaving) = withdrawal(address, state)? else { return Ok(None) };
    let docker = gateway(&leaving.gateway)?;
    let planned = async {
        let Some(zone) = opened(accounts, &leaving.declared, leaving.account.as_deref()).await? else { return Ok(BTreeSet::new()) };
        let plan = zone.plan(&leaving.publication, true).await?;
        Ok::<_, DeploymentError>(plan.changes().iter().filter_map(RecordChange::previous).cloned().collect())
    };
    let (asked, records) = tokio::join!(unrouted(project, docker, address), planned);
    asked?;
    records.map(Some)
}

pub(crate) async fn withdraw<'docker>(
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let Some(leaving) = withdrawal(address, state)? else { return Ok(Outputs::default()) };
    let Some(zone) = opened(accounts, &leaving.declared, leaving.account.as_deref()).await? else { return Ok(Outputs::default()) };
    let is_sent = step.receipt::<Published>()?.is_some();
    let (plan, delegated) = tokio::join!(zone.plan(&leaving.publication, is_sent), zone.zone().observed.is_delegated());
    let (plan, is_delegated) = (plan?, delegated?);
    if !is_sent || !plan.changes().is_empty() {
        step.remaining()?;
        unrouted(project, docker(&leaving.gateway), address).await?;
        step.submit(&leaving).await?;
    }
    let publication = match (is_delegated, step.remaining()) {
        (true, Ok(left)) => zone.settle(&plan, left).await?,
        (true, Err(_)) => zone.confirm(&leaving.publication, &[], within(address)).await?,
        (false, _) => {
            zone.apply(&plan).await?;
            leaving.publication.clone().settled(Timestamp::now())
        }
    };
    let names = Names { accounts, host: host_of(address)?, declared: &leaving.declared, zone: &zone, gateway: &leaving.gateway, owner: ownership::owner(project) };
    names.leave_edge(&leaving.publication.previous, state).await?;
    Ok(Published { publication, ..leaving }.outputs()?)
}

fn withdrawal(address: &Address, state: &Snapshot) -> Result<Option<Published>, DeploymentError> {
    let is_publishing = state.record(address).and_then(Record::open).is_some_and(|open| open.action != Action::Remove && open.receipt.is_some());
    (!is_publishing).ok_or_else(|| refused(address, "has an unfinished publication. Finish it with `state repair`, or declare the route again and run `apply`"))?;
    let managed = state.output::<Published>(address, PUBLISHED)?.filter(|held| held.publication.zone.observed.provider.is_some());
    Ok(managed.map(|held| Published { publication: held.publication.next(Vec::new()), ..held }))
}

async fn unrouted(project: &Project, docker: Option<&Docker>, address: &Address) -> Result<(), DeploymentError> {
    let host = host_of(address)?;
    let routed = OptionFuture::from(docker.map(|docker| super::active_public(docker, project, host))).await.transpose()?;
    (routed != Some(true)).ok_or_else(|| refused(address, "is still routed by the proxy. Run `apply` to take its route down first"))
}

fn host_of(address: &Address) -> Result<&Domain, DeploymentError> {
    match address.segments() {
        [Segment::Route(host)] => Ok(host),
        _ => Err(refused(address, "names no public host")),
    }
}

// --- [ZONES]

pub(crate) fn declared(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    let zones = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    zones.filter_map(|zone| Some((zone.id().into(), zone, zone.managed()?.0)))
}

pub(crate) fn adopted(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> { declared(environment).filter(|(_, _, origin)| matches!(origin, Origin::Adopt(_))) }

pub(crate) fn followed<'named>(environment: &'named Environment, state: &Snapshot) -> impl Iterator<Item = (Address, &'named DnsZone, &'named Origin)> {
    declared(environment).filter(|(address, _, origin)| matches!(origin, Origin::Adopt(_)) || state.record(address).is_some_and(|record| !record.is_vacant()))
}

pub(crate) fn selected(origin: &Origin, serving: &Identity) -> Origin { if *origin == Origin::Create { Origin::Existing(serving.id.clone()) } else { origin.clone() } }

pub(crate) async fn acquire(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let declared = serde_path_to_error::deserialize::<_, DnsZone>(&step.request.work)?;
    let (origin, _) = declared.managed().ok_or_else(|| refused(address, "is served outside the selected providers"))?;
    let bound = accounts.zone_client(&declared).await?;
    let origin = &selected(origin, &bound.zone().identity);
    let created = async |_: &mut Step<'_, Address, DeploymentError>| Err(refused(address, "is found by its domain, and nothing adopts it"));
    let (held, _) = obtain::<Zone>(bound.managed()?, address, origin, state.acquired(address, origin)?, step, created).await?;
    object(step, &Recorded { account: bound.account().await?, ..held }, origin)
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
    let Some(bound) = opened(accounts, &serde_path_to_error::deserialize(work)?, held.account.as_deref()).await? else { return Ok(None) };
    let is_same = bound.zone().is(bound.managed()?.provider(), &held.identity);
    is_same.then_some(Some((bound, held))).ok_or_else(|| refused(address, "has a different native identity from the recorded one"))
}

async fn opened(accounts: &Accounts, declared: &DnsZone, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
    match accounts.zone_client(declared).await {
        Err(AccountError::Dns(DnsError::Provider(gone))) if gone.refusal() == Some(Refusal::Absent) => {
            if let Some(provider) = accounts.zone_provider(declared).await? {
                provider.verify_account(declared.id().domain().as_ref(), account).await?;
            }
            Ok(None)
        }
        bound => Ok(bound.map(Some)?),
    }
}

fn located(declared: &DnsZone, id: &str) -> DnsZone {
    let mut located = declared.clone();
    if let DnsZone::Cloudflare(provider::Zone { origin, .. })
    | DnsZone::Digitalocean(provider::Zone { origin, .. })
    | DnsZone::Aws(provider::Zone { origin, .. })
    | DnsZone::Google(provider::Zone { origin, .. })
    | DnsZone::Azure(provider::Zone { origin, .. }) = &mut located
    {
        *origin = Origin::Existing(id.to_owned());
    }
    located
}
