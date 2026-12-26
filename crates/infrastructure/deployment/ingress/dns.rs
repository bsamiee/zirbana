use core::{iter, net::IpAddr, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{environment::Environment, names::Domain, provider::DnsZone};
use zirbana_accounts::{Identity, Recorded, Refusal};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_dns::{DnsError, changes::RecordPlan, publications::Publication};
use zirbana_docker::{Docker, Project};
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reverse_proxy::traefik::Proxy;

use super::gateway::{Entry, running_proxy};
use super::{Ingress, edge};
use crate::accounts::Accounts;
use crate::changes::{ObservedState, ResourceObservation, operation_timeout};
use crate::state::{Claim, Snapshot, object};
use crate::{DeploymentError, ownership, storage::refused, suppliers::obtain};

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

    async fn opened(&self, accounts: &Accounts) -> Result<Option<ZoneClient>, DeploymentError> {
        opened(accounts, &self.declared, Some(&self.publication.zone.identity.id), self.account.as_deref()).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl Ingress<'_> {
    pub(super) async fn publish_records(
        &self,
        (declared, zone): (&DnsZone, &ZoneClient),
        desired: Vec<RecordSet>,
        step: &mut Step<'_, Address, DeploymentError>,
        state: &Snapshot,
    ) -> Result<Published, DeploymentError> {
        self.claim.admit().await?;
        let address = &step.change.address;
        let (sent, standing) = (step.receipt::<Published>()?, state.output::<Published>(address, PUBLISHED)?);
        let is_open = sent.is_some() || standing.as_ref().is_some_and(|held| held.publication.previous != held.publication.desired);
        let held = sent.or(standing);
        if let Some(Published { publication: Publication { zone: other, .. }, .. }) = held.as_ref().filter(|held| !zone.is(&held.publication.zone)) {
            let now = &zone.zone().observed;
            return Err(refused(address, format!("has records in {}, where {now} serves it now. Leave the route out, withdraw it with `destroy` and declare it again", other.observed)));
        }
        let is_moving = held.as_ref().is_some_and(|held| held.leaves(desired.iter().any(RecordSet::is_proxied)));
        let account = match held.as_ref().and_then(|held| held.account.clone()) {
            None => zone.account().await?,
            known => known,
        };
        let owner = ownership::owner(self.gateway.project);
        let earlier = held.map_or_else(|| Publication::new(zone.zone().clone(), owner, Vec::new()), |held| held.publication);
        let is_resumed = is_open && earlier.desired == desired;
        let begun = if is_open && !is_resumed { Some(zone.plan(&earlier, true).await?).filter(RecordPlan::is_begun) } else { None };
        let earlier = match begun {
            Some(plan) => zone.settle(&plan, step.remaining()?).await?,
            None => earlier,
        };
        let publication = Publication { zone: zone.zone().clone(), owner, desired, ..earlier };
        let plan = zone.plan(&publication, is_resumed).await?;
        let is_due = publication.previous != publication.desired || !plan.changes().is_empty();
        let sending = Published { gateway: self.gateway.owner.clone(), declared: declared.clone(), account, is_moving, publication };
        if is_due {
            step.remaining()?;
            step.submit(&sending).await?;
        }
        Ok(Published { publication: zone.settle(&plan, step.remaining()?).await?, ..sending })
    }
}

pub(crate) async fn confirm(accounts: &Accounts, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let sent = step.receipt::<Published>()?.ok_or_else(|| refused(address, "has no recorded publication"))?;
    let zone = match sent.opened(accounts).await? {
        Some(recorded) => recorded,
        None => accounts.zone_client(&sent.declared).await?,
    };
    let publication = &sent.publication;
    let is_written = zone.plan(publication, true).await?.changes().is_empty();
    is_written.ok_or_else(|| refused(address, "is between two publications. Run `apply` to continue it"))?;
    let confirmed = zone.confirm(publication, &[], operation_timeout(address)).await?;
    Ok(Published { publication: confirmed, ..sent }.outputs()?)
}

pub(crate) async fn close(claim: &Claim, address: &Address, order: &Request<Address>) -> Result<(), DeploymentError> {
    let begun = order.receipt.as_ref().map(|sent| Outputs::default().with(PUBLISHED, sent)).transpose()?;
    let closing = claim.record(address, |record| match begun {
        Some(outputs) => record.complete(outputs),
        None => record.reject("the publication was never sent".to_owned()),
    });
    Ok(closing.await?)
}

pub(super) fn standing(state: &Snapshot, address: &Address) -> Result<Vec<RecordSet>, DeploymentError> {
    Ok(state.output::<Published>(address, PUBLISHED)?.map_or_default(|held| held.publication.desired))
}

pub(super) fn addresses(environment: &Environment, host: &Domain, origins: &BTreeSet<IpAddr>) -> Result<Vec<RecordSet>, DnsError> {
    let ttl = environment.ingress.as_ref().and_then(|entry| entry.ttl).map_or(Ttl::Automatic, |seconds| Ttl::Seconds(seconds.get()));
    RecordSet::addresses(host.as_ref(), ttl, origins.iter().copied())
}

pub(crate) fn drifted(environment: &Environment, state: &Snapshot, host: &Domain, origins: Option<&BTreeSet<IpAddr>>) -> Result<Option<ResourceObservation>, DeploymentError> {
    let held = standing(state, &Segment::Route(host.clone()).into())?;
    if held.is_empty() {
        return Ok(None);
    }
    let wanted = origins.filter(|origins| !origins.is_empty()).map(|origins| addresses(environment, host, origins)).transpose()?;
    let differs = held.iter().any(RecordSet::is_proxied) == origins.is_some() || wanted.is_some_and(|wanted| wanted != held);
    Ok(differs.then(|| ResourceObservation {
        status: ObservedState::Differs(BTreeSet::from(["addresses".to_owned()])),
        effects: (Interruption::None, DataEffect::None),
        shown: json!({ "addresses": origins }),
    }))
}

// --- [ENTRANCES]

pub(crate) fn former<'placement>(placement: &'placement Placement, state: &Snapshot) -> Result<BTreeSet<&'placement Domain>, DeploymentError> {
    let public = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public);
    let leaving = public.map(|Addressed { address, route }| {
        let known = state.record(&Segment::Route(address.fqdn.clone()).into());
        let values = known.into_iter().flat_map(|record| iter::chain(record.outputs().and_then(|outputs| outputs.values.get(PUBLISHED)), record.open().and_then(|open| open.receipt.as_ref())));
        let published = values.map(serde_path_to_error::deserialize::<_, Published>);
        let leaves = published.process_results(|mut published| published.any(|held| held.leaves(route.edge.is_some())))?;
        Ok::<_, DeploymentError>(leaves.then_some(&address.fqdn))
    });
    leaving.filter_map(Result::transpose).collect()
}

pub(crate) fn expiry(state: &Snapshot, concerns: impl Fn(&Address) -> bool) -> Result<Option<Duration>, DeploymentError> {
    let concerned = state.records.iter().filter(|(address, _)| concerns(address));
    let published = concerned.filter_map(|(_, record)| record.outputs().or_else(|| record.removed())?.values.get(PUBLISHED)).map(serde_path_to_error::deserialize::<_, Published>);
    let latest = published.process_results(|held| held.filter_map(|held| held.publication.cached_until()).max())?;
    Ok(latest.and_then(|until| Duration::try_from(until.duration_since(Timestamp::now())).ok()))
}

pub(crate) async fn leave(project: &Project, accounts: &Accounts, claim: &Claim, former: &BTreeSet<&Domain>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let leaving = former.iter().map(async |&host| {
        let address = Address::from(Segment::Route(host.clone()));
        let Some(held) = state.output::<Published>(&address, PUBLISHED)? else { return Ok(None) };
        let is_direct = !held.publication.desired.iter().any(RecordSet::is_proxied);
        if is_direct && let Some(zone) = held.opened(accounts).await? {
            Box::pin(leave_edge((project, accounts), claim, &zone, &held.declared, host)).await?;
        }
        Ok::<_, DeploymentError>(Some((address, serde_json::to_value(Published { is_moving: false, ..held })?)))
    });
    let (settled, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().partition_result();
    DeploymentError::all(failures)?;
    let settling = claim.update(|draft| {
        for (address, published) in settled.into_iter().flatten() {
            if let Some(kept) = draft.records.get_mut(&address).and_then(Record::outputs_mut) {
                kept.values.insert(PUBLISHED.to_owned(), published);
            }
        }
        Ok(())
    });
    settling.await
}

async fn leave_edge((project, accounts): (&Project, &Accounts), claim: &Claim, zone: &ZoneClient, declared: &DnsZone, host: &Domain) -> Result<(), DeploymentError> {
    let Some(rules) = accounts.cache_rules(declared, zone.zone())? else { return Ok(()) };
    claim.admit().await?;
    let state = claim.state();
    let (uncached, unrouted) = tokio::join!(rules.withdraw(host.as_ref(), ownership::owner(project)), edge::withdraw(accounts, &state, declared, host));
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
    let Some((host, leaving)) = withdrawal(address, state)? else { return Ok(None) };
    let docker = gateway(&leaving.gateway)?;
    let planned = async {
        let Some(zone) = leaving.opened(accounts).await? else { return Ok(BTreeSet::new()) };
        let plan = zone.plan(&leaving.publication, true).await?;
        Ok::<_, DeploymentError>(plan.changes().iter().flat_map(|change| &change.previous).cloned().collect())
    };
    let (asked, records) = tokio::join!(unrouted(project, docker, address, host), planned);
    asked.and(records.map(Some))
}

pub(crate) async fn withdraw<'docker>(
    project: &Project,
    accounts: &Accounts,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    claim: &Claim,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let Some((host, leaving)) = withdrawal(address, state)? else { return Ok(Outputs::default()) };
    let Some(zone) = leaving.opened(accounts).await? else { return Ok(Outputs::default()) };
    let is_sent = step.receipt::<Published>()?.is_some();
    let (plan, delegated) = tokio::join!(zone.plan(&leaving.publication, true), zone.zone().observed.is_delegated());
    let (plan, is_delegated) = (plan?, delegated?);
    if !is_sent || !plan.changes().is_empty() {
        step.remaining()?;
        unrouted(project, docker(&leaving.gateway), address, host).await?;
        step.submit(&leaving).await?;
    }
    let publication = match (is_delegated, step.remaining()) {
        (true, Ok(left)) => zone.settle(&plan, left).await?,
        (true, Err(_)) => zone.confirm(&leaving.publication, &[], operation_timeout(address)).await?,
        (false, _) => {
            zone.apply(&plan).await?;
            leaving.publication.clone().settled(Timestamp::now())
        }
    };
    if leaving.is_moving || leaving.publication.previous.iter().any(RecordSet::is_proxied) {
        leave_edge((project, accounts), claim, &zone, &leaving.declared, host).await?;
    }
    let cached = publication.cached.iter().filter(|held| !held.records.is_proxied()).cloned().collect();
    Ok(Published { is_moving: false, publication: Publication { cached, ..publication }, ..leaving }.outputs()?)
}

fn withdrawal<'address>(address: &'address Address, state: &Snapshot) -> Result<Option<(&'address Domain, Published)>, DeploymentError> {
    let [Segment::Route(host)] = address.segments() else { return Err(refused(address, "names no public host")) };
    let is_publishing = state.record(address).and_then(Record::open).is_some_and(|open| open.action != Action::Remove && open.receipt.is_some());
    (!is_publishing).ok_or_else(|| refused(address, "has an unfinished publication. Finish it with `state repair`, or declare the route again and run `apply`"))?;
    let managed = state.output::<Published>(address, PUBLISHED)?.filter(|held| held.publication.zone.observed.provider.is_some());
    Ok(managed.map(|held| (host, Published { publication: held.publication.withdrawn(), ..held })))
}

async fn unrouted(project: &Project, docker: Option<&Docker>, address: &Address, host: &Domain) -> Result<(), DeploymentError> {
    let proxy = OptionFuture::from(docker.map(|docker| running_proxy(docker, project))).await.transpose()?.flatten();
    let loaded = OptionFuture::from(proxy.as_ref().map(Proxy::loaded)).await.transpose()?;
    let is_routed = loaded.is_some_and(|loaded| [Entry::Edge, Entry::Public, Entry::Tls].into_iter().any(|entry| loaded.routes_host(entry.into(), host.as_ref())));
    (!is_routed).ok_or_else(|| refused(address, "is still routed by the proxy. Run `apply` to take its route down first"))
}

// --- [ZONES]

pub(crate) fn declared(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    environment.zones().filter_map(|(_, zone)| Some((zone.id().into(), zone, zone.managed()?.0)))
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
    if let Some((bound, held)) = held(accounts, state, &step.change.address).await? {
        step.remove::<Zone>(bound.managed()?, &held).await?;
    }
    Ok(Outputs::default())
}

pub(crate) async fn others(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
    let Some((bound, _)) = held(accounts, state, address).await? else { return Ok(BTreeSet::new()) };
    let published = state.standing().filter(|held| held.kind() == Kind::Route).map(|route| standing(state, route));
    let known = published.flatten_ok().map_ok(|set| set.key().clone()).collect::<Result<_, _>>()?;
    Ok(bound.other_records(&known).await?.iter().map(ToString::to_string).collect())
}

pub(crate) async fn held(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<Option<(ZoneClient, Recorded)>, DeploymentError> {
    let work = state.record(address).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
    let Some((work, held)) = work.zip(state.held(address)?) else { return Ok(None) };
    let declared = serde_path_to_error::deserialize::<_, DnsZone>(work)?;
    let id = declared.managed().and_then(|(origin, _)| origin.id());
    let Some(bound) = opened(accounts, &declared, id, held.account.as_deref()).await? else { return Ok(None) };
    let is_same = bound.zone().is(bound.managed()?.provider(), &held.identity);
    is_same.then_some(Some((bound, held))).ok_or_else(|| refused(address, "has a different native identity from the recorded one"))
}

async fn opened(accounts: &Accounts, declared: &DnsZone, id: Option<&str>, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
    let Some(provider) = accounts.zone_provider(declared).await? else { return Ok(None) };
    let domain = declared.id().domain().as_ref();
    match ZoneClient::open(Arc::clone(&provider), domain, id).await {
        Err(DnsError::Provider(gone)) if gone.refusal() == Some(Refusal::Absent) => Ok(provider.verify_account(domain, account).await.map(|()| None)?),
        bound => Ok(bound.map(Some)?),
    }
}
