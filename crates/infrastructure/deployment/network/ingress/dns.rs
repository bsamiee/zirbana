use core::{iter, net::IpAddr, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, izip};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{environment::Environment, names::Domain, provider::DnsZone};
use zirbana_accounts::{Identity, ObjectReference, Refusal};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient};
use zirbana_dns::{
    DnsError,
    changes::{RecordPlan, RecordSets},
    publications::Publication,
};
use zirbana_docker::{Docker, Project};
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_reverse_proxy::traefik::Proxy;

use super::{Entry, Ingress, edge, running_proxy};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::suppliers::obtain;
use crate::changes::comparison::{Difference, Field, Reading};
use crate::changes::{ObservedState, ResourceObservation, operation_timeout};
use crate::errors::refused;
use crate::host::ownership;
use crate::operator::Operator;
use crate::state::{Claim, Snapshot, object};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PUBLISHED: &str = "published";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Entrance<'observed> {
    Addresses(&'observed BTreeSet<IpAddr>),
    Tunnel(&'observed str),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Published {
    gateway: Id<{ Kind::Machine }>,
    declared: DnsZone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    #[serde(default)]
    is_moving: bool,
    publication: Publication,
}

impl Rename for Published {
    fn renamed(self, renames: &Renames) -> Self { Self { gateway: self.gateway.renamed(renames), ..self } }
}

impl Published {
    pub(super) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(PUBLISHED, self) }

    fn belongs_to(&self, zone: &ZoneClient, account: Option<&str>) -> bool { zone.is(&self.publication.zone) && self.account.as_deref().is_none_or(|expected| account == Some(expected)) }

    pub(crate) fn claims(&self, zone: &ZoneClient, account: Option<&str>, row: &zirbana_accounts::Observation<zirbana_dns::changes::Record>) -> bool {
        let claimed = self.publication.desired();
        self.belongs_to(zone, account)
            && claimed.iter().any(|set| set.key() == &row.observed.key)
            && match &row.owner {
                Some(_) => row.is_owned_by(self.publication.owner),
                None => row.observed.value.as_ref().is_some_and(|set| set.is_part_of(claimed)),
            }
    }

    fn leaves(&self, is_proxied: bool) -> bool { self.is_moving || self.publication.desired().iter().any(|records| records.is_proxied() != is_proxied) }

    async fn opened(&self, accounts: &Accounts) -> Result<Option<ZoneClient>, DeploymentError> { opened(accounts, &self.declared, &self.publication.zone.identity.id, self.account.as_deref()).await }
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
        let is_open = sent.is_some() || standing.as_ref().is_some_and(|held| held.publication.previous() != held.publication.desired());
        let account = zone.account().await?;
        let owner = ownership::owner(self.gateway.project);
        let (earlier, is_moving) = match sent.or(standing) {
            None => (Publication::new(zone.zone().clone(), owner, Vec::new()), false),
            Some(held) if held.belongs_to(zone, account.as_deref()) => {
                let moving = held.leaves(desired.iter().any(RecordSet::is_proxied));
                (held.publication, moving)
            }
            Some(held) => {
                let (other, now) = (&held.publication.zone.observed, &zone.zone().observed);
                return Err(refused(address, format!("has records in {other}, where {now} serves it now. Leave the route out, withdraw it with `destroy` and declare it again")));
            }
        };
        let is_resumed = is_open && earlier.desired() == desired;
        let begun = OptionFuture::from((is_open && !is_resumed).then(|| zone.plan(&earlier, true))).await.transpose()?.filter(RecordPlan::is_begun);
        let earlier = match begun {
            Some(plan) => settle(zone, &plan, step).await?,
            None => earlier,
        };
        let publication = Publication { zone: zone.zone().clone(), owner, ..earlier.revised(desired) };
        let plan = zone.plan(&publication, is_resumed).await?;
        let is_due = publication.previous() != publication.desired() || !plan.changes().is_empty();
        let sending = Published { gateway: self.gateway.owner.clone(), declared: declared.clone(), account, is_moving, publication };
        if is_due {
            step.admit().await?;
            step.submit(&sending).await?;
        }
        Ok(Published { publication: settle(zone, &plan, step).await?, ..sending })
    }
}

async fn settle(zone: &ZoneClient, plan: &RecordPlan, step: &Step<'_, Address, DeploymentError>) -> Result<Publication, DeploymentError> {
    zone.zone().observed.require_public()?;
    step.admit().await?;
    let operations = step.bounded(zone.apply(plan)).await??;
    Ok(step.unless_drained(zone.confirm(plan.publication(), &operations, step.remaining()?)).await??)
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
    let confirmed = step.unless_drained(zone.confirm(publication, &[], operation_timeout(address))).await??;
    Ok(Published { publication: confirmed, ..sent }.outputs()?)
}

pub(crate) async fn close(claim: &Claim, address: &Address, order: &Request<Address>) -> Result<(), DeploymentError> {
    let sent = order.receipt.as_ref().ok_or_else(|| refused(address, "has no recorded publication"))?;
    let outputs = Outputs::default().with(PUBLISHED, sent)?;
    Ok(claim.record(address, |record| record.complete(outputs)).await?)
}

pub(super) fn standing(state: &Snapshot, address: &Address) -> Result<Vec<RecordSet>, DeploymentError> {
    Ok(state.output::<Published>(address, PUBLISHED)?.map_or_default(|held| held.publication.desired().to_vec()))
}

pub(super) fn addresses(environment: &Environment, host: &Domain, origins: &BTreeSet<IpAddr>) -> Result<Vec<RecordSet>, DnsError> {
    let ttl = environment.ingress.as_ref().and_then(|entry| entry.ttl);
    RecordSet::addresses(host.as_ref(), ttl.into(), origins.iter().copied())
}

pub(super) fn tunnel(host: &Domain, hostname: &str) -> Result<Vec<RecordSet>, DnsError> { Ok(vec![RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [hostname])?.proxied()?]) }

// --- [DRIFT]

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
        ..
    }))
}

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &Snapshot,
    address: &Address,
    host: &Domain,
    route: Option<&Addressed>,
    entrance: Option<Entrance<'_>>,
) -> Result<(Option<Difference>, Vec<DnsError>), DeploymentError> {
    if state.record(address).and_then(Record::open).is_some() {
        return Err(refused(address, "the DNS publication is still in progress"));
    }
    let recorded = state.output::<Published>(address, PUBLISHED)?;
    let declared_zone = route.map(|route| &route.address.zone);
    let zone = match (&recorded, declared_zone) {
        (Some(recorded), _) if recorded.declared.managed().is_none() => Some(accounts.zone_client(&recorded.declared).await?),
        (Some(recorded), _) => recorded.opened(accounts).await?,
        (None, Some(zone)) => Some(accounts.zone_client(zone).await?),
        (None, None) => None,
    };
    if let Some(held) = &recorded
        && zone.as_ref().is_none_or(|zone| !zone.is(&held.publication.zone))
    {
        let identity = |found: &zirbana_accounts::Observation<Zone>| json!({ "identity": found.identity, "provider": found.observed.provider, "account": found.observed.account });
        let changed = Field::compared("zone", [Reading::Unknown, identity(&held.publication.zone).into(), zone.as_ref().map(|zone| identity(zone.zone())).into()]);
        return Ok((Difference::of(address.clone(), None, changed), Vec::new()));
    }
    let settled = recorded.as_ref().map(|recorded| recorded.publication.desired());
    let desired = match (route, entrance) {
        (None, _) => Some(Vec::new()),
        (Some(route), _) if recorded.as_ref().is_some_and(|recorded| recorded.declared.id() != route.address.zone.id()) => Some(Vec::new()),
        (Some(_), Some(Entrance::Tunnel(hostname))) => Some(tunnel(host, hostname)?),
        (Some(_), Some(Entrance::Addresses(origins))) if !origins.is_empty() => Some(addresses(environment, host, origins)?),
        (Some(_), Some(Entrance::Addresses(_)) | None) => None,
    };
    let requested = settled.into_iter().chain(desired.as_deref()).flatten().unique_by(|set| set.key()).cloned().collect::<Vec<_>>();
    let RecordSets { sets: observed, unread } = match zone.as_ref() {
        Some(zone) if !requested.is_empty() => zone.record_sets(&requested).await?,
        _ => RecordSets::default(),
    };
    let observations = [desired.as_deref(), settled, Some(observed.as_slice())];
    let external = zone.as_ref().is_some_and(|zone| zone.zone().observed.provider.is_none());
    let keys = requested.iter().chain(&observed).map(RecordSet::key).unique();
    let fields = keys.flat_map(|key| {
        let [stated, held, live] = observations.map(|sets| sets.map(|records| records.iter().filter(|set| set.key() == key)));
        let known = [stated, held.filter(|sets| sets.clone().next().is_some()), live.filter(|_| !unread.contains_key(key))];
        let [declared, prior, actual] = known.map(|sets| readings(sets, external));
        izip!(["values", "ttl", "proxied"], declared, prior, actual).filter_map(move |(field, declared, prior, actual)| Field::compared(format!("{key}.{field}"), [declared, prior, actual]))
    });
    let difference = Difference::of(address.clone(), None, fields);
    Ok((difference, unread.into_values().collect()))
}

fn readings<'set>(sets: Option<impl Iterator<Item = &'set RecordSet> + Clone>, external: bool) -> [Reading; 3] {
    let Some(sets) = sets else { return [const { Reading::Unknown }; 3] };
    let Some(_) = sets.clone().next() else { return [const { Reading::Absent }; 3] };
    let values = sets.clone().flat_map(RecordSet::zone_values).sorted_unstable().map(Value::String).collect();
    let per_value = |read: fn(&RecordSet) -> Value| {
        let fields = sets.clone().flat_map(|set| set.zone_values().map(move |value| (value, read(set))));
        Reading::from(Value::Object(fields.collect()))
    };
    let ttl = match sets.clone().map(RecordSet::ttl).all_equal_value() {
        Ok(Ttl::Automatic) if external => Reading::Unknown,
        Ok(shared) => Reading::from(lifetime(shared)),
        Err(_) => per_value(|set| lifetime(set.ttl())),
    };
    let proxied = match sets.clone().map(RecordSet::is_proxied).all_equal_value() {
        Ok(shared) => Reading::from(Value::Bool(shared)),
        Err(_) => per_value(|set| set.is_proxied().into()),
    };
    [Value::Array(values).into(), ttl, proxied]
}

fn lifetime(ttl: Ttl) -> Value {
    match ttl {
        Ttl::Automatic => json!("automatic"),
        Ttl::Seconds(seconds) => seconds.into(),
    }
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
    let published = concerned.filter_map(|(_, record)| record.outputs().or_else(|| record.removed()?.outputs())?.values.get(PUBLISHED)).map(serde_path_to_error::deserialize::<_, Published>);
    let latest = published.process_results(|held| held.filter_map(|held| held.publication.cached_until()).max())?;
    Ok(latest.and_then(|until| Duration::try_from(until.duration_since(Timestamp::now())).ok()))
}

pub(crate) async fn leave(project: &Project, accounts: &Accounts, claim: &Claim, former: &BTreeSet<&Domain>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let leaving = former.iter().map(async |&host| {
        let address = Address::from(Segment::Route(host.clone()));
        let Some(held) = state.output::<Published>(&address, PUBLISHED)? else { return Ok(None) };
        let is_direct = !held.publication.desired().iter().any(RecordSet::is_proxied);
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
    let Some(rules) = accounts.cache_rules(declared, zone.zone()).await? else { return Ok(()) };
    claim.admit().await?;
    let state = claim.state();
    let (uncached, unrouted) = tokio::join!(rules.withdraw(host.as_ref(), ownership::owner(project)), edge::withdraw(accounts, &state, declared, host));
    DeploymentError::all(uncached.err().map(DeploymentError::from).into_iter().chain(unrouted.err()))
}

// --- [WITHDRAWAL]

pub(crate) fn routed_resources(state: &Snapshot, remains: impl Fn(&Address) -> bool) -> Result<BTreeSet<Address>, DeploymentError> {
    let routes = state.records.iter().filter(|(address, record)| address.kind() == Kind::Route && !record.is_vacant() && remains(address));
    let records = routes.flat_map(|(_, record)| iter::chain(record.outputs().and_then(|outputs| outputs.values.get(PUBLISHED)), record.open().and_then(|open| open.receipt.as_ref())));
    let resources = records.map(serde_path_to_error::deserialize::<_, Published>).map_ok(|held| {
        let proxied = held.is_moving || held.publication.desired().iter().chain(held.publication.previous()).any(RecordSet::is_proxied);
        iter::once(Address::from(held.declared.id())).chain(proxied.then(|| edge::tunnel_of(&held.declared)))
    });
    Ok(resources.flatten_ok().collect::<Result<_, _>>()?)
}

pub(crate) async fn withdrawn<'docker>(
    operator: &Operator<'_>,
    gateway: impl Fn(&Id<{ Kind::Machine }>) -> Result<Option<&'docker Docker>, DeploymentError>,
    address: &Address,
    state: &Snapshot,
) -> Result<Option<BTreeSet<RecordSet>>, DeploymentError> {
    let Some((host, leaving)) = withdrawal(address, state)? else { return Ok(None) };
    let docker = gateway(&leaving.gateway)?;
    let planned = async {
        let Some(zone) = leaving.opened(operator.supplier_accounts().await?).await? else { return Ok(BTreeSet::new()) };
        let plan = zone.plan(&leaving.publication, true).await?;
        Ok::<_, DeploymentError>(plan.changes().iter().flat_map(|change| &change.previous).cloned().collect())
    };
    let (asked, records) = tokio::join!(unrouted(&operator.project, docker, address, host), planned);
    asked.and(records.map(Some))
}

pub(crate) async fn withdraw<'docker>(
    operator: &Operator<'_>,
    docker: impl Fn(&Id<{ Kind::Machine }>) -> Option<&'docker Docker>,
    claim: &Claim,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let Some((host, leaving)) = withdrawal(address, state)? else { return Ok(Outputs::default()) };
    let (project, accounts) = (&operator.project, operator.supplier_accounts().await?);
    let Some(zone) = step.unless_drained(leaving.opened(accounts)).await?? else { return Ok(Outputs::default()) };
    let is_sent = step.receipt::<Published>()?.is_some();
    let (plan, delegated) = step.unless_drained(async { tokio::join!(zone.plan(&leaving.publication, true), zone.zone().observed.is_delegated()) }).await?;
    let (plan, is_delegated) = (plan?, delegated?);
    if !is_sent || !plan.changes().is_empty() {
        step.admit().await?;
        unrouted(project, docker(&leaving.gateway), address, host).await?;
        step.submit(&leaving).await?;
    }
    let publication = match (is_delegated, plan.changes().is_empty()) {
        (true, true) => step.unless_drained(zone.confirm(&leaving.publication, &[], operation_timeout(address))).await??,
        (true, false) => settle(&zone, &plan, step).await?,
        (false, _) => {
            step.bounded(zone.apply(&plan)).await??;
            leaving.publication.clone().settled(Timestamp::now())
        }
    };
    if leaving.is_moving || leaving.publication.previous().iter().any(RecordSet::is_proxied) {
        step.admit().await?;
        leave_edge((project, accounts), claim, &zone, &leaving.declared, host).await?;
    }
    let cached = publication.cached.iter().filter(|held| !held.records.is_proxied()).cloned().collect();
    Ok(Published { is_moving: false, publication: Publication { cached, ..publication }, ..leaving }.outputs()?)
}

fn withdrawal<'address>(address: &'address Address, state: &Snapshot) -> Result<Option<(&'address Domain, Published)>, DeploymentError> {
    let [Segment::Route(host)] = address.segments() else { return Err(refused(address, "names no public host")) };
    let is_publishing = state.record(address).and_then(Record::open).is_some_and(|open| open.action != Action::Remove);
    (!is_publishing).ok_or_else(|| refused(address, "has an unfinished publication. Finish it with `state repair`, or declare the route again and run `apply`"))?;
    let managed = state.output::<Published>(address, PUBLISHED)?.filter(|held| held.publication.zone.observed.provider.is_some());
    Ok(managed.map(|held| (host, Published { publication: held.publication.withdrawn(), ..held })))
}

async fn unrouted(project: &Project, docker: Option<&Docker>, address: &Address, host: &Domain) -> Result<(), DeploymentError> {
    let proxy = OptionFuture::from(docker.map(|docker| running_proxy(docker, project))).await.transpose()?.flatten();
    let loaded = OptionFuture::from(proxy.as_ref().map(Proxy::loaded)).await.transpose()?;
    let is_routed = loaded.is_some_and(|loaded| Entry::VISITORS.into_iter().any(|entry_point| loaded.routes_host(entry_point, host.as_ref())));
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
    let supplier = bound.managed()?;
    let (held, _) = obtain::<Zone>(supplier, origin, state.acquired(address, origin, Some(supplier.provider()))?, step, created).await?;
    object(step, &held, origin)
}

pub(crate) async fn release(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    if let Some((bound, held)) = held(accounts, state, &step.change.address).await? {
        step.remove::<Zone>(bound.managed()?, &held).await?;
    }
    Ok(Outputs::default())
}

pub(crate) async fn others(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
    let Some((bound, zone)) = held(accounts, state, address).await? else { return Ok(BTreeSet::new()) };
    let published = state.standing().filter(|held| held.kind() == Kind::Route).map(|route| state.output::<Published>(route, PUBLISHED));
    let known = published
        .flatten_ok()
        .filter_ok(|held| held.belongs_to(&bound, zone.account.as_deref()))
        .map_ok(|held| held.publication.desired().to_vec())
        .flatten_ok()
        .map_ok(|set| set.key().clone())
        .collect::<Result<_, _>>()?;
    Ok(bound.other_records(&known).await?.iter().map(ToString::to_string).collect())
}

pub(crate) async fn held(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<Option<(ZoneClient, ObjectReference)>, DeploymentError> {
    let work = state.record(address).and_then(|record| record.current.as_ref()).map(|request| &request.work);
    let Some((work, held)) = work.zip(state.removable(address)?) else { return Ok(None) };
    let declared = serde_path_to_error::deserialize::<_, DnsZone>(work)?;
    let Some(bound) = opened(accounts, &declared, &held.identity.id, held.account.as_deref()).await? else { return Ok(None) };
    let is_same = held.matches(bound.managed()?.provider(), bound.account().await?.as_deref(), bound.zone());
    is_same.then_some(Some((bound, held))).ok_or_else(|| refused(address, "has a different native identity from the recorded one"))
}

pub(crate) async fn opened(accounts: &Accounts, declared: &DnsZone, id: &str, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
    let Some(provider) = accounts.zone_provider(declared).await? else { return Ok(None) };
    let domain = declared.id().domain().as_ref();
    match ZoneClient::open(Arc::clone(&provider), domain, Some(id)).await {
        Err(DnsError::Provider(gone)) if gone.refusal() == Some(Refusal::Absent) => Ok(provider.verify_scope(domain, account, None).await.map(|()| None)?),
        Ok(bound)
            if let Some(expected) = account
                && bound.account().await?.as_deref() != Some(expected) =>
            Err(provider.provider().refuse(domain, "the zone is in another account").into()),
        bound => Ok(bound.map(Some)?),
    }
}
