use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Domain;
use zirbana::provider::{self, DnsZone};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Identity, Recorded, Refusal};
use zirbana_dns::DnsError;
use zirbana_dns::publications::Publication;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::record::{Record, Request};

use super::edge;
use crate::accounts::{AccountError, Accounts};
use crate::changes::{Live, Standing, within};
use crate::state::{Claim, Snapshot, object};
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
    #[serde(default)]
    is_moving: bool,
    publication: Publication,
}

impl Published {
    pub(super) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(PUBLISHED, self) }

    fn leaves(&self, is_proxied: bool) -> bool { self.is_moving || self.publication.desired.iter().any(|records| records.is_proxied() != is_proxied) }
}

pub(super) struct Names<'route> {
    pub declared: &'route DnsZone,
    pub zone: &'route ZoneClient,
    pub gateway: &'route Id<{ Kind::Machine }>,
    pub owner: Uuid,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl Names<'_> {
    pub(super) async fn publish(&self, desired: Vec<RecordSet>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Published, DeploymentError> {
        let Self { zone, owner, .. } = *self;
        let address = &step.change.address;
        let (standing, sent) = (state.output::<Published>(address, PUBLISHED)?, step.receipt::<Published>()?);
        let elsewhere = standing.iter().chain(&sent).map(|held| &held.publication.zone).find(|held| !zone.is(held));
        let moved = |held: &Zone| format!("has records in {held}, where {} serves it now. Leave the route out, withdraw it with `destroy` and declare it again", zone.zone().observed);
        elsewhere.map_or(Ok(()), |held| Err(refused(address, moved(&held.observed))))?;
        let is_proxied = desired.iter().any(RecordSet::is_proxied);
        let is_moving = standing.iter().chain(&sent).any(|held| held.leaves(is_proxied));
        let account = match standing.iter().chain(&sent).find_map(|held| held.account.clone()) {
            None => zone.account().await?,
            known => known,
        };
        let is_resumed = sent.as_ref().is_some_and(|sent| sent.publication.desired == desired);
        let publication = match (&sent, standing) {
            (Some(Published { publication, .. }), _) if is_resumed => publication.clone(),
            (Some(Published { publication, .. }), _) => {
                let plan = zone.plan(publication, true).await?;
                if plan.is_begun() { zone.settle(&plan, step.remaining()?).await?.next(desired) } else { Publication { desired, ..publication.clone() } }
            }
            (None, Some(held)) => held.publication.next(desired),
            (None, None) => Publication::new(zone.zone().clone(), owner, desired),
        };
        let publication = Publication { zone: zone.zone().clone(), owner, ..publication };
        let plan = zone.plan(&publication, is_resumed).await?;
        let is_due = publication.previous != publication.desired || !plan.changes().is_empty();
        let sending = Published { gateway: self.gateway.clone(), declared: located(self.declared, &publication.zone.identity.id), account, is_moving, publication };
        if is_due && sent.as_ref() != Some(&sending) {
            step.remaining()?;
            step.submit(&sending).await?;
        }
        Ok(Published { publication: zone.settle(&plan, step.remaining()?).await?, ..sending })
    }
}

pub(crate) async fn confirm(accounts: &Accounts, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let sent = step.receipt::<Published>()?.ok_or_else(|| refused(address, "has no recorded publication"))?;
    let (bound, publication) = (accounts.zone_client(&sent.declared).await?, &sent.publication);
    let is_written = bound.plan(publication, true).await?.changes().is_empty();
    is_written.ok_or_else(|| refused(address, "is between two publications. Run `apply` to continue it"))?;
    let confirmed = bound.confirm(publication, &[], within(address)).await?;
    Ok(Published { publication: confirmed, ..sent }.outputs()?)
}

pub(crate) async fn close(accounts: &Accounts, claim: &Claim, address: &Address, order: &Request<Address>) -> Result<(), DeploymentError> {
    let sent = order.receipt.as_ref().map(serde_path_to_error::deserialize::<_, Published>).transpose()?;
    let finishing = sent.map(async |begun| {
        let Some(zone) = opened(accounts, &begun.declared, begun.account.as_deref()).await? else { return Ok(None) };
        let plan = zone.plan(&begun.publication, true).await?;
        if !plan.is_begun() {
            return Ok(None);
        }
        zone.apply(&plan).await?;
        Ok::<_, DeploymentError>(Some(Published { publication: begun.publication.settled(Timestamp::now()), ..begun }.outputs()?))
    });
    let finished = OptionFuture::from(finishing).await.transpose()?.flatten();
    let closing = claim.record(address, |record| match finished {
        Some(outputs) => record.complete(outputs),
        None => record.reject("the publication was never sent".to_owned()),
    });
    Ok(closing.await?)
}

pub(super) fn standing(state: &Snapshot, address: &Address) -> Result<Option<Vec<RecordSet>>, DeploymentError> {
    Ok(state.output::<Published>(address, PUBLISHED)?.map(|held| held.publication.desired))
}

pub(super) fn addresses(host: &Domain, origins: &BTreeSet<IpAddr>, ttl: Option<NonZero<u32>>) -> Result<Vec<RecordSet>, DnsError> {
    RecordSet::addresses(host.as_ref(), ttl.map_or(Ttl::Automatic, |seconds| Ttl::Seconds(seconds.get())), origins.iter().copied())
}

pub(crate) fn drifted(state: &Snapshot, host: &Domain, origins: Option<&BTreeSet<IpAddr>>, ttl: Option<NonZero<u32>>) -> Result<Option<Live>, DeploymentError> {
    let Some(held) = standing(state, &Segment::Route(host.clone()).into())?.filter(|held| !held.is_empty()) else { return Ok(None) };
    let wanted = origins.filter(|origins| !origins.is_empty()).map(|origins| addresses(host, origins, ttl)).transpose()?;
    let differs = held.iter().any(RecordSet::is_proxied) == origins.is_some() || wanted.is_some_and(|wanted| wanted != held);
    Ok(differs.then(|| Live { standing: Standing::Differs(BTreeSet::from(["addresses".to_owned()])), effects: (Interruption::None, DataEffect::None), shown: json!({ "addresses": origins }) }))
}

// --- [ENTRANCES]

pub(crate) fn leaves(state: &Snapshot, host: &Domain, is_proxied: bool) -> Result<bool, DeploymentError> {
    let record = state.record(&Segment::Route(host.clone()).into());
    let sent = record.and_then(|known| known.open()?.receipt.as_ref()).map(serde_path_to_error::deserialize::<_, Published>).transpose()?;
    Ok(recorded(record.and_then(Record::outputs))?.iter().chain(&sent).any(|held| held.leaves(is_proxied)))
}

pub(crate) fn expiry(state: &Snapshot, concerns: impl Fn(&Address) -> bool) -> Result<Option<Duration>, DeploymentError> {
    let concerned = state.records.iter().filter(|(address, _)| concerns(address)).map(|(_, record)| recorded(record.outputs().or_else(|| record.removed())));
    let latest = concerned.process_results(|held| held.flatten().filter_map(|held| held.publication.cached_until()).max())?;
    Ok(latest.and_then(|until| Duration::try_from(until.duration_since(Timestamp::now())).ok()))
}

fn recorded(outputs: Option<&Outputs>) -> Result<Option<Published>, DeploymentError> {
    Ok(outputs.and_then(|outputs| outputs.values.get(PUBLISHED)).map(serde_path_to_error::deserialize).transpose()?)
}

pub(crate) async fn leave(project: &Project, accounts: &Accounts, state: &Snapshot, host: &Domain) -> Result<(), DeploymentError> {
    let address = Segment::Route(host.clone()).into();
    let Some(held) = state.output::<Published>(&address, PUBLISHED)?.filter(|held| !held.publication.desired.iter().any(RecordSet::is_proxied)) else { return Ok(()) };
    match opened(accounts, &held.declared, held.account.as_deref()).await? {
        Some(zone) => leave_edge((project, accounts), &zone, &held.declared, host, state).await,
        None => Ok(()),
    }
}

pub(crate) fn settle(state: &mut Snapshot, host: &Domain) -> Result<(), DeploymentError> {
    let address = Segment::Route(host.clone()).into();
    let settled = state.output::<Published>(&address, PUBLISHED)?.map(|held| serde_json::to_value(Published { is_moving: false, ..held })).transpose()?;
    let outputs = state.records.get_mut(&address).and_then(Record::outputs_mut);
    outputs.zip(settled).into_iter().for_each(|(kept, value)| drop(kept.values.insert(PUBLISHED.to_owned(), value)));
    Ok(())
}

async fn leave_edge((project, accounts): (&Project, &Accounts), zone: &ZoneClient, declared: &DnsZone, host: &Domain, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(rules) = accounts.cache_rules(declared, zone.zone())? else { return Ok(()) };
    let (uncached, unrouted) = tokio::join!(rules.withdraw(host.as_ref(), ownership::owner(project)), edge::withdraw(accounts, state, declared, host));
    DeploymentError::all(uncached.err().map(DeploymentError::from).into_iter().chain(unrouted.err()))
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
        Ok::<_, DeploymentError>(plan.changes().iter().flat_map(|change| &change.previous).cloned().collect())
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
    let address = &step.change.address;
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
    if leaving.is_moving || leaving.publication.previous.iter().any(RecordSet::is_proxied) {
        leave_edge((project, accounts), &zone, &leaving.declared, host_of(address)?, state).await?;
    }
    let cached = publication.cached.iter().filter(|held| !held.records.is_proxied()).cloned().collect();
    Ok(Published { is_moving: false, publication: Publication { cached, ..publication }, ..leaving }.outputs()?)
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
    let address = &step.change.address;
    let declared = serde_path_to_error::deserialize::<_, DnsZone>(&step.request.work)?;
    let (origin, _) = declared.managed().ok_or_else(|| refused(address, "is served outside the selected providers"))?;
    let bound = accounts.zone_client(&declared).await?;
    let origin = &selected(origin, &bound.zone().identity);
    let created = async |_: &mut Step<'_, Address, DeploymentError>| Err(refused(address, "is found by its domain, and nothing adopts it"));
    let (held, _) = obtain::<Zone>(bound.managed()?, origin, state.acquired(address, origin)?, step, created).await?;
    object(step, &Recorded { account: bound.account().await?, ..held }, origin)
}

pub(crate) async fn release(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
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
