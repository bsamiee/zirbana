use core::{iter, net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools, izip};
use jiff::Timestamp;
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::{Addressed, Edge, Ingress, Issuance, Visibility};
use zirbana_accounts::{Identity, ObjectReference, Observation, Provider};
use zirbana_certificates::Domain;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{self, Zone};
use zirbana_dns::{DnsError, Progress, Publication, Stage, ZoneClient};
use zirbana_edge::Tunnel;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::errors::StepError;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Conflict, DataEffect, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{self, Next, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resource;
use zirbana_reverse_proxy::traefik::RouteError;

use super::moves::{Authority, is_elsewhere};
use super::{Entrances, LedRoute, edge};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::providers::ServedRecords;
use crate::changes::comparison::{Field, Reading};
use crate::changes::execution::Executor;
use crate::changes::objects::acquired;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::ownership;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::observed::Observed;
use crate::state::work::routes::{Announcement, Carrier, Exposure, HostnameRecords};
use crate::state::work::steps::operation_timeout;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(5);

pub(super) const TURN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

impl HostnameRecords {
    pub(crate) fn of(record: &Record<Infrastructure>) -> Option<&Self> {
        let open = record.open().and_then(|open| open.receipt_of::<Announcement>());
        open.or_else(|| record.outputs_of::<Announcement>())
    }

    fn is_withdrawn(&self) -> bool { self.sets().next().is_none() }

    fn sets(&self) -> impl Iterator<Item = &RecordSet> { self.publication.sets().into_iter() }

    fn is_proxied(&self) -> bool { self.publication.records.iter().any(RecordSet::is_proxied) }

    fn publishes(&self, visibility: Visibility, records: &BTreeSet<RecordSet>) -> bool { self.visibility == visibility && self.publication.records == *records }

    fn leaves(&self, is_proxied: bool) -> bool { self.is_moving || self.publication.records.iter().any(|records| records.is_proxied() != is_proxied) }

    fn is_served(&self, served: &ServedRecords) -> bool {
        self.publication.records.iter().all(|records| served.get(records.key()).is_some_and(|sets| sets.as_ref().is_ok_and(|sets| sets.as_slice() == [records.clone()])))
    }

    pub(super) async fn authority(&self, accounts: &Accounts) -> Result<Option<Authority>, DeploymentError> {
        let Observation { identity, observed, .. } = &self.publication.zone;
        let zone = accounts.recorded_zone(&self.declared, &identity.id, observed.account.as_deref()).await?;
        Ok(zone.map(|zone| Authority { declared: DnsZone::clone(&self.declared), zone }))
    }

    async fn advanced(self, zone: &ZoneClient) -> Result<(Self, Progress), DnsError> {
        let (publication, progress) = zone.advance(self.publication).await?;
        Ok((Self { publication, ..self }, progress))
    }
}

// --- [READINGS]

struct Answers {
    addresses: BTreeSet<IpAddr>,
    hostnames: BTreeSet<String>,
}

impl Answers {
    fn records(&self, host: &Hostname, ttl: Ttl) -> Result<Option<BTreeSet<RecordSet>>, DnsError> {
        match self.hostnames.first() {
            Some(hostname) if self.addresses.is_empty() => Ok(Some(BTreeSet::from([RecordSet::parse(host.as_ref(), "CNAME", ttl, [hostname.as_str()])?]))),
            Some(_) | None => {
                let records = RecordSet::addresses(host.as_ref(), ttl, self.addresses.iter().copied())?;
                Ok((!records.is_empty()).then(|| records.into_iter().collect()))
            }
        }
    }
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

impl Name<'_> {
    fn sets(&self) -> impl Iterator<Item = &RecordSet> { iter::chain(self.known.into_iter().flat_map(|known| &known.publication.records), self.desired.iter().flatten()) }

    fn state(&self) -> ObservedState {
        let Some(known) = self.known else { return ObservedState::Absent };
        let records = &known.publication.records;
        let is_led = self.routed.is_none_or(|Addressed { route, .. }| route.visibility == known.visibility && records.iter().all(|records| records.is_proxied() == route.edge.is_some()));
        let is_answered = self.desired.as_ref().is_none_or(|desired| desired == records);
        let due = [("zone", self.changes_supplier), ("publication", self.is_open), ("addresses", !(is_led && is_answered))];
        due.into_iter().filter(|(_, is_due)| *is_due).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>().into()
    }

    fn observation(&self, served: Option<&Result<Option<Served>, DeploymentError>>) -> ResourceObservation {
        let (fields, unread) = match served.filter(|_| !self.is_open) {
            None => (Vec::new(), None),
            Some(Err(error)) => (Vec::new(), Some(error.to_string())),
            Some(Ok(served)) => self.fields(served.as_ref()),
        };
        let state = match (self.state(), unread) {
            (ObservedState::Current, Some(reason)) => ObservedState::Unread(reason),
            (state, _) => state,
        };
        let addresses = self.desired.as_ref().map(|desired| desired.iter().flat_map(RecordSet::ips).collect());
        ResourceObservation { state, effects: Some((Interruption::None, DataEffect::None)), fields, observed: Some(Observed::Route { addresses }), .. }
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

fn lifetime(ingress: Option<&Ingress>) -> Ttl { ingress.and_then(|ingress| ingress.ttl).into() }

fn behind(host: &Hostname, tunnel: &str) -> Result<BTreeSet<RecordSet>, DnsError> { Ok(BTreeSet::from([RecordSet::parse(host.as_ref(), "CNAME", Ttl::Proxied, [tunnel])?])) }

fn identity(zone: &Observation<Zone>) -> Value { json!({ "identity": zone.identity, "provider": zone.observed.provider, "account": zone.observed.account }) }

fn readings(sets: Option<&[RecordSet]>, is_external: bool) -> [Reading; 3] {
    let Some(sets) = sets else { return [const { Reading::Unknown }; 3] };
    let values = RecordSet::by_value(sets);
    if values.is_empty() {
        return [const { Reading::Absent }; 3];
    }
    let shared = |read: fn(Ttl) -> Value| {
        let shared = values.values().copied().map(read).all_equal_value();
        shared.unwrap_or_else(|_| values.iter().map(|(value, ttl)| (value.clone(), read(*ttl))).collect())
    };
    let is_stated = !is_external || values.values().any(|ttl| ttl.seconds().is_some());
    let ttl = shared(|ttl| ttl.seconds().map_or_else(|| json!("automatic"), Value::from));
    [json!(values.keys().collect::<Vec<_>>()).into(), Reading::known(is_stated.then_some(ttl)), shared(|ttl| json!(ttl == Ttl::Proxied)).into()]
}

impl Snapshot {
    pub(super) fn announced_records(&self) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> {
        self.operations.iter().filter_map(|(subject, record)| match subject.segments() {
            [Segment::Route(host)] => Some((host, HostnameRecords::of(record)?)),
            _ => None,
        })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> { self.announced_records().filter(|(_, records)| !records.is_withdrawn()) }

    pub(crate) fn name(&self, host: &Hostname) -> Option<&HostnameRecords> { HostnameRecords::of(self.record(&address(host).operation())?) }

    pub(crate) fn announces(&self, known: &HostnameRecords, zone: &ZoneClient, row: &Observation<zones::Record>) -> bool {
        let is_copy = self.zone_move(known.declared.id()).is_some_and(|(_, stage)| zone.is(&stage.current.zones.source) || zone.is(&stage.current.zones.destination));
        (is_copy || zone.is(&known.publication.zone)) && zone.holds(&known.publication, row)
    }

    fn is_publishing(&self, host: &Hostname) -> bool { self.open(&address(host).operation()).is_some() }

    pub(crate) fn forget_names(&mut self, is_written: impl Fn(&Address) -> bool) {
        let now = Timestamp::now();
        let named = self.names().map(|(_, known)| Address::from(known.declared.id())).collect::<BTreeSet<_>>();
        let is_forgotten = |records: &HostnameRecords| records.is_withdrawn() && records.publication.cached_until().is_none_or(|until| until <= now);
        let is_left = |subject: &Address, record: &Record<Infrastructure>| match subject.kind() {
            Kind::Route => record.open().is_none() && HostnameRecords::of(record).is_none_or(is_forgotten),
            Kind::Zone => record.open().is_none() || !named.contains(subject),
            _ => false,
        };
        self.operations.retain(|subject, record| !is_left(subject, record) || !is_written(&subject.operation()));
        let gateway = |entrance: &Address| Id::<{ Kind::Cluster }>::try_from(&entrance.parent()?).ok();
        let answers = |cluster: &Id<{ Kind::Cluster }>| self.publications.values().any(|publication| publication.clusters.serving.get(cluster).is_some_and(|traffic| !traffic.routes.is_empty()));
        let left = self.entrances.keys().filter_map(gateway).filter(|cluster| !(answers(cluster) || self.leads_to_gateway(cluster))).collect::<BTreeSet<_>>();
        self.entrances.retain(|entrance, _| !is_written(&entrance.operation()) || gateway(entrance).is_none_or(|cluster| !left.contains(&cluster)));
    }

    pub(super) fn tunnelled(&self, tunnel: &Address) -> impl Iterator<Item = &Hostname> {
        self.names().filter(move |(_, known)| edge::tunnel_of(&known.declared) == *tunnel && known.sets().any(RecordSet::is_proxied)).map(|(host, _)| host)
    }

    pub(super) fn names_at(&self, addresses: &BTreeSet<IpAddr>) -> impl Iterator<Item = &Hostname> {
        self.names().filter(|(_, known)| known.sets().flat_map(RecordSet::ips).any(|address| addresses.contains(&address))).map(|(host, _)| host)
    }

    fn led_at(&self, host: &Hostname, visibility: Visibility) -> Vec<LedRoute<'_>> { self.led_routes().filter(|led| led.hostname == host && led.route.visibility == visibility).collect() }

    fn answering(&self, led: &[LedRoute<'_>]) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Exposure)> {
        let answers = move |(machine, _): &(Id<{ Kind::Machine }>, _)| {
            let carrier = Carrier::Entrance(machine.clone());
            led.iter().all(|led| self.publications.values().any(|publication| publication.is_answered_by(&carrier) && publication.carries(*led)))
        };
        self.serving().map(|(machine, entrance)| (machine, &entrance.exposure)).filter(answers)
    }

    pub(super) fn cached_until(&self, addresses: &BTreeSet<IpAddr>) -> Option<Timestamp> {
        let cached = self.announced_records().flat_map(|(_, known)| &known.publication.cached);
        cached.filter(|cached| cached.records.ips().any(|address| addresses.contains(&address))).map(|cached| cached.until).max()
    }

    pub(super) fn outdated_names(&self) -> Result<Vec<&Hostname>, DnsError> {
        let outdated = self.names().map(|(host, known)| Ok(self.desired_records(host, known)?.is_some_and(|desired| self.is_publishing(host) || desired != known.publication.records).then_some(host)));
        outdated.filter_map(Result::transpose).collect()
    }

    fn desired_records(&self, host: &Hostname, known: &HostnameRecords) -> Result<Option<BTreeSet<RecordSet>>, DnsError> {
        let Some(direct) = known.publication.records.iter().find(|records| !records.is_proxied()) else { return Ok(Some(known.publication.records.clone())) };
        let (ingress, led) = (self.declared.as_ref().and_then(|environment| environment.ingress.as_ref()), self.led_at(host, known.visibility));
        self.answers(ingress, host, known.visibility, self.answering(&led).map(|(_, exposure)| exposure)).records(host, direct.ttl())
    }

    fn answers<'exposure>(&self, ingress: Option<&Ingress>, host: &Hostname, visibility: Visibility, entrances: impl IntoIterator<Item = &'exposure Exposure>) -> Answers {
        let gateways = self.answering_gateways(ingress, host, visibility).collect_vec();
        let addresses = entrances.into_iter().flat_map(|exposure| exposure.addresses(visibility)).copied().chain(gateways.iter().flat_map(|gateway| &gateway.exposure.public).copied()).collect();
        Answers { addresses, hostnames: gateways.iter().flat_map(|gateway| &gateway.hostnames).cloned().collect() }
    }
}

// --- [PUBLICATION]

impl Claimed<'_> {
    pub(super) async fn proceed<K, P>(
        &self,
        address: &Address,
        work: &K,
        first: P,
        patience: Duration,
        pause: Duration,
        advance: impl AsyncFn(P) -> Result<(P, Progress), DeploymentError>,
    ) -> Result<(), DeploymentError>
    where
        K: Clone + Resource<Infrastructure, Outputs = P, Secrets = ()>,
        P: Clone + procedure::Stage<Infrastructure>,
    {
        let within = Some(operation_timeout(&address.subject()));
        let change = Change { conflict: Conflict::Amend, within, ..self.state().change(address.clone(), Action::Run, work.clone().into()) };
        let executor = Executor { claimed: self.context(), patience: Some(patience), reports: false, .. };
        let performing = executor.perform(change, async |step| {
            step.enter(&first).await?;
            let advancing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, current: P| {
                let (stage, progress) = step.perform(advance(current)).await??;
                Ok::<_, DeploymentError>(match progress {
                    Progress::Stage => Next::Stage(stage),
                    Progress::Done => Next::Complete(stage),
                    Progress::Wait { after, reason, is_blocked } => {
                        let until = if is_blocked { Until::Action } else { Until::After(after.unwrap_or(pause)) };
                        Next::Wait { stage, until, reason: Report::new(reason).to_string() }
                    }
                })
            };
            Ok(Outputs::of::<K>(step.proceed(first.clone(), advancing, |_, _| Undo::Irreversible).await?))
        });
        Box::pin(performing).await.map(drop)
    }

    async fn publish_records(&self, host: &Hostname, work: &Announcement, Authority { declared, zone }: &Authority, records: BTreeSet<RecordSet>, patience: Duration) -> Result<(), DeploymentError> {
        let (address, state) = (address(host).operation(), self.state());
        let current = match state.name(host) {
            Some(known) if zone.is(&known.publication.zone) => known.clone(),
            Some(known) if !known.is_withdrawn() => {
                let (other, now) = (&known.publication.zone.observed, &zone.zone().observed);
                let reason = format!("has records in {other}, where {now} serves it now. Leave the route out, withdraw it with `destroy` and declare it again");
                return Err(refused(&address.subject(), reason));
            }
            Some(_) | None => {
                let publication = Publication::new(zone, ownership::owner(&self.project), []);
                HostnameRecords { declared: Box::new(declared.clone()), visibility: work.visibility, is_moving: false, publication }
            }
        };
        let is_published = !state.is_publishing(host) && !is_elsewhere(&current.declared, declared) && current.publishes(work.visibility, &records);
        if is_published && zone.is_current(&current.publication).await? {
            return Ok(());
        }
        let is_moving = current.leaves(records.iter().any(RecordSet::is_proxied));
        let revised = HostnameRecords { declared: Box::new(declared.clone()), visibility: work.visibility, is_moving, publication: current.publication.revised(records) };
        let first = if revised.publication.stage == Stage::Unsent { revised.advanced(zone).await?.0 } else { revised };
        self.proceed(&address, work, first, patience, PAUSE, async |current: HostnameRecords| Ok(current.advanced(zone).await?)).await
    }
}

impl Entrances<'_> {
    fn answering<'state>(&self, state: &'state Snapshot, host: &Hostname, visibility: Visibility) -> Vec<(Id<{ Kind::Machine }>, &'state Exposure)> {
        let led = self.routed().filter(|routed| routed.hostname == *host && routed.route.visibility == visibility).map(LedRoute::from).collect_vec();
        state.answering(&led).filter(|(machine, _)| self.is_declared(machine)).collect()
    }

    fn records(&self, state: &Snapshot, Addressed { hostname, zone, route }: &Addressed) -> Result<BTreeSet<RecordSet>, DeploymentError> {
        if route.edge.is_some() {
            let tunnel = edge::tunnel_of(zone);
            let object = state.object(&tunnel).ok_or_else(|| refused(&tunnel, format!("does not exist yet, and {hostname} leads through it")))?;
            return Ok(behind(hostname, &Tunnel::hostname(&object.identity.id))?);
        }
        let ingress = self.environment.ingress.as_ref();
        let answering = self.answering(state, hostname, route.visibility);
        let answers = state.answers(ingress, hostname, route.visibility, answering.into_iter().map(|(_, exposure)| exposure));
        let rival = answers.hostnames.iter().nth(usize::from(answers.addresses.is_empty()));
        let shared = |rival: &String| {
            refused(&address(hostname), format!("leads to {rival}, as a gateway reports it, and to another entrance. DNS holds one such name or addresses, so leave one of the two out of `ingress`"))
        };
        rival.map_or(Ok(()), |rival| Err(shared(rival)))?;
        let has_gateway = ingress.is_some_and(|ingress| ingress.gateways().next().is_some());
        let reason = match route.visibility {
            Visibility::Public if has_gateway =>
                "has no entrance that carries its routes and shows a public address. A gateway shows its own in its status, which the kubeconfig of its cluster has to be allowed to read",
            Visibility::Public => "has no entrance that carries its routes and shows a public address. State the one that leads to an entrance beside its machine in `ingress`",
            Visibility::Private => "has no entrance that carries its routes and holds an address in a declared subnet or in the mesh",
        };
        answers.records(hostname, lifetime(ingress))?.ok_or_else(|| refused(&address(hostname), reason))
    }

    pub(crate) async fn announce(&self, host: &Hostname, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let routed = self.routed().filter(|routed| routed.is_published() && routed.hostname == *host).min_by_key(|routed| routed.route.visibility);
        let routed = routed.ok_or_else(|| refused(&address(host), "is led to no workload by a route whose hostname DNS answers"))?;
        Box::pin(self.move_zone(host, &routed.zone, step)).await?;
        let state = self.claim.current().await?;
        let Authority { declared, zone } = &step.unless_drained(Box::pin(self.zone_authority(&state, &routed.zone))).await??;
        if let Some(Edge::Tunnel(tunnel)) = &routed.route.edge
            && let Some(edge) = step.unless_drained(self.accounts.edge_zone(declared, zone.zone())).await??
        {
            let project = ownership::owner(&self.project);
            step.perform(async { if tunnel.cache { edge.respect_origin(host.as_ref(), project).await } else { edge.withdraw(host.as_ref(), project).await } }).await??;
        }
        let former = state.name(host);
        let in_zone = || state.names().filter(|(_, known)| known.declared.id() == routed.zone.id()).flat_map(|(_, known)| &known.publication.records).cloned().collect();
        let served = step.unless_drained(self.accounts.served_records(zone, in_zone)).await??;
        let desired = self.records(&state, routed)?;
        let is_led = |known: &HostnameRecords| zone.is(&known.publication.zone) && !is_elsewhere(&known.declared, declared);
        let is_current = |known: &HostnameRecords| !state.is_publishing(host) && is_led(known) && known.publishes(routed.route.visibility, &desired) && known.is_served(&served);
        let work = Announcement::new(routed, self.environment.ingress.as_ref());
        let is_ordered = self.is_ordered(routed, &state);
        if is_ordered && former.is_some_and(HostnameRecords::is_proxied) {
            let early = self.certify(host, step.remaining()? / 8, step).await?;
            early.unwrap_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"));
        }
        if !former.is_some_and(is_current) {
            let desired = async |state: &Snapshot| {
                let records = self.records(state, routed)?;
                Ok((self.zone_authority(state, &routed.zone).await?, records))
            };
            self.publish_name(host, &work, desired, step).await?;
        }
        if is_ordered && let Err(error) = self.certify(host, step.remaining()? / 2, step).await? {
            let returned = match former.filter(|known| !known.is_withdrawn()) {
                Some(known) => self.publish_name(host, &work, async |state| Ok((self.zone_authority(state, &routed.zone).await?, known.publication.records.clone())), step).await,
                None => Ok(()),
            };
            return DeploymentError::cleaned(Err(error.into()), returned);
        }
        Ok(Outputs::default())
    }

    async fn publish_name(
        &self,
        host: &Hostname,
        work: &Announcement,
        desired: impl AsyncFn(&Snapshot) -> Result<(Authority, BTreeSet<RecordSet>), DeploymentError>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        loop {
            let patience = TURN.min(step.remaining()? / 2);
            let turn = self.beside([address(host).operation()], async |claimed| {
                let state = self.claim.current().await?;
                let (authority, records) = Box::pin(step.unless_drained(desired(&state))).await??;
                Box::pin(step.unless_drained(claimed.publish_records(host, work, &authority, records, patience))).await?
            });
            let published = Box::pin(turn).await;
            let awaited = published.as_ref().err().and_then(StepError::awaited).filter(|_| step.remaining().is_ok_and(|left| left > PAUSE));
            let Some(awaited) = awaited else { return published };
            step.pause(PAUSE, awaited).await?;
        }
    }

    pub(super) fn is_ordered(&self, routed: &Addressed, state: &Snapshot) -> bool {
        let is_answered = routed.route.visibility == Visibility::Public && matches!(self.issuance(&routed.hostname), Some(Issuance::Http(_)));
        is_answered && state.certified(&routed.hostname).is_none_or(|(_, certificate)| *certificate.validity.end() <= Timestamp::now())
    }

    async fn certify(&self, host: &Hostname, within: Duration, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Result<(), RouteError>, DeploymentError> {
        let domain = &host.as_ref().parse::<Domain>().map_err(|invalid| refused(&address(host), invalid.to_string()))?;
        let state = self.claim.current().await?;
        let group = self.group(self.answering(&state, host, Visibility::Public).into_iter().map(|(machine, _)| Carrier::Entrance(machine)).collect(), &state).await?;
        let domains = BTreeSet::from([domain.clone()]);
        let ordering = group.members.iter().map(async |(carrier, proxy)| match step.unless_drained(Box::pin(self.order(carrier, proxy, &domains, within))).await {
            Ok(ordered) => Ok(ordered),
            Err(stopped) => DeploymentError::cleaned(Err(stopped.into()), proxy.cancel_order(domain).await.map_err(DeploymentError::from)),
        });
        DeploymentError::settled(ordering).await
    }
}

// --- [ENTRANCES]

impl Entrances<'_> {
    pub(super) async fn publish_addresses(&self, host: &Hostname) -> Result<(), DeploymentError> {
        let address = address(host).operation();
        let publishing = self.briefly([&address], async |claimed| {
            let state = claimed.state();
            let recorded = state.name(host).zip(state.record(&address).and_then(Record::last).and_then(|request| request.work_of::<Announcement>()));
            let Some((known, work)) = recorded else { return Ok(()) };
            let withdrawal = Announcement::withdrawal(known);
            let (work, records) = match state.desired_records(host, known)? {
                Some(records) => (work, records),
                None if state.led_at(host, known.visibility).is_empty() => (&withdrawal, BTreeSet::new()),
                None => return Err(refused(&address.subject(), "has no other entrance that serves its routes where visitors reach them")),
            };
            let Some(authority) = self.recorded_authority(&state, known).await? else { return Ok(()) };
            claimed.publish_records(host, work, &authority, records, Duration::ZERO).await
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

pub(crate) async fn await_expiry(step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot, concerns: impl Fn(&Hostname) -> bool) -> Result<(), DeploymentError> {
    let latest = state.announced_records().filter(|(host, _)| concerns(host)).filter_map(|(_, known)| known.publication.cached_until()).max();
    let left = latest.and_then(|latest| Duration::try_from(latest.duration_since(Timestamp::now())).ok());
    let waiting = left.map(|left| step.pause(left, "resolvers may still lead visitors to its former addresses"));
    Ok(OptionFuture::from(waiting).await.transpose().map(drop)?)
}

impl Entrances<'_> {
    pub(crate) async fn settle_moves(&self, former: &BTreeSet<&Hostname>) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let left = former.iter().filter_map(|host| state.name(host)).filter(|known| known.is_moving && !known.is_proxied());
        let zones = left.map(|known| (edge::tunnel_of(&known.declared), &known.declared)).collect::<BTreeMap<_, _>>();
        DeploymentError::settled::<(), ()>(zones.into_values().map(|zone| self.leave_tunnel(zone))).await?;
        DeploymentError::settled(former.iter().map(async |&host| self.beside([address(host).operation()], async |claimed| claimed.settle_move(host).await).await)).await
    }
}

impl Claimed<'_> {
    async fn settle_move(&self, host: &Hostname) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(known) = state.name(host).filter(|known| known.is_moving && !state.is_publishing(host)) else { return Ok(()) };
        if !known.is_proxied()
            && let Some(Authority { declared, zone }) = Box::pin(known.authority(&self.accounts)).await?
        {
            self.claim.admit().await?;
            if let Some(edge) = self.accounts.edge_zone(&declared, zone.zone()).await? {
                edge.withdraw(host.as_ref(), ownership::owner(&self.project)).await?;
            }
        }
        Ok(self.claim.record(&address(host).operation(), |record| record.revise_outputs::<Announcement>(|known| HostnameRecords { is_moving: false, ..known })).await?)
    }
}

// --- [OBSERVATION]

impl Operator<'_> {
    fn compared_name<'plan>(
        &self,
        state: &'plan Snapshot,
        host: &'plan Hostname,
        routed: Option<&'plan Addressed>,
        exposure: Option<&Exposure>,
        tunnels: &BTreeMap<Address, Option<Observation<Tunnel>>>,
    ) -> Result<Name<'plan>, DnsError> {
        let known = state.name(host).filter(|known| !known.is_withdrawn());
        let is_kept = |routed: &Addressed| known.is_none_or(|known| known.declared.id() == routed.zone.id());
        let desired = match routed.filter(|routed| is_kept(routed)) {
            None => Some(BTreeSet::new()),
            Some(Addressed { route, zone, .. }) if route.edge.is_some() =>
                tunnels.get(&edge::tunnel_of(zone)).and_then(Option::as_ref).map(|tunnel| behind(host, &Tunnel::hostname(&tunnel.identity.id))).transpose()?,
            Some(Addressed { route, .. }) => {
                let ingress = self.environment.ingress.as_ref();
                exposure.map(|exposure| state.answers(ingress, host, route.visibility, [exposure]).records(host, lifetime(ingress))).transpose()?.flatten()
            }
        };
        let changes_supplier = known.zip(routed).is_some_and(|(_, routed)| is_kept(routed) && state.is_moving(&routed.zone));
        Ok(Name { host, routed, known, is_open: state.is_publishing(host), changes_supplier, desired })
    }

    pub(crate) async fn observe_names(
        &self,
        state: &Snapshot,
        hosts: BTreeMap<&Hostname, Option<&Addressed>>,
        exposure: Option<&Exposure>,
        tunnels: &BTreeMap<Address, Option<Observation<Tunnel>>>,
        reads: bool,
    ) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
        let (names, invalid): (Vec<_>, Vec<_>) = hosts.into_iter().partition_map(|(host, routed)| match self.compared_name(state, host, routed, exposure, tunnels) {
            Ok(name) => Either::Left(name),
            Err(error) => Either::Right((address(host), Err(error.into()))),
        });
        let zones = grouped::<_, _, Vec<_>>(names.into_iter().filter_map(|name| {
            let id = name.known.map(|known| known.declared.id()).or_else(|| Some(name.routed?.zone.id()))?;
            let declared = self.environment.zones().map(|(_, zone)| zone).find(|zone| zone.id() == id);
            let recorded = name.known.map(|known| &known.publication.zone).filter(|_| declared.is_none()).map(|zone| (zone.identity.id.as_str(), zone.observed.account.as_deref()));
            Some(((declared.or_else(|| Some(&*name.known?.declared))?, recorded), [name]))
        }));
        let reading = stream::iter(zones).map(async |((declared, recorded), names)| {
            let served = OptionFuture::from(reads.then(async || {
                let zone = match recorded {
                    None => Some(self.zone_authority(state, declared).await?.zone),
                    Some((id, account)) => self.accounts.recorded_zone(declared, id, account).await?,
                };
                let Some(zone) = zone else { return Ok(None) };
                let next = OptionFuture::from(state.is_moving(declared).then(|| self.accounts.zone_client(declared))).await.transpose()?;
                let records = self.accounts.served_records(&zone, || names.iter().flat_map(Name::sets).cloned().collect()).await?;
                Ok::<_, DeploymentError>(Some(Served { zone, next, records }))
            }));
            let served = served.await;
            names.iter().map(|name| (address(name.host), Ok(name.observation(served.as_ref())))).collect::<Vec<_>>()
        });
        reading.buffered(self.run.parallel.get()).collect::<Vec<_>>().await.into_iter().flatten().chain(invalid).collect()
    }
}

// --- [WITHDRAWAL]

pub(crate) fn routed_resources(state: &Snapshot, remains: impl Fn(&Address) -> bool) -> BTreeSet<Address> {
    let used = state.names().filter(|(host, _)| remains(&address(host))).flat_map(|(_, known)| {
        let is_proxied = known.is_moving || known.sets().any(RecordSet::is_proxied);
        iter::chain([Address::from(known.declared.id())], is_proxied.then(|| edge::tunnel_of(&known.declared)))
    });
    used.collect()
}

impl Operator<'_> {
    pub(crate) async fn withdrawn_records(&self, state: &Snapshot, host: &Hostname) -> Result<BTreeSet<RecordSet>, DeploymentError> {
        let Some(known) = state.name(host).filter(|known| known.publication.zone.observed.provider.is_some()) else { return Ok(BTreeSet::new()) };
        let Some(Authority { zone, .. }) = known.authority(&self.accounts).await? else { return Ok(BTreeSet::new()) };
        let changes = zone.changes(&known.publication.clone().revised([])).await?;
        Ok(changes.iter().flat_map(|change| &change.previous).filter_map(|row| row.observed.content.set().cloned()).collect())
    }
}

impl Entrances<'_> {
    pub(crate) async fn withdraw_name(&self, host: &Hostname, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (self.claim.current().await?, address(host).operation());
        let Some(known) = state.name(host) else { return Ok(Outputs::default()) };
        let zone = &known.publication.zone;
        let opening = async |state: &Snapshot| self.recorded_authority(state, known).await;
        let is_managed = zone.observed.provider.is_some();
        match step.unless_drained(OptionFuture::from(is_managed.then(|| Box::pin(opening(&state))))).await?.transpose()?.flatten() {
            Some(_) => {
                let gone = || refused(&address.subject(), format!("has records in {}, which is gone at its supplier", zone.observed));
                let desired = async |state: &Snapshot| Ok((opening(state).await?.ok_or_else(gone)?, BTreeSet::new()));
                self.publish_name(host, &Announcement::withdrawal(known), desired, step).await?;
                self.settle_moves(&BTreeSet::from([host])).await?;
            }
            None => {
                let forgetting = async |claimed: &Claimed<'_>| Ok(claimed.claim.update(|state| drop(state.operations.remove(&address.subject()))).await?);
                self.beside([address.clone()], forgetting).await?;
            }
        }
        Ok(Outputs::default())
    }
}

impl Operator<'_> {
    pub(crate) async fn confirm_records(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = step.change.address.subject();
        let sent = step.request.receipt_of::<Announcement>().ok_or_else(|| refused(&address, "has no recorded publication"))?;
        let authority = self.recorded_authority(&self.state().await?, sent).await?;
        let Authority { zone, .. } = authority.ok_or_else(|| refused(&address, format!("has records in {}, which is gone at its supplier", sent.publication.zone.observed)))?;
        let is_written = zone.zone().observed.provider.is_none() || zone.is_current(&sent.publication).await?;
        is_written.ok_or_else(|| refused(&address, "is between two publications. Run `apply` to continue it"))?;
        let confirming = zone.publish(sent.publication.clone(), operation_timeout(&address), async |_| Ok::<_, DeploymentError>(()));
        let publication = Box::pin(step.unless_drained(confirming)).await??;
        Ok(Outputs::of::<Announcement>(HostnameRecords { publication, ..sent.clone() }))
    }
}

// --- [ZONES]

pub(crate) fn declared(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> {
    environment.zones().filter_map(|(_, zone)| Some((zone.id().into(), zone, zone.managed()?.0)))
}

pub(crate) fn adopted(environment: &Environment) -> impl Iterator<Item = (Address, &DnsZone, &Origin)> { declared(environment).filter(|(_, _, origin)| matches!(origin, Origin::Adopt { .. })) }

pub(crate) fn followed<'named>(environment: &'named Environment, state: &Snapshot) -> impl Iterator<Item = (Address, &'named DnsZone, &'named Origin)> {
    declared(environment).filter(|(address, _, origin)| matches!(origin, Origin::Adopt { .. }) || !state.is_vacant(address))
}

fn selected(origin: &Origin, serving: &Identity) -> Origin { if *origin == Origin::Create { Origin::Existing(serving.id.clone()) } else { origin.clone() } }

impl Snapshot {
    pub(crate) fn recorded_zone(&self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
        match (origin.id(), self.object(address)) {
            (Some(id), Some(object)) if !object.identity.has_id(id) => self.acquired(address, origin, provider),
            (_, object) => Ok(object.cloned()),
        }
    }

    pub(crate) fn compare_zone(&self, address: &Address, origin: &Origin, serving: &Observation<Zone>) -> Result<ResourceObservation, DeploymentError> {
        let Observation { identity, observed: Zone { provider, account, .. }, .. } = serving;
        let (acquired, recorded) = (self.acquired(address, &selected(origin, identity), *provider)?, self.recorded_zone(address, origin, *provider)?);
        let is_current = acquired.zip(*provider).is_some_and(|(object, provider)| {
            let is_marked = object.owner.zip(serving.owning_request()).is_none_or(|(owner, marked)| owner == marked);
            is_marked && object.matches(provider, account.as_deref(), serving)
        });
        let state = ObservedState::from((!is_current).then(|| "identity".to_owned()).into_iter().collect::<BTreeSet<_>>());
        let recorded = recorded.as_ref();
        let fields = [
            Field::of("identity", (), recorded.map(|object| &object.identity), identity),
            Field::of("account", (), recorded.map(|object| &object.account), account),
            Field::of("provider", (), recorded.and_then(|object| Some(&object.scope.as_ref()?.provider)), provider.map(Provider::name)),
            Field::of("ready", true, recorded.map(|_| true), serving.is_ready()),
        ];
        Ok(ResourceObservation::from(state).with_fields(fields.into_iter().flatten()))
    }
}

impl Operator<'_> {
    pub(crate) async fn acquire_zone(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let change = step.change;
        let declared = step.work::<DnsZone>()?;
        let (origin, _) = declared.managed().ok_or_else(|| refused(&change.address, "is served outside the selected providers"))?;
        let zone = self.accounts.zone_client(declared).await?;
        let origin = &selected(origin, &zone.zone().identity);
        let created = async |_: &mut Step<'_, Infrastructure, DeploymentError>| Err(refused(&change.address, "is found by its domain, and nothing adopts it"));
        let (object, _) = state.obtain::<Zone>(zone.managed()?, origin, step, created, |_| Ok(None)).await?;
        Ok(acquired::<DnsZone, _>(step, object, origin, ()))
    }

    pub(crate) async fn foreign_records(&self, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
        let Some((declared, object)) = state.work_of::<DnsZone>(address).zip(state.removable(address)) else { return Ok(BTreeSet::new()) };
        let Some(zone) = self.accounts.recorded_zone(declared, &object.identity.id, object.account.as_deref()).await? else { return Ok(BTreeSet::new()) };
        let is_same = object.matches(zone.managed()?.provider(), zone.zone().observed.account.as_deref(), zone.zone());
        is_same.ok_or_else(|| refused(address, "has a different native identity from the recorded one"))?;
        let known = state.names().filter(|(_, known)| zone.is(&known.publication.zone)).flat_map(|(_, known)| &known.publication.records).map(RecordSet::key).collect::<BTreeSet<_>>();
        Ok(zone.contents().await?.iter().map(|row| &row.observed.key).filter(|key| !known.contains(key)).map(ToString::to_string).collect())
    }
}
