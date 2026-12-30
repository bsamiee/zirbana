use core::{iter, net::IpAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools, izip};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::{Addressed, Edge, Issuance, Visibility};
use zirbana_accounts::{Identity, ObjectReference, Observation, Provider, Refusal, is_same};
use zirbana_certificates::Domain;
use zirbana_dns::propagation::Propagation;
use zirbana_dns::records::{RecordSet, Settings, Ttl};
use zirbana_dns::zones::{Record as ZoneRecord, Zone};
use zirbana_dns::{DnsError, Publication, Stage, ZoneClient};
use zirbana_edge::Tunnel;
use zirbana_provisioning::errors::{Pending, StepError};
use zirbana_provisioning::execution::{self, Step};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Interruption, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{self, Next, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_reverse_proxy::traefik::RouteError;
use zirbana_state::StateFailure;

use super::moves::{Authority, Turn, is_elsewhere};
use super::{Entrances, edge};
use crate::DeploymentError;
use crate::accounts::providers::ServedRecords;
use crate::accounts::{AccountError, Accounts};
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::operation_timeout;
use crate::errors::refused;
use crate::host::ownership;
use crate::operator::Operator;
use crate::state::work::observed::Observed;
use crate::state::work::routes::{Announcement, Carrier, Exposure, HostnameRecords};
use crate::state::work::{self, Infrastructure, Resource, Settled, Supplied};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(5);

const TURN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

impl HostnameRecords {
    fn of(record: &Record<Infrastructure>) -> Option<&Self> {
        let open = record.open().and_then(|open| Announcement::receipt(open.receipt.as_ref()?));
        open.or_else(|| record.outputs_of::<Announcement>())
    }

    fn copies(&self) -> impl Iterator<Item = &Publication> { iter::chain([&self.publication], &self.mirror) }

    fn is_withdrawn(&self) -> bool { self.sets().next().is_none() }

    fn sets(&self) -> impl Iterator<Item = &RecordSet> { self.copies().flat_map(|copy| iter::chain(copy.former(), &copy.records)) }

    fn cached_until(&self) -> Option<Timestamp> { self.copies().filter_map(Publication::cached_until).max() }

    fn leads_to(&self, addresses: &BTreeSet<IpAddr>) -> bool { self.sets().flat_map(listed).any(|address| addresses.contains(&address)) }

    fn publishes(&self, visibility: Visibility, records: &BTreeSet<RecordSet>) -> bool { self.visibility == visibility && self.publication.records == *records }

    fn leaves(&self, is_proxied: bool) -> bool { self.is_moving || self.publication.records.iter().any(|records| records.is_proxied() != is_proxied) }

    fn is_at(&self, zone: &ZoneClient, account: Option<&str>) -> bool { zone.is(&self.publication.zone) && self.account.as_deref().is_none_or(|known| account == Some(known)) }

    fn is_served(&self, served: &ServedRecords) -> bool {
        self.publication.records.iter().all(|records| served.get(records.key()).is_some_and(|sets| sets.as_ref().is_ok_and(|sets| sets.as_slice() == [records.clone()])))
    }

    pub(crate) fn claims(&self, zone: &ZoneClient, account: Option<&str>, row: &Observation<ZoneRecord>) -> bool {
        let is_ours = |Publication { owner, records, .. }: &Publication| match &row.owner {
            Some(_) => row.is_owned_by(*owner),
            None => row.observed.content.set().is_some_and(|set| set.is_part_of(records)),
        };
        let mirrored = self.mirror.iter().filter(|mirror| zone.is(&mirror.zone));
        let mut standing = iter::chain(self.is_at(zone, account).then_some(&self.publication), mirrored);
        standing.any(|copy| is_ours(copy) && copy.records.iter().any(|set| *set.key() == row.observed.key))
    }
}

struct Naming<'zone> {
    address: Address,
    visibility: Visibility,
    work: &'zone Announcement,
    project: &'zone zirbana_docker::Project,
}

impl Naming<'_> {
    async fn publish(&self, claim: &Claim, authority: &Authority, records: BTreeSet<RecordSet>, patience: Duration) -> Result<HostnameRecords, DeploymentError> {
        let Authority { declared, zone, .. } = authority;
        let (state, account) = (claim.state(), zone.account().await?);
        let record = state.record(&self.address);
        let current = match record.and_then(HostnameRecords::of) {
            Some(known) if known.is_at(zone, account.as_deref()) => known.clone(),
            Some(known) if let Some(arrived) = known.mirror.as_ref().filter(|mirror| zone.is(&mirror.zone)) => HostnameRecords { publication: arrived.clone(), mirror: None, ..known.clone() },
            Some(known) if !known.is_withdrawn() => {
                let (other, now) = (&known.publication.zone.observed, &zone.zone().observed);
                let reason = format!("has records in {other}, where {now} serves it now. Leave the route out, withdraw it with `destroy` and declare it again");
                return Err(refused(&self.address.subject(), reason));
            }
            Some(_) | None => {
                let publication = Publication::new(zone.zone().clone(), ownership::owner(self.project), []);
                HostnameRecords { declared: Box::new(declared.clone()), account: account.clone(), visibility: self.visibility, is_moving: false, publication, mirror: None }
            }
        };
        let is_open = record.and_then(Record::open).is_some();
        if !is_open && !is_elsewhere(&current.declared, declared) && current.publishes(self.visibility, &records) && is_served(zone, &current.publication).await? {
            return Ok(current);
        }
        let is_moving = current.leaves(records.iter().any(RecordSet::is_proxied));
        let (publication, mirror) = authority.revised((current.publication, current.mirror), records)?;
        let revised = HostnameRecords { declared: Box::new(declared.clone()), account, visibility: self.visibility, is_moving, publication, mirror };
        let is_unsent = revised.copies().any(|copy| matches!(copy.stage, Stage::Unsent { .. }));
        let first = if is_unsent { advanced(authority, revised).await?.0 } else { revised };
        let advance = async |current: HostnameRecords| {
            let (stage, turn) = advanced(authority, current).await?;
            Ok(match turn {
                Turn::Stage => Next::Stage(stage),
                Turn::Served => Next::Complete(stage),
                Turn::Wait { after, reason } => Next::Wait { stage, until: Until::After(after.unwrap_or(PAUSE)), reason: Report::new(reason).to_string() },
            })
        };
        perform((claim, &self.address), (self.work, first), patience, advance).await
    }
}

// --- [READINGS]

pub(crate) struct Destinations<'plan> {
    pub exposure: Option<Exposure>,
    pub tunnels: &'plan BTreeMap<Address, Option<Observation<Tunnel>>>,
}

struct Served {
    zone: ZoneClient,
    next: Option<ZoneClient>,
    records: ServedRecords,
}

struct Name<'plan> {
    host: &'plan Hostname,
    routed: Option<&'plan Addressed>,
    known: Option<&'plan HostnameRecords>,
    is_open: bool,
    changes_supplier: bool,
    desired: Option<BTreeSet<RecordSet>>,
}

impl<'plan> Name<'plan> {
    fn new(
        (environment, state): (&Environment, &'plan Snapshot),
        host: &'plan Hostname,
        routed: Option<&'plan Addressed>,
        Destinations { exposure, tunnels }: &Destinations<'_>,
    ) -> Result<Self, DnsError> {
        let known = state.name(host).filter(|known| !known.is_withdrawn());
        let desired = match (routed, known) {
            (None, _) => Some(BTreeSet::new()),
            (Some(routed), Some(known)) if known.declared.id() != routed.zone.id() => Some(BTreeSet::new()),
            (Some(Addressed { route, zone, .. }), _) => match &route.edge {
                Some(_) => tunnels.get(&edge::tunnel_of(zone)).and_then(Option::as_ref).map(|tunnel| behind(host, &tunnel.observed.hostname)).transpose()?,
                None => {
                    let (addresses, hostnames) = state.answering_gateways(environment.ingress.as_ref(), (host, route.visibility));
                    let exposed = exposure.as_ref().map(|exposure| exposure.addresses(route.visibility) | &addresses);
                    exposed.map(|addresses| entered(host, lifetime(environment), addresses, &hostnames)).transpose()?.flatten()
                }
            },
        };
        let is_open = state.record(&address(host).operation()).and_then(Record::open).is_some();
        let changes_supplier = known.zip(routed).is_some_and(|(known, routed)| known.declared.id() == routed.zone.id() && state.is_moving(&routed.zone));
        Ok(Self { host, routed, known, is_open, changes_supplier, desired })
    }

    fn sets(&self) -> impl Iterator<Item = &RecordSet> { iter::chain(self.known.into_iter().flat_map(|known| &known.publication.records), self.desired.iter().flatten()) }

    fn state(&self) -> ObservedState {
        let differs = |field: &str| ObservedState::Differs(NEBTreeSet::new(field.to_owned()));
        let is_proxied = self.routed.is_some_and(|routed| routed.route.edge.is_some());
        let is_changed = |known: &HostnameRecords| {
            let is_led = self.routed.is_none_or(|routed| routed.route.visibility == known.visibility) && known.publication.records.iter().all(|records| records.is_proxied() == is_proxied);
            !is_led || self.desired.as_ref().is_some_and(|desired| *desired != known.publication.records)
        };
        match self.known {
            None => ObservedState::Absent,
            Some(_) if self.changes_supplier => differs("zone"),
            Some(_) if self.is_open => differs("publication"),
            Some(known) if is_changed(known) => differs("addresses"),
            Some(_) => ObservedState::Current,
        }
    }

    fn observation(&self, served: Option<&Result<Option<Served>, DeploymentError>>) -> ResourceObservation {
        let (fields, unread) = match served.filter(|_| !self.is_open) {
            None => (Vec::new(), None),
            Some(Err(error)) => (Vec::new(), Some(Report::new(error).to_string())),
            Some(Ok(served)) => self.fields(served.as_ref()),
        };
        let state = match (self.state(), unread) {
            (ObservedState::Current, Some(reason)) => ObservedState::Unread(reason),
            (state, _) => state,
        };
        let addresses = self.desired.as_ref().map(|desired| desired.iter().flat_map(listed).collect());
        ResourceObservation { state, effects: Some((Interruption::None, DataEffect::None)), fields: BTreeMap::from([(None, fields)]), observed: Some(Observed::Route { addresses }) }
    }

    fn fields(&self, served: Option<&Served>) -> (Vec<Field>, Option<String>) {
        if let Some(known) = self.known.filter(|known| served.is_none_or(|Served { zone, .. }| !zone.is(&known.publication.zone))) {
            let now = served.map(|Served { zone, .. }| identity(zone.zone()));
            return (Field::compared("zone", [Reading::Unknown, identity(&known.publication.zone).into(), now.into()]).into_iter().collect(), None);
        }
        let Some(Served { zone, next, records }) = served else { return (Vec::new(), None) };
        let now = || identity(zone.zone());
        let moved = next.as_ref().filter(|_| self.changes_supplier).and_then(|next| Field::compared("zone", [identity(next.zone()).into(), now().into(), now().into()]));
        let requested = self.sets().map(RecordSet::key).collect::<BTreeSet<_>>();
        let names = requested.iter().map(|key| &key.name).collect::<BTreeSet<_>>();
        let beside = records.iter().filter(|(key, sets)| names.contains(&key.name) && sets.as_ref().is_ok_and(|sets| !sets.is_empty())).map(|(key, _)| key);
        let is_external = zone.zone().observed.provider.is_none();
        let fields = requested.iter().copied().chain(beside).collect::<BTreeSet<_>>().into_iter().flat_map(|key| {
            let own = |sets: &BTreeSet<RecordSet>| sets.iter().filter(|set| set.key() == key).cloned().collect::<Vec<_>>();
            let recorded = self.known.map(|known| own(&known.publication.records)).filter(|sets| !sets.is_empty());
            let observed = records.get(key).and_then(|sets| sets.as_ref().ok()).cloned();
            let [declared, recorded, observed] = [self.desired.as_ref().map(own), recorded, observed].map(|sets| readings(sets.as_deref(), is_external));
            izip!(["values", "ttl", "proxied"], declared, recorded, observed)
                .filter_map(move |(field, declared, recorded, observed)| Field::compared(format!("{key}.{field}"), [declared, recorded, observed]))
        });
        let unread = requested.iter().filter_map(|key| Some(Report::new(records.get(*key)?.as_ref().err()?).to_string())).unique().join(", ");
        (moved.into_iter().chain(fields).collect(), (!unread.is_empty()).then_some(unread))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(super) fn address(host: &Hostname) -> Address { Segment::Route(host.clone()).into() }

fn listed(records: &RecordSet) -> impl Iterator<Item = IpAddr> { records.zone_values().filter_map(|value| value.parse().ok()) }

fn lifetime(environment: &Environment) -> Ttl { environment.ingress.as_ref().and_then(|ingress| ingress.ttl).into() }

fn entered(host: &Hostname, ttl: Ttl, addresses: BTreeSet<IpAddr>, hostnames: &BTreeSet<String>) -> Result<Option<BTreeSet<RecordSet>>, DnsError> {
    match hostnames.first().filter(|_| addresses.is_empty()) {
        Some(hostname) => Ok(Some(BTreeSet::from([RecordSet::parse(host.as_ref(), "CNAME", ttl, [hostname.as_str()])?]))),
        None => (!addresses.is_empty()).then(|| Ok(RecordSet::addresses(host.as_ref(), ttl, addresses)?.into_iter().collect())).transpose(),
    }
}

fn behind(host: &Hostname, tunnel: &str) -> Result<BTreeSet<RecordSet>, DnsError> { Ok(BTreeSet::from([RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [tunnel])?.proxied()?])) }

fn identity(zone: &Observation<Zone>) -> Value { json!({ "identity": zone.identity, "provider": zone.observed.provider, "account": zone.observed.account }) }

fn readings(sets: Option<&[RecordSet]>, is_external: bool) -> [Reading; 3] {
    let Some(sets) = sets else { return [const { Reading::Unknown }; 3] };
    let settings = RecordSet::by_value(sets);
    if settings.is_empty() {
        return [const { Reading::Absent }; 3];
    }
    let shared = |read: fn(&Settings) -> Value| {
        let shared = settings.values().map(read).all_equal_value();
        shared.unwrap_or_else(|_| settings.iter().map(|(value, settings)| (value.clone(), read(settings))).collect())
    };
    let is_stated = !is_external || settings.values().any(|settings| settings.ttl.is_some());
    let ttl = shared(|settings| settings.ttl.map_or_else(|| json!("automatic"), Value::from));
    [json!(settings.keys().collect::<Vec<_>>()).into(), Reading::known(is_stated.then_some(ttl)), shared(|settings| settings.proxied.into()).into()]
}

impl Snapshot {
    fn announced_records(&self) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> {
        self.operations.iter().filter_map(|(subject, record)| match subject.segments() {
            [Segment::Route(host)] => Some((host, HostnameRecords::of(record)?)),
            _ => None,
        })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> { self.announced_records().filter(|(_, records)| !records.is_withdrawn()) }

    pub(crate) fn name(&self, host: &Hostname) -> Option<&HostnameRecords> { HostnameRecords::of(self.record(&address(host).operation())?) }

    pub(crate) fn forget_names(&mut self, is_written: impl Fn(&Address) -> bool) {
        let now = Timestamp::now();
        let named = self.names().map(|(_, known)| Address::from(known.declared.id())).collect::<BTreeSet<_>>();
        let is_forgotten = |records: &HostnameRecords| records.is_withdrawn() && records.cached_until().is_none_or(|until| until <= now);
        let is_left = |subject: &Address, record: &Record<Infrastructure>| match subject.kind() {
            Kind::Route => record.open().is_none() && HostnameRecords::of(record).is_none_or(is_forgotten),
            Kind::Zone => record.open().is_none() || !named.contains(subject),
            _ => false,
        };
        self.operations.retain(|subject, record| !is_left(subject, record) || !is_written(&subject.operation()));
        let gateway = |entrance: &Address| Id::<{ Kind::Cluster }>::try_from(&entrance.parent()?).ok();
        let answers = |cluster: &Id<{ Kind::Cluster }>| self.publications.values().any(|publication| publication.clusters.routes(cluster).is_some_and(|traffic| !traffic.routes.is_empty()));
        let left = self.entrances.keys().filter_map(gateway).filter(|cluster| !(answers(cluster) || self.leads_to_gateway(cluster))).collect::<BTreeSet<_>>();
        self.entrances.retain(|entrance, _| !is_written(&entrance.operation()) || gateway(entrance).is_none_or(|cluster| !left.contains(&cluster)));
    }

    fn routed_to(&self, host: &Hostname, visibility: Visibility) -> BTreeSet<Address> {
        self.published().filter(|(_, publication)| publication.answers(host, visibility)).map(|(workload, _)| workload).collect()
    }

    pub(super) fn names_at(&self, addresses: &BTreeSet<IpAddr>) -> impl Iterator<Item = &Hostname> { self.names().filter(|(_, known)| known.leads_to(addresses)).map(|(host, _)| host) }

    pub(super) fn cached_until(&self, addresses: &BTreeSet<IpAddr>) -> Option<Timestamp> {
        let cached = self.announced_records().flat_map(|(_, known)| known.copies()).flat_map(|copy| &copy.cached);
        cached.filter(|cached| listed(&cached.records).any(|address| addresses.contains(&address))).map(|cached| cached.until).max()
    }

    pub(super) fn outdated_names(&self) -> Result<Vec<&Hostname>, DnsError> {
        let outdated = self.names().map(|(host, known)| {
            let is_open = self.record(&address(host).operation()).and_then(Record::open).is_some();
            Ok(self.desired_records(host, known)?.is_some_and(|desired| is_open || desired != known.publication.records).then_some(host))
        });
        outdated.filter_map(Result::transpose).collect()
    }

    fn desired_records(&self, host: &Hostname, known: &HostnameRecords) -> Result<Option<BTreeSet<RecordSet>>, DnsError> {
        let workloads = self.routed_to(host, known.visibility);
        let is_answered = |carrier: &Carrier| workloads.iter().all(|workload| self.publication(workload).is_some_and(|publication| publication.is_answered_by(carrier)));
        let answering = self.serving().filter(|(machine, _)| is_answered(&Carrier::Entrance(machine.clone())));
        let ingress = self.declared.as_ref().and_then(|environment| environment.ingress.as_ref());
        let (gateways, hostnames) = self.answering_gateways(ingress, (host, known.visibility));
        let addresses = answering.flat_map(|(_, entrance)| entrance.exposure.addresses(known.visibility)).copied().chain(gateways).collect::<BTreeSet<_>>();
        let ttl = known.publication.records.iter().find(|records| !records.is_proxied()).map(RecordSet::ttl);
        Ok(ttl.map(|ttl| entered(host, ttl, addresses, &hostnames)).transpose()?.flatten())
    }

    pub(super) fn names_lead_to(&self, addresses: &BTreeSet<IpAddr>, hostnames: &BTreeSet<String>) -> bool {
        let now = Timestamp::now();
        let leads = |records: &RecordSet| listed(records).any(|address| addresses.contains(&address)) || records.zone_values().any(|value| hostnames.contains(value.trim_end_matches('.')));
        let known = self.announced_records().map(|(_, known)| &known.publication);
        known.flat_map(|publication| publication.records.iter().chain(publication.cached.iter().filter(|cached| cached.until > now).map(|cached| &cached.records))).any(leads)
    }
}

// --- [PUBLICATION]

async fn is_served(zone: &ZoneClient, publication: &Publication) -> Result<bool, DnsError> {
    match zone.managed() {
        Ok(_) => Ok(zone.changes(publication).await?.is_empty()),
        Err(_) => Ok(zone.convergence(publication).await?.propagation.iter().all(Propagation::is_proven)),
    }
}

async fn advanced(authority: &Authority, HostnameRecords { publication, mirror, declared, account, visibility, is_moving }: HostnameRecords) -> Result<(HostnameRecords, Turn), DeploymentError> {
    let ((publication, mirror), turn) = authority.advance((publication, mirror)).await?;
    Ok((HostnameRecords { declared, account, visibility, is_moving, publication, mirror }, turn))
}

pub(super) async fn perform<K, P>(
    (claim, address): (&Claim, &Address),
    (work, first): (&K, P),
    patience: Duration,
    advance: impl AsyncFn(P) -> Result<Next<P, P>, DeploymentError>,
) -> Result<P, DeploymentError>
where
    K: Clone + Resource<Outputs = P, Secrets = ()>,
    P: Clone + procedure::Stage<Infrastructure>,
{
    let (state, within) = (claim.state(), Some(operation_timeout(&address.subject())));
    let record = state.record(address);
    let renew = |stored: &mut Record<Infrastructure>| {
        let open = stored.latest.as_mut().filter(|request| request.outcome.is_none())?;
        (open.work, open.receipt) = (work.clone().into(), Some(first.clone().into()));
        Some(Change { within, ..open.resumed(address.clone()) })
    };
    let is_open = record.and_then(Record::open).is_some();
    let resumed = OptionFuture::from(is_open.then(|| claim.record(address, renew))).await.transpose()?.flatten();
    let requested = || Change { address: address.clone(), action: Action::Run, reason: Reason::Requested, work: work.clone().into(), basis: record.and_then(Record::basis), within, .. };
    let change = resumed.unwrap_or_else(requested);
    let run: execution::Run<'_, Infrastructure, DeploymentError> = execution::Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), patience: Some(patience), records: Some(claim), .. };
    let performing = change.perform(&run, async |step| {
        let advancing = step.proceed(
            first.clone(),
            async |step, current: P| {
                step.admit().await?;
                advance(current).await
            },
            |_, _| Undo::Irreversible,
        );
        Ok(K::complete(advancing.await?, ()))
    });
    let performed = Box::pin(performing).await?;
    performed.outputs_of::<K>().cloned().ok_or_else(|| refused(address, "ended without its result"))
}

impl Entrances<'_> {
    pub(super) async fn operating<T>(&self, address: &Address, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.operating_on(BTreeSet::from([address.clone()]), work).await
    }

    pub(super) async fn operating_on<T>(&self, operations: BTreeSet<Address>, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        if operations.iter().all(|operation| self.claim.writes(operation)) {
            return work(self.claim).await;
        }
        let claim = self.claim.beside(operations).await?;
        let worked = work(&claim).await;
        let worked = claim.finish(worked).await?;
        self.claim.current().await?;
        Ok(worked)
    }

    pub(super) async fn briefly<T>(&self, address: &Address, command: String, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.connections.operator.briefly(self.claim, address, command, work).await
    }

    fn answering(&self, state: &Snapshot, claim: (&Hostname, Visibility)) -> BTreeSet<Id<{ Kind::Machine }>> {
        let routed = self.routed().filter(|routed| (&routed.hostname, routed.route.visibility) == claim).collect_vec();
        let is_led = |carrier: &Carrier, routed: &Addressed| state.publications.values().any(|publication| publication.is_answered_by(carrier) && publication.carries(routed.into()));
        let answers = |machine: &Id<{ Kind::Machine }>| routed.iter().all(|routed| is_led(&Carrier::Entrance(machine.clone()), routed));
        state.serving_machines().filter(|machine| self.is_declared(machine) && answers(machine)).collect()
    }

    fn records(&self, state: &Snapshot, Addressed { hostname, zone, route }: &Addressed) -> Result<BTreeSet<RecordSet>, DeploymentError> {
        if route.edge.is_some() {
            let tunnel = edge::tunnel_of(zone);
            let object = state.object(&tunnel).ok_or_else(|| refused(&tunnel, format!("does not exist yet, and {hostname} leads through it")))?;
            return Ok(behind(hostname, &Tunnel::hostname(&object.identity.id))?);
        }
        let answering = self.answering(state, (hostname, route.visibility));
        let (gateways, hostnames) = state.answering_gateways(self.connections.environment.ingress.as_ref(), (hostname, route.visibility));
        let exposed =
            answering.iter().filter_map(|machine| state.entrance(machine)).flat_map(|entrance| entrance.exposure.addresses(route.visibility)).copied().chain(gateways).collect::<BTreeSet<_>>();
        let rival = hostnames.iter().nth(usize::from(exposed.is_empty()));
        let shared = |rival: &String| {
            refused(&address(hostname), format!("leads to {rival}, as a gateway reports it, and to another entrance. DNS holds one such name or addresses, so leave one of the two out of `ingress`"))
        };
        rival.map_or(Ok(()), |rival| Err(shared(rival)))?;
        let has_gateway = self.connections.environment.ingress.as_ref().is_some_and(|ingress| ingress.gateways().next().is_some());
        let reason = match route.visibility {
            Visibility::Public if has_gateway =>
                "has no entrance that carries its routes and shows a public address. A gateway shows its own in its status, which the kubeconfig of its cluster has to be allowed to read",
            Visibility::Public => "has no entrance that carries its routes and shows a public address. State the one that leads to an entrance beside its machine in `ingress`",
            Visibility::Private => "has no entrance that carries its routes and holds an address in a declared subnet or in the mesh",
        };
        entered(hostname, lifetime(self.connections.environment), exposed, &hostnames)?.ok_or_else(|| refused(&address(hostname), reason))
    }

    pub(crate) async fn announce(&self, host: &Hostname, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let connections = self.connections;
        let routed = self.routed().filter(|routed| routed.is_published() && routed.hostname == *host).min_by_key(|routed| routed.route.visibility);
        let routed = routed.ok_or_else(|| refused(&address(host), "is led to no workload by a route whose hostname DNS answers"))?;
        let accounts = connections.operator.supplier_accounts().await?;
        Box::pin(self.move_zone(host, &routed.zone, step)).await?;
        let state = self.claim.current().await?;
        let Authority { declared, zone, .. } = &step.unless_drained(Box::pin(Authority::open(accounts, &state, &routed.zone))).await??;
        if let Some(Edge::Tunnel(tunnel)) = &routed.route.edge
            && let Some(rules) = step.unless_drained(accounts.cache_rules(declared, zone.zone())).await??
        {
            step.admit().await?;
            let project = ownership::owner(connections.project);
            step.bounded(async { if tunnel.cache { rules.respect_origin(host.as_ref(), project).await } else { rules.withdraw(host.as_ref(), project).await } }).await??;
        }
        let (former, account) = (state.name(host), zone.account().await?);
        let in_zone = || state.names().filter(|(_, known)| known.declared.id() == routed.zone.id()).flat_map(|(_, known)| &known.publication.records).cloned().collect();
        let served = step.unless_drained(accounts.served_records(zone, in_zone)).await??;
        let is_open = state.record(&address(host).operation()).and_then(Record::open).is_some();
        let desired = self.records(&state, routed)?;
        let is_led = |known: &HostnameRecords| known.is_at(zone, account.as_deref()) && !is_elsewhere(&known.declared, declared);
        let is_current = |known: &HostnameRecords| !is_open && is_led(known) && known.publishes(routed.route.visibility, &desired) && known.is_served(&served);
        let work = Announcement::new(routed, connections.environment.ingress.as_ref());
        let naming = Naming { address: address(host).operation(), visibility: routed.route.visibility, work: &work, project: connections.project };
        let authority = async |state: &Snapshot| Authority::open(accounts, state, &routed.zone).await;
        let is_ordered = self.is_ordered(routed, &state);
        if is_ordered && former.is_some_and(|known| known.publication.records.iter().any(RecordSet::is_proxied)) {
            let early = self.certify(host, step.remaining()? / 8, step).await?;
            early.unwrap_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"));
        }
        if !former.is_some_and(is_current) {
            self.publish_name(&naming, &authority, |state| self.records(state, routed), step).await?;
        }
        if is_ordered && let Err(error) = self.certify(host, step.remaining()? / 2, step).await? {
            let returned = match former.filter(|known| !known.is_withdrawn()) {
                Some(known) => self.publish_name(&naming, &authority, |_| Ok(known.publication.records.clone()), step).await.map(drop),
                None => Ok(()),
            };
            return DeploymentError::cleaned(Err(error.into()), returned);
        }
        Ok(Outputs::default())
    }

    async fn publish_name(
        &self,
        naming: &Naming<'_>,
        authority: &impl AsyncFn(&Snapshot) -> Result<Authority, DeploymentError>,
        records: impl Fn(&Snapshot) -> Result<BTreeSet<RecordSet>, DeploymentError>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<HostnameRecords, DeploymentError> {
        loop {
            let patience = TURN.min(step.remaining()? / 2);
            let turn = self.operating(&naming.address, async |claim| {
                let state = self.claim.current().await?;
                let desired = records(&state)?;
                let authority = Box::pin(step.unless_drained(authority(&state))).await??;
                Box::pin(step.unless_drained(naming.publish(claim, &authority, desired, patience))).await?
            });
            match Box::pin(turn).await {
                Err(error) if matches!(error.pending(), Some(Pending::Awaiting(_))) && step.remaining().is_ok_and(|left| left > PAUSE) => {
                    let awaited = error.pending().map_or_default(ToString::to_string);
                    step.pause(PAUSE, &awaited).await?;
                }
                published => return published,
            }
        }
    }

    pub(super) fn is_ordered(&self, routed: &Addressed, state: &Snapshot) -> bool {
        let issuance = self.connections.environment.certificates([routed]).remove(&routed.hostname);
        let is_public = routed.route.visibility == Visibility::Public;
        is_public && matches!(issuance, Some(Ok(Issuance::Http(_)))) && state.certified(&routed.hostname).is_none_or(|(_, certificate)| *certificate.validity.end() <= Timestamp::now())
    }

    async fn certify(&self, host: &Hostname, within: Duration, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Result<(), RouteError>, DeploymentError> {
        let domain = &host.as_ref().parse::<Domain>().map_err(|invalid| refused(&address(host), invalid.to_string()))?;
        let state = self.claim.current().await?;
        let (engines, unreached) = self.engines(&self.answering(&state, (host, Visibility::Public)), &state).await;
        let group = self.proxies(&engines, unreached).await?;
        let ordering = group.members.iter().map(async |(carrier, proxy)| match step.unless_drained(Box::pin(proxy.certify(domain, within))).await {
            Ok(ordered) => {
                if let (Ok(_), Carrier::Entrance(machine)) = (&ordered, carrier) {
                    self.keep_ordered(machine, proxy).await;
                }
                Ok(ordered.map(drop))
            }
            Err(stopped) => DeploymentError::cleaned(Err(stopped.into()), proxy.cancel_order(domain).await.map_err(DeploymentError::from)),
        });
        Ok(DeploymentError::collected(join_all(ordering).await)?.into_iter().collect())
    }
}

// --- [ENTRANCES]

impl Entrances<'_> {
    pub(super) async fn publish_addresses(&self, host: &Hostname) -> Result<(), DeploymentError> {
        let address = address(host).operation();
        let publishing = self.briefly(&address, format!("lead {host} to the entrances that serve"), async |claim| {
            let state = claim.state();
            let recorded = state.name(host).zip(state.record(&address).and_then(Record::last).and_then(|request| Announcement::work(&request.work)));
            let Some((known, work)) = recorded else { return Ok(()) };
            let withdrawal = Announcement { zone: known.declared.id().into(), destination: None };
            let present = &known.publication.records;
            let desired = if present.iter().all(RecordSet::is_proxied) { Some(present.clone()) } else { state.desired_records(host, known)? };
            let (work, records) = match desired {
                Some(records) => (work, records),
                None if state.routed_to(host, known.visibility).is_empty() => (&withdrawal, BTreeSet::new()),
                None => return Err(refused(&address.subject(), "has no other entrance that serves its routes where visitors reach them")),
            };
            let Some(authority) = Authority::of(self.connections.operator.supplier_accounts().await?, &state, known).await? else { return Ok(()) };
            let naming = Naming { address: address.clone(), visibility: known.visibility, work, project: self.connections.project };
            naming.publish(claim, &authority, records, Duration::ZERO).await.map(drop)
        });
        publishing.await.map_err(|error| error.at(address.subject()))
    }
}

// --- [MOVES]

pub(crate) fn former<'routes>(routes: impl Iterator<Item = &'routes Addressed>, state: &Snapshot) -> BTreeSet<&'routes Hostname> {
    let published = routes.filter(|routed| routed.is_published()).collect_vec();
    let visibilities = Addressed::published(published.iter().copied());
    let leading = published.into_iter().filter(|routed| visibilities.get(&routed.hostname) == Some(&routed.route.visibility));
    let leaving = leading.filter(|Addressed { hostname, route, .. }| state.name(hostname).is_some_and(|known| known.leaves(route.edge.is_some())));
    leaving.map(|routed| &routed.hostname).collect()
}

pub(crate) fn expiry(state: &Snapshot, concerns: impl Fn(&Hostname) -> bool) -> Option<Duration> {
    let latest = state.announced_records().filter(|(host, _)| concerns(host)).filter_map(|(_, known)| known.cached_until()).max()?;
    latest.duration_since(Timestamp::now()).try_into().ok()
}

impl Entrances<'_> {
    pub(crate) async fn settle_moves(&self, former: &BTreeSet<&Hostname>) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let left = former.iter().filter_map(|host| state.name(host)).filter(|known| known.is_moving && !known.publication.records.iter().any(RecordSet::is_proxied));
        let zones = left.map(|known| (edge::tunnel_of(&known.declared), &known.declared)).collect::<BTreeMap<_, _>>();
        DeploymentError::collected(join_all(zones.into_values().map(async |zone| self.leave_tunnel(zone).await)).await)?;
        let settling = former.iter().map(async |&host| {
            let address = address(host).operation();
            self.operating(&address, async |claim| self.settle_move(claim, &address, host).await).await
        });
        DeploymentError::collected(join_all(settling).await).map(drop)
    }

    async fn settle_move(&self, claim: &Claim, address: &Address, host: &Hostname) -> Result<(), DeploymentError> {
        let state = claim.state();
        let is_settled = state.record(address).and_then(Record::open).is_none();
        let Some(known) = state.name(host).filter(|known| is_settled && known.is_moving) else { return Ok(()) };
        if !known.publication.records.iter().any(RecordSet::is_proxied) {
            Box::pin(self.leave_edge(host, known)).await?;
        }
        let settling = claim.record(address, |record| {
            if let Some(Outputs { values: work::Outputs::Route(known), .. }) = record.outputs_mut() {
                known.is_moving = false;
            }
        });
        Ok(settling.await?)
    }

    async fn leave_edge(&self, host: &Hostname, HostnameRecords { declared, account, publication, .. }: &HostnameRecords) -> Result<(), DeploymentError> {
        let accounts = self.connections.operator.supplier_accounts().await?;
        let Some(zone) = opened(accounts, declared, &publication.zone.identity.id, account.as_deref()).await? else { return Ok(()) };
        self.claim.admit().await?;
        let Some(rules) = accounts.cache_rules(declared, zone.zone()).await? else { return Ok(()) };
        Ok(rules.withdraw(host.as_ref(), ownership::owner(self.connections.project)).await?)
    }
}

// --- [OBSERVATION]

pub(crate) async fn observe<'plan>(
    (environment, accounts, state): (&'plan Environment, &Accounts, &'plan Snapshot),
    hosts: BTreeMap<&'plan Hostname, Option<&'plan Addressed>>,
    destinations: &Destinations<'_>,
    reads: bool,
    bound: NonZero<usize>,
) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
    let (names, invalid): (Vec<_>, Vec<_>) = hosts.into_iter().partition_map(|(host, routed)| match Name::new((environment, state), host, routed, destinations) {
        Ok(name) => Either::Left(name),
        Err(error) => Either::Right((address(host), Err(error.into()))),
    });
    let zones = grouped::<_, _, Vec<_>>(names.into_iter().filter_map(|name| {
        let id = name.known.map(|known| known.declared.id()).or_else(|| Some(name.routed?.zone.id()))?;
        let declared = environment.zones().map(|(_, zone)| zone).find(|zone| zone.id() == id);
        let recorded = name.known.map(|known| (known.publication.zone.identity.id.as_str(), known.account.as_deref())).filter(|_| declared.is_none());
        Some(((declared.or_else(|| Some(&*name.known?.declared))?, recorded), [name]))
    }));
    let reading = stream::iter(zones).map(async |((declared, recorded), names)| {
        let served = OptionFuture::from(reads.then(async || {
            let zone = match recorded {
                None => Some(Authority::open(accounts, state, declared).await?.zone),
                Some((id, account)) => opened(accounts, declared, id, account).await?,
            };
            let Some(zone) = zone else { return Ok(None) };
            let next = OptionFuture::from(state.is_moving(declared).then(|| accounts.zone_client(declared))).await.transpose()?;
            let records = accounts.served_records(&zone, || names.iter().flat_map(Name::sets).cloned().collect()).await?;
            Ok::<_, DeploymentError>(Some(Served { zone, next, records }))
        }));
        let served = served.await;
        names.iter().map(|name| (address(name.host), Ok(name.observation(served.as_ref())))).collect::<Vec<_>>()
    });
    reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().flatten().chain(invalid).collect()
}

// --- [WITHDRAWAL]

pub(crate) fn routed_resources(state: &Snapshot, remains: impl Fn(&Address) -> bool) -> BTreeSet<Address> {
    let used = state.names().filter(|(host, _)| remains(&address(host))).flat_map(|(_, known)| {
        let is_proxied = known.is_moving || known.sets().any(RecordSet::is_proxied);
        iter::chain([Address::from(known.declared.id())], is_proxied.then(|| edge::tunnel_of(&known.declared)))
    });
    used.collect()
}

fn tunnelled<'state>(state: &'state Snapshot, tunnel: &Address) -> impl Iterator<Item = &'state Hostname> {
    state.names().filter(move |(_, known)| edge::tunnel_of(&known.declared) == *tunnel && known.sets().any(RecordSet::is_proxied)).map(|(host, _)| host)
}

pub(super) fn is_tunnelled(state: &Snapshot, tunnel: &Address) -> bool { tunnelled(state, tunnel).next().is_some() }

pub(super) fn led_through(state: &Snapshot, tunnel: &Address) -> BTreeSet<Address> { tunnelled(state, tunnel).flat_map(|host| state.routed_to(host, Visibility::Public)).collect() }

pub(crate) async fn withdrawn(operator: &Operator<'_>, state: &Snapshot, host: &Hostname) -> Result<BTreeSet<RecordSet>, DeploymentError> {
    let Some(HostnameRecords { declared, account, publication, .. }) = state.name(host).filter(|known| known.publication.zone.observed.provider.is_some()) else {
        return Ok(BTreeSet::new());
    };
    let Some(zone) = opened(operator.supplier_accounts().await?, declared, &publication.zone.identity.id, account.as_deref()).await? else {
        return Ok(BTreeSet::new());
    };
    let changes = zone.changes(&publication.clone().revised([])).await?;
    Ok(changes.into_iter().flat_map(|change| change.previous).collect())
}

impl Entrances<'_> {
    pub(crate) async fn withdraw_name(&self, host: &Hostname, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (self.claim.current().await?, address(host).operation());
        let Some(known) = state.name(host) else { return Ok(Outputs::default()) };
        let zone = &known.publication.zone;
        let opening = async |state: &Snapshot| Authority::of(self.connections.operator.supplier_accounts().await?, state, known).await;
        let is_managed = zone.observed.provider.is_some();
        match step.unless_drained(OptionFuture::from(is_managed.then(|| Box::pin(opening(&state))))).await?.transpose()?.flatten() {
            Some(_) => {
                let work = Announcement { zone: known.declared.id().into(), destination: None };
                let naming = Naming { address, visibility: known.visibility, work: &work, project: self.connections.project };
                let authority =
                    async |state: &Snapshot| opening(state).await?.ok_or_else(|| refused(&naming.address.subject(), format!("has records in {}, which is gone at its supplier", zone.observed)));
                self.publish_name(&naming, &authority, |_| Ok(BTreeSet::new()), step).await?;
                self.settle_moves(&BTreeSet::from([host])).await?;
            }
            None => {
                let forgetting = async |claim: &Claim| {
                    let removing = claim.update(|state| {
                        state.operations.remove(&address.subject());
                        Ok::<_, StateFailure>(())
                    });
                    Ok(removing.await?)
                };
                self.operating(&address, forgetting).await?;
            }
        }
        Ok(Outputs::default())
    }
}

pub(crate) async fn confirm(accounts: &Accounts, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = step.change.address.subject();
    let sent = step.receipt().and_then(Announcement::receipt).ok_or_else(|| refused(&address, "has no recorded publication"))?;
    let zone = opened(accounts, &sent.declared, &sent.publication.zone.identity.id, sent.account.as_deref()).await?;
    let zone = zone.ok_or_else(|| refused(&address, format!("has records in {}, which is gone at its supplier", sent.publication.zone.observed)))?;
    let is_written = sent.mirror.as_ref().is_none_or(|mirror| mirror.stage == Stage::Served) && zone.changes(&sent.publication).await?.is_empty();
    is_written.ok_or_else(|| refused(&address, "is between two publications. Run `apply` to continue it"))?;
    let confirming = zone.publish(sent.publication.clone(), operation_timeout(&address), async |_| Ok::<_, DeploymentError>(()));
    let publication = Box::pin(step.unless_drained(confirming)).await??;
    Ok(Announcement::complete(HostnameRecords { publication, ..sent.clone() }, ()))
}

// --- [ZONES]

pub(crate) fn declared(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    environment.zones().filter_map(|(_, zone)| Some((zone.id().into(), zone, zone.managed()?.0)))
}

pub(crate) fn adopted(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> { declared(environment).filter(|(_, _, origin)| matches!(origin, Origin::Adopt(_))) }

pub(crate) fn followed<'named>(environment: &'named Environment, state: &Snapshot) -> impl Iterator<Item = (Address, &'named DnsZone, &'named Origin)> {
    declared(environment).filter(|(address, _, origin)| matches!(origin, Origin::Adopt(_)) || state.record(address).is_some_and(|record| !record.is_vacant()))
}

fn selected(origin: &Origin, serving: &Identity) -> Origin { if *origin == Origin::Create { Origin::Existing(serving.id.clone()) } else { origin.clone() } }

pub(crate) fn recorded_zone(state: &Snapshot, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
    let identifies = |native: &str, id: &str| provider.map_or(native == id, |provider| is_same(provider, native, id));
    match (origin.id(), state.object(address)) {
        (Some(id), Some(object)) if !identifies(&object.identity.id, id) && !identifies(&object.identity.immutable, id) => state.acquired(address, origin, provider),
        (_, object) => Ok(object.cloned()),
    }
}

pub(crate) fn observe_zone(state: &Snapshot, address: &Address, origin: &Origin, serving: &Observation<Zone>) -> Result<ResourceObservation, DeploymentError> {
    let Observation { identity, ready, observed: Zone { provider, account, .. }, .. } = serving;
    let (acquired, recorded) = (state.acquired(address, &selected(origin, identity), *provider)?, recorded_zone(state, address, origin, *provider)?);
    let is_current = acquired.zip(*provider).is_some_and(|(object, provider)| {
        let is_marked = object.owner.zip(serving.owning_request()).is_none_or(|(owner, marked)| owner == marked);
        is_marked && object.matches(provider, account.as_deref(), serving)
    });
    let state = if is_current { ObservedState::Current } else { ObservedState::Differs(NEBTreeSet::new("identity".to_owned())) };
    let compared = recorded.iter().flat_map(|object| {
        [
            Field::compared("identity", [Reading::Unknown, json!(object.identity).into(), json!(identity).into()]),
            Field::compared("account", [Reading::Unknown, Reading::known(object.account.as_ref()), Reading::known(account.as_ref())]),
            Field::compared("provider", [Reading::Unknown, Reading::known(object.scope.as_ref().map(|scope| &scope.provider)), Reading::known(provider.map(|provider| provider.to_string()))]),
        ]
    });
    let ready = Field::compared("ready", [json!(true).into(), Reading::known(recorded.as_ref().map(|_| true)), json!(ready).into()]);
    Ok(ResourceObservation { fields: BTreeMap::from([(None, compared.chain([ready]).flatten().collect())]), ..state.into() })
}

pub(crate) async fn acquire(accounts: &Accounts, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let change = step.change;
    let declared = DnsZone::work(&change.work).ok_or_else(|| refused(&change.address, "asks for no zone"))?;
    let (origin, _) = declared.managed().ok_or_else(|| refused(&change.address, "is served outside the selected providers"))?;
    let zone = accounts.zone_client(declared).await?;
    let origin = &selected(origin, &zone.zone().identity);
    let created = async |_: &mut Step<'_, Infrastructure, DeploymentError>| Err(refused(&change.address, "is found by its domain, and nothing adopts it"));
    let (object, _) = state.obtain::<Zone>(zone.managed()?, origin, step, created).await?;
    Ok(DnsZone::complete(Supplied::new(step.outputs_of::<DnsZone>(), object, origin, ()), ()))
}

pub(crate) async fn release(accounts: &Accounts, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if let Some((zone, object)) = held(accounts, state, &step.change.address).await? {
        step.remove::<Zone>(zone.managed()?, object).await?;
    }
    Ok(Outputs::default())
}

pub(crate) async fn others(accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
    let Some((zone, object)) = held(accounts, state, address).await? else { return Ok(BTreeSet::new()) };
    let known = state.names().filter(|(_, known)| known.is_at(&zone, object.account.as_deref())).flat_map(|(_, known)| &known.publication.records).map(|set| set.key().clone()).collect();
    Ok(zone.other_records(&known).await?.iter().map(ToString::to_string).collect())
}

async fn held<'state>(accounts: &Accounts, state: &'state Snapshot, address: &Address) -> Result<Option<(ZoneClient, &'state ObjectReference)>, DeploymentError> {
    let Some((declared, object)) = state.work(address).and_then(DnsZone::work).zip(state.removable(address)) else { return Ok(None) };
    let Some(zone) = opened(accounts, declared, &object.identity.id, object.account.as_deref()).await? else { return Ok(None) };
    let is_same = object.matches(zone.managed()?.provider(), zone.account().await?.as_deref(), zone.zone());
    is_same.then_some(Some((zone, object))).ok_or_else(|| refused(address, "has a different native identity from the recorded one"))
}

pub(crate) async fn opened(accounts: &Accounts, declared: &DnsZone, id: &str, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
    let Some(provider) = accounts.zone_provider(declared).await? else { return Ok(Some(accounts.zone_client(declared).await?)) };
    let domain = declared.id().domain().as_ref();
    match accounts.open_zone(declared, Some(id)).await {
        Err(AccountError::Dns(DnsError::Provider(gone))) if gone.refusal() == Some(Refusal::Absent) => Ok(provider.verify_scope(domain, account, None).await.map(|()| None)?),
        Ok(zone)
            if let Some(expected) = account
                && zone.account().await?.as_deref() != Some(expected) =>
            Err(provider.provider().refuse(domain, "the zone is in another account").into()),
        opened => Ok(opened.map(Some)?),
    }
}
