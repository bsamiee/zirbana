use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use zirbana::declaration::Lookup;
use zirbana::machine::{Machine, Retirement};
use zirbana::reference::{Address, EnvironmentAddress, Kind, Segment};
use zirbana::route::Visibility;
use zirbana::{daemon::HostDuty, environment::Environment, errors::grouped, names::Name};
use zirbana_placement::placement::Intent;
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use super::hosts::Departure;
use super::report::{Effect, Forgotten, Outcome, Reason, ServerRemoval, Settlement, Target};
use super::services::holds_data;
use super::volumes::Hosts;
use super::workloads::Runtime;
use super::{objects, refusal};
use crate::changes::Protections;
use crate::continuity::recovery::{Retention, retaining};
use crate::grants::{borrowers, yielding_borrowers};
use crate::host::each;
use crate::network::ingress::{declares, dns, edge};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::release::Contents;
use crate::state::work::filesystems::DiskExport;
use crate::state::work::networks::NetworkPart;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::Attachment;
use crate::{DeploymentError, RemovalSelection};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Inputs<'run> {
    pub(super) operator: &'run Operator<'run>,
    pub(super) recorded: Environment,
    pub(super) placed: Option<Intent>,
    pub(super) departing: BTreeMap<Name, Departure>,
    pub(super) retiring: BTreeMap<Address, &'run Retirement>,
    pub(super) kept: StayingPrograms,
    pub(super) yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    granted: BTreeMap<Address, Reason>,
    retained: BTreeMap<Address, Retention>,
    stated: Protections,
    pub(super) state: Snapshot,
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(super) struct Survey<'run> {
    #[deref]
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) state: &'run Snapshot,
    pub(super) selection: &'run RemovalSelection,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Name, Runtime>,
    pub(super) removals: BTreeMap<Target, Effect>,
    pub(super) outcomes: Vec<Outcome>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Inputs<'run> {
    pub(super) async fn read(operator: &'run Operator<'run>, selection: &RemovalSelection) -> Result<Self, DeploymentError> {
        let (document, named) = (operator.document, operator.environment);
        selection.require_open(named)?;
        let state = operator.state().await?;
        let is_empty = named.machines.is_empty() && named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty();
        let placed = (!selection.is_whole() && !is_empty).then(|| state.intent(operator)).transpose()?;
        let recorded = state.declared.as_deref().cloned().unwrap_or_else(|| Environment { id: named.id.clone(), .. });
        let unapplied = named.clusters.iter().filter(|cluster| recorded.clusters.iter().all(|known| known.id != cluster.id)).cloned().collect::<Vec<_>>();
        let recorded = Environment { clusters: [recorded.clusters.clone(), unapplied].concat(), preview: named.preview, ..recorded };
        let observing = operator.run.bounded(async || {
            let grants = operator.grants(Some(&state)).await;
            Ok::<_, DeploymentError>(grants.observed(&state, &grants.recorded(&state, Scope::everything())).await?)
        });
        let lent = observing.await?.grants;
        let inputs = Self {
            operator,
            recorded,
            placed,
            departing: BTreeMap::new(),
            retiring: named.retire_machines.iter().map(|request| (Address::from(&request.machine), request)).collect(),
            kept: StayingPrograms::default(),
            yielding: yielding_borrowers(&lent),
            granted: BTreeMap::new(),
            retained: retaining(&state),
            stated: Protections::from(&operator.view),
            state,
        };
        let borrowed = borrowers(&lent);
        let kept = inputs.state.staying(&borrowed, |owner| !inputs.declares(owner));
        let granted = inputs.granted(borrowed, &kept);
        let inputs = Self { kept, granted, ..inputs };
        let departing = Survey { inputs: &inputs, state: &inputs.state, selection }.departures()?;
        Ok(Self { departing, ..inputs })
    }

    pub(super) fn as_recorded(&self) -> Operator<'_> { self.operator.with_environment(&self.recorded) }

    // --- [DEFINITION]

    pub(super) fn declares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Volume(name)] => self.operator.environment.volumes.find(name).is_some(),
            _ => self.placed.as_ref().is_some_and(|placed| declares(placed, address)),
        }
    }

    pub(super) fn serving(&self) -> Option<Reason> { self.granted.iter().find(|(address, _)| address.kind() == Kind::Route).map(|(_, reason)| reason.clone()) }

    fn granted(&self, borrowers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>, kept: &StayingPrograms) -> BTreeMap<Address, Reason> {
        let objects = borrowers.into_iter().map(|(object, users)| (object.clone(), Reason::Granted { object: Box::new(object), users })).collect::<BTreeMap<_, _>>();
        let programs = kept.programs.iter().filter_map(|(owner, used)| Some((owner.clone(), objects.get(used.first()?)?.clone()))).collect::<BTreeMap<_, _>>();
        let released = programs.keys().filter_map(|owner| self.state.work_of::<Contents>(&owner.child(Segment::Release))).flat_map(|contents| &contents.routes);
        let routes = released.chain(&self.recorded.routes).filter(|route| route.visibility == Visibility::Public).filter_map(|route| {
            let reason = programs.get(&route.target.declared()?.owner())?;
            Some((Segment::Route(self.recorded.hostname(route).ok()??).into(), reason.clone()))
        });
        let routes = routes.collect::<Vec<_>>();
        chain!(objects, programs, routes).collect()
    }

    // --- [MACHINES]

    pub(super) fn empties(&self, machine: &Name) -> bool { self.departing.get(machine) == Some(&Departure::Emptied) }

    pub(super) fn forgets(&self, machine: &Name) -> bool { self.departing.get(machine) == Some(&Departure::Forgotten) }

    fn is_forgotten(&self, address: &Address) -> bool { matches!(address.segments(), [Segment::Machine(machine)] if self.forgets(machine)) }

    pub(super) fn has_left(&self, machine: &Name) -> bool { !self.empties(machine) && self.operator.environment.machines.find(machine).is_none() }

    pub(super) fn emptied_machines(&self) -> impl Iterator<Item = &Machine> { self.recorded.machines.iter().filter(|machine| self.empties(machine.id.name())) }

    pub(super) fn leaving(&self) -> BTreeSet<Name> { self.departing.keys().chain(self.retiring.values().map(|request| request.machine.name())).cloned().collect() }

    // --- [NAMES]

    pub(super) fn retires_order(&self, state: &Snapshot, owner: &Address) -> bool { self.retiring.contains_key(owner) && state.lone_order(owner).is_some() }

    pub(super) fn selected(&self, selection: RemovalSelection) -> RemovalSelection {
        selection.filter_map(|address| match address.order() {
            Some((owner, _)) => (!self.retires_order(&self.state, &owner)).then_some(address),
            None if self.retires_order(&self.state, &address) => Some(address),
            None => Some(objects::order_at(&self.state, &address).unwrap_or(address)),
        })
    }
}

impl RemovalSelection {
    fn require_open(&self, named: &Environment) -> Result<(), DeploymentError> {
        let Environment { machines, clusters, retire_machines, routes, daemons, .. } = named;
        match self {
            Self::Workloads if !retire_machines.is_empty() => {
                let listed = retire_machines.iter().map(|request| &request.machine).format(", ");
                Err(refusal(format!("`--workloads` keeps every server, and `retireMachines` lists {listed}. Run `destroy` without it first")))
            }
            Self::Obsolete { .. } if machines.is_empty() && clusters.is_empty() && !(routes.is_empty() && daemons.is_empty()) => {
                let left = routes.iter().map(|route| format!("a route to {}", route.target)).chain(daemons.iter().map(|daemon| daemon.id.to_string())).join(", ");
                Err(refusal(format!("the environment declares no machine or cluster and still declares {left}. Remove them from the definition first")))
            }
            Self::Obsolete { .. } | Self::Workloads => Ok(()),
        }
    }
}

// --- [DISCOVERY]

impl Survey<'_> {
    pub(super) fn clears(&self, machine: &Name) -> bool { self.selection.is_whole() || self.empties(machine) }

    pub(super) fn is_disposable(&self) -> bool { self.inputs.operator.environment.preview }

    pub(super) fn holds(&self, address: &Address) -> bool {
        let state = self.state;
        if let Some((owner, order)) = address.order() {
            return objects::failed(state, &owner, order).is_some();
        }
        let is_known = match address.segments() {
            [Segment::Machine(machine)] => state.hosts.contains_key(machine),
            [Segment::Route(host)] => state.names().any(|(named, _)| named == host),
            _ => self.server(address).is_some() || state.volumes.selected(address).next().is_some(),
        };
        is_known || state.record(address).is_some_and(|record| record.removed().is_none() && !record.is_vacant())
    }

    pub(super) async fn discover(&self) -> Result<Discovery, DeploymentError> {
        let ((machines, services, read), retired, ordered, programs) = tokio::join!(self.reach(), self.retired(), Box::pin(self.orders()), self.programs());
        let (forgotten, unread) = split(read);
        let left = objects::without(self.state, ordered.iter().filter(|(_, order)| order.is_ok()).map(|(address, _)| address));
        let survey = Survey { state: &left, ..*self };
        let (mut leaving, kept) = split(survey.workloads(&machines, unread.iter().any(Outcome::blocks_retirement)));
        let (programs, running) = split(programs);
        leaving.extend(programs);
        let lost = survey.lost(&running);
        let running = running.into_iter().filter(|outcome| !outcome.target.resource().is_some_and(|address| lost.contains_key(address))).collect::<Vec<_>>();
        let absent = retired.iter().filter(|(_, judged)| matches!(judged, Ok(Effect::Server(ServerRemoval { allocation: None, .. })))).filter_map(|(address, _)| address.on_machine().0);
        let absent = absent.chain(self.departing.keys().filter(|machine| self.forgets(machine))).cloned().collect();
        let hosts = Hosts { machines: &machines, absent: &absent, leaving: &leaving };
        let (withdrawn, objects, namespaces) = tokio::join!(survey.withdrawn(), Box::pin(survey.objects(hosts, &lost)), survey.namespaces(&running));
        let (objects, retained) = objects?;
        let gone = self.selection.data().into_iter().flatten().filter(|address| objects::was_removed(self.state, address) && !self.is_forgotten(address));
        let gone = gone.map(|address| Outcome { target: address.clone().into(), settlement: Settlement::Absent });
        let (found, failed) = split(chain!(withdrawn, retired, ordered, namespaces));

        let routed = dns::routed_resources(survey.state, |route| !found.contains_key(route));
        let (pending, objects): (Vec<_>, BTreeMap<_, _>) = objects.into_iter().partition_map(|(address, effect)| {
            if routed.contains(&address) { Either::Left(Outcome::kept(address, Reason::Unnamed("a route still awaits DNS withdrawal".to_owned()))) } else { Either::Right((address, effect)) }
        });
        let emptied = survey.emptied(&objects);
        let kept = kept.into_iter().filter(|outcome| match &outcome.target {
            Target::Volume { machine, name } => emptied.get(machine.name()).is_none_or(|removed| !removed.contains(name.as_str())),
            Target::Resource(_) | Target::Container { .. } | Target::Network { .. } | Target::Program { .. } => true,
        });
        let running = running.into_iter().filter(|outcome| !retained.contains(outcome)).collect::<Vec<_>>();
        let outcomes = chain!(unread, failed, gone, kept, running, retained, pending).collect::<Vec<_>>();
        let units = match self.selection {
            RemovalSelection::Obsolete { .. } => Vec::new(),
            RemovalSelection::Workloads if outcomes.iter().any(Outcome::blocks_retirement) => vec![Segment::Daemons],
            RemovalSelection::Workloads => vec![Segment::Daemons, HostDuty::Backup.into()],
        };
        let supervised = machines.keys().cartesian_product(units).map(|(machine, unit)| (Address::from(StepKind::Machine(machine)).child(unit), Effect::Units));
        let (emptying, standing) = split(survey.emptying(&services, hosts, &outcomes, &emptied).await);
        let outcomes = chain!(outcomes, standing, survey.allocations(&machines, &emptied)).collect::<Vec<_>>();

        let staying = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Kept(_) | Settlement::Unavailable(_)));
        let staying = staying.filter_map(|outcome| outcome.target.resource()).collect::<BTreeSet<_>>();
        let (crossed, resources): (Vec<_>, Vec<_>) =
            chain!(found, forgotten, supervised, objects, emptying).partition_map(|(address, effect)| match self.crossed(&address, |machine| staying.contains(&Address::from(machine))) {
                Some(reason) => Either::Left(Outcome::kept(address, reason)),
                None => Either::Right((Target::from(address), effect)),
            });
        let outcomes = chain!(outcomes, crossed, survey.archived()).collect();
        leaving.extend(resources);
        Ok(Discovery { machines, removals: leaving, outcomes })
    }

    fn archived(&self) -> Vec<Outcome> {
        let named = self.operator.environment;
        let is_leaving = self.selection.is_whole() || named.machines.is_empty() && named.machine_pools.is_empty();
        let prefix = Box::<str>::from(self.operator.archive_prefix());
        let policies = named.backup.iter().chain(self.state.former_policies(named)).filter(|_| is_leaving);
        policies.map(|policy| Outcome::kept(Address::from(Segment::Backup), Reason::Archived { store: policy.store.to_string().into(), prefix: prefix.clone() })).collect()
    }

    fn emptied<'held>(&'held self, objects: &'held BTreeMap<Address, Effect>) -> BTreeMap<&'held Name, BTreeSet<&'held str>> {
        let state = self.state;
        let servers = state.services.instances.iter().filter(|(name, held)| {
            let address = held.address(name);
            let is_kept = self.declares(&address) && !state.loses_data(name, |volume| volume.machine().is_some_and(|on| self.has_left(on)));
            held.volumes().next().is_none() && !is_kept && (objects.contains_key(&address.child(Segment::Runtime)) || held.is_shared() && held.owners().all(|owner| objects.contains_key(owner)))
        });
        let implicit = servers.flat_map(|(name, _)| state.service_volumes(name)).filter_map(|volume| Some((volume.machine()?, volume)));
        let selected = objects.values().filter_map(|effect| if let Effect::Storage { deleted, .. } = effect { Some(deleted) } else { None });
        let selected = selected.flatten().flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume)));
        grouped(implicit.chain(selected).map(|(on, volume)| (on, [volume.name()])))
    }

    // --- [PROTECTION]

    pub(super) fn protection(&self, address: &Address) -> Option<Reason> {
        if self.is_disposable() {
            return None;
        }
        let state = self.state;
        let release = match address.segments() {
            [app @ Segment::App(_), Segment::Process(_), ..] => Some(Address::from(app.clone()).child(Segment::Release)),
            _ => None,
        };
        let servers = state.services.instances.iter().filter(|(name, held)| held.address(name).contains(address));
        let shares = servers.flat_map(|(_, held)| &held.ownership).flat_map(|held| held.shares.values());
        let home = state.services.home(address).map(|(name, _)| state.services.address(name));
        let disposed = iter::once(address).chain(shares).chain(&home).collect::<Vec<_>>();
        let hosted = state.volumes.at(address).into_iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        let is_disposed = |held: &&Address| disposed.iter().copied().chain(&hosted).any(|part| held.contains(part) || part.contains(held));
        let on_machine = |object: &Address| match address.segments() {
            [Segment::Machine(name)] => state.services.home(object).is_some_and(|(server, _)| state.writes_on(server, Some(name))),
            _ => false,
        };
        let attached = state.outputs::<Attachment>(&address.child(Segment::Attachment)).filter(|_| address.kind() == Kind::Address).map(|attached| Address::from(&attached.machine));
        if let Some((_, reason)) = self.granted.iter().find(|(held, _)| is_disposed(held) || on_machine(held) || attached.as_ref() == Some(*held)) {
            return Some(reason.clone());
        }
        let is_lifted = |held: &Address| self.stated.of(held) == Some(false) && self.is_abandoned(held);
        let mounted_protection = state.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).filter(is_disposed);
        let recorded = state.protections(release.as_ref().unwrap_or(address)).chain(mounted_protection).find(|held| !is_lifted(held));
        let protected = recorded.or_else(|| self.stated.protected().find(is_disposed)).map(|held| Reason::Protected(held.clone()));
        protected.or_else(|| self.retained.iter().find(|(held, _)| is_disposed(held)).map(|(held, retention)| Reason::Restoring(Box::new(held.clone()), *retention)))
    }
}

pub(super) fn split<T: Into<Target> + Ord>(judged: impl IntoIterator<Item = (T, Result<Effect, impl Into<Settlement>>)>) -> (BTreeMap<T, Effect>, Vec<Outcome>) {
    judged.into_iter().partition_map(|(target, judged)| match judged {
        Ok(effect) => Either::Left((target, effect)),
        Err(settlement) => Either::Right(Outcome { target: target.into(), settlement: settlement.into() }),
    })
}

// --- [RESOURCES]

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let stays = |address: &Address| holds_data(state, address) || state.record(address).is_some_and(Record::is_protected);
    let network = |name: &Name| named.networks.find(name).filter(|network| network.provider.is_some());
    let subnet = |name: &Name, cidr| network(name).and_then(|network| network.subnets.iter().find(|held| held.cidr == cidr));
    let is_current = |address: &Address| match address.segments() {
        [Segment::Network(name)] => network(name).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr)] => subnet(name, *cidr).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => subnet(name, *cidr).is_some_and(|held| held.nat.is_some()),
        [Segment::Network(left), Segment::Peering(right)] => network(left).zip(network(right)).is_some_and(|(first, second)| first.is_peered_with(second)),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => named.asset(address).is_some(),
        [Segment::SharedFilesystem(name)] | [Segment::SharedFilesystem(name), Segment::Subnet(_)] => state.outputs::<DiskExport>(address).is_some() || named.shared_filesystems.find(name).is_some(),
        [Segment::Zone(_)] => dns::declared(named).any(|(zone, ..)| zone == *address),
        [Segment::Services, Segment::Backup, ..] => named.backup.as_ref().is_some_and(|policy| policy.branches.is_some()),
        [Segment::Cluster(name)] => named.clusters.find(name).is_some(),
        [Segment::Zone(_), Segment::Tunnel] => edge::tunnels(named).contains_key(address),
        [Segment::Machine(_), ..] | [Segment::App(_), Segment::Process(_)] => true,
        [Segment::Route(_)] => declares(address),
        [owner, Segment::Runtime | Segment::Release | Segment::Ingress] => !stays(address) || declares(&owner.clone().into()),
        _ => !stays(address) || declares(address),
    };
    let recorded = state.records.iter().filter(|(address, record)| address.kind() != Kind::Order && (record.current.is_some() || record.open().is_some())).map(|(address, _)| address.clone());
    let named = state.names().map(|(host, _)| Address::from(Segment::Route(host.clone())));
    recorded.chain(named).filter(|address| !is_current(address)).sorted().dedup().collect()
}

impl Survey<'_> {
    async fn objects(&self, hosts: Hosts<'_>, lost: &BTreeMap<Address, BTreeSet<Address>>) -> Result<(BTreeMap<Address, Effect>, Vec<Outcome>), DeploymentError> {
        let state = self.state;
        let Some(selected) = self.selection.data() else {
            let made = state.resources().filter(|address| self.is_disposable() && !state.is_adopted(address) && state.object(address).is_some_and(|object| object.owner.is_some()));
            return Ok(split(each(made, self.operator.run.parallel, async |address| (address.clone(), Box::pin(self.look(address)).await)).await));
        };
        let data = &selected.iter().filter(|address| address.order().is_none() && !self.is_forgotten(address) && !objects::was_removed(state, address)).cloned().collect::<BTreeSet<_>>();

        let undeclared = undeclared(state, self.operator.environment, |address| self.declares(address)).into_iter().filter(|address| address.kind() != Kind::Route && !state.is_borrowed(address));
        let placed = state.stored().map(|(name, _)| name).dedup().flat_map(|name| {
            let (address, held) = (state.services.address(name), state.services.instances.get(name));
            let has_left = state.loses_data(name, |volume| volume.machine().is_some_and(|on| self.has_left(on)));
            let shares = held.filter(|_| has_left).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.values().cloned());
            shares.chain((has_left || !self.declares(&address)).then(|| address.child(Segment::Runtime)))
        });
        let storage = data.iter().filter(|address| state.volumes.selected(address).next().is_some()).collect::<Vec<_>>();
        let is_covered = |target: &Address| {
            let is_wider = |other: &Address| other.segments().len() < target.segments().len() && state.volumes.selected(target).all(|volume| volume.is_selected(other));
            target.kind() == Kind::Replica && storage.iter().any(|other| is_wider(other))
        };
        let (covered, storage): (BTreeSet<_>, BTreeSet<_>) = storage.iter().map(|&address| address.clone()).partition(is_covered);
        let is_left = |name: &Name, on: &Name| (self.has_left(on) || !self.declares(&state.services.address(name))) && !state.writes_on(name, Some(on));
        let copies = state.service_copies().filter(|(copy, name, on)| data.contains(copy) || is_left(name, on)).map(|(copy, ..)| copy);
        let lost_with = lost.iter().flat_map(|(cluster, held)| held.iter().chain([cluster])).cloned().collect::<BTreeSet<_>>();
        let undeclared = chain!(undeclared, placed.filter(|named| data.contains(named)), storage, copies).filter(|address| !lost_with.contains(address)).collect::<BTreeSet<_>>();
        let is_default = |address: &&Address| state.outputs::<NetworkPart>(address).is_some_and(|supplied| supplied.details.default);
        let defaults = undeclared.iter().filter(is_default).cloned().collect::<BTreeSet<_>>();

        let default = |target: &Address| defaults.contains(target).then(|| Reason::Stated("the default subnet belongs to its network".to_owned()));
        let refused = undeclared.iter().filter_map(|target| Some((target, default(target).or_else(|| self.refusal(target))?))).collect::<BTreeMap<_, _>>();
        let open = undeclared.iter().filter(|target| !refused.contains_key(target)).cloned().collect();
        let reading = each(self.free(open, &defaults), self.operator.run.parallel, async |target| {
            let effect = DeploymentError::contained(self.effect(hosts, &target).await)?;
            Ok::<_, DeploymentError>((target, effect))
        });
        let read = reading.await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let leaving = self.free(read.iter().filter(|(_, effect)| effect.is_ok()).map(|(target, _)| target.clone()).collect(), &defaults);
        let gone = chain!(&leaving, &defaults, self.retiring.keys()).cloned().collect::<BTreeSet<_>>();
        let goes_along = |target: &Address| defaults.contains(target) && leaving.iter().any(|network| network.contains(target));
        let outcomes = undeclared.difference(&leaving).filter(|&target| !goes_along(target)).filter_map(|target| {
            let needed = || Some(needed_by(&self.consumer(target, &(&gone | &BTreeSet::from([target.clone()])))?));
            let unread = || Some(Settlement::from(read.get(target)?.as_ref().err()?.clone()));
            let settlement = refused.get(target).cloned().or_else(needed).map(Settlement::from).or_else(unread)?;
            Some(Outcome { target: target.clone().into(), settlement })
        });
        let outcomes = outcomes.collect::<Vec<_>>();
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))));
        let answered = chain!(answered.filter_map(|outcome| outcome.target.resource()), &leaving, &covered, &lost_with).cloned().collect::<BTreeSet<_>>();
        let kept = outcomes.iter().filter_map(|outcome| if let Settlement::Kept(reason) = &outcome.settlement { Some((outcome.target.resource()?, reason)) } else { None }).collect::<BTreeMap<_, _>>();
        let unretained = || Reason::Stated(format!("only retained data can be selected for deletion. Retained resources include {}", outcomes.iter().map(|outcome| &outcome.target).format(", ")));
        let unanswered = data.difference(&answered).map(|address| DeploymentError::from(kept.get(address).map_or_else(unretained, |&reason| reason.clone())).at(address.clone()));
        DeploymentError::all(unanswered)?;
        let forgotten = lost.iter().map(|(cluster, held)| (cluster.clone(), Effect::Forgotten(Forgotten::Cluster(held.clone()))));
        let effects = read.into_iter().filter(|(target, _)| leaving.contains(target)).filter_map(|(target, effect)| Some((target, effect.ok()?)));
        Ok((effects.chain(forgotten).collect(), outcomes))
    }

    fn free(&self, targets: BTreeSet<Address>, beside: &BTreeSet<Address>) -> BTreeSet<Address> {
        let free = |targets: &BTreeSet<Address>| {
            let leaving = chain!(targets, beside, self.retiring.keys()).cloned().collect();
            let free = targets.iter().filter(|target| self.consumer(target, &leaving).is_none()).cloned().collect::<BTreeSet<_>>();
            (free.len() < targets.len()).then_some(free)
        };
        iter::successors(Some(targets), free).last().unwrap_or_default()
    }

    fn consumer(&self, target: &Address, leaving: &BTreeSet<Address>) -> Option<Address> {
        let mut consumers = self.state.consumers(target, leaving);
        let is_kept = |user: &Address| self.declares(user) || self.protection(user).is_some() || user.parent().is_some_and(|parent| parent.kind() == Kind::Instance && self.declares(&parent));
        let consumer = match target.kind() {
            Kind::Volume | Kind::Cluster => consumers.find(is_kept),
            _ => consumers.next(),
        };
        consumer.filter(|_| !self.is_abandoned(target))
    }

    pub(super) fn is_chosen(&self, target: &Address) -> bool { self.selection.data().is_some_and(|data| data.contains(target)) }

    fn refusal(&self, target: &Address) -> Option<Reason> {
        let state = self.state;
        if let Some((_, name, on)) = state.service_copies().find(|(copy, ..)| copy == target) {
            let whole = state.services.address(name).child(Segment::Runtime);
            return state.writes_on(name, Some(on)).then(|| Reason::Stated(format!("it writes. Let another server take over first, or name `{whole}` to delete the instance")));
        }
        let is_confirmed =
            target.kind() == Kind::Cluster || self.server(target).is_some() || state.record(target).is_some_and(|record| record.current.is_some()) || state.volumes.selected(target).next().is_some();
        let mounting = state.mounts().filter(|(mount, ..)| mount.root() == target.root()).map(|(_, on, _)| Address::from(StepKind::Machine(on)).to_string()).collect::<BTreeSet<_>>();
        match self.protection(target) {
            Some(reason) => Some(reason),
            None if !mounting.is_empty() => Some(Reason::Attached(mounting)),
            None if target.kind() == Kind::Volume && self.declares(target) && !self.is_abandoned(target) => Some(Reason::Declared),
            None if !is_confirmed => Some(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())),
            None if target.kind() != Kind::Disk && !self.is_chosen(target) && state.is_adopted(target) => Some(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))),
            None => None,
        }
    }

    async fn effect(&self, hosts: Hosts<'_>, target: &Address) -> Result<Effect, DeploymentError> {
        let (state, is_named) = (self.state, self.is_chosen(target));
        let volumes = state.volumes.selected(target).collect::<Vec<_>>();
        if !volumes.is_empty() {
            return self.storage(target, &volumes, hosts).await;
        }
        if target.kind() == Kind::Cluster {
            return self.cluster(target).await;
        }
        let server = self.server(target);
        let is_data = server.is_some() || holds_data(state, target);
        let asking = (server.is_none() && (is_named || !is_data)).then(|| Box::pin(self.unnamed(target)));
        let looking = async {
            match &server {
                Some(server) => server.describe(target, hosts.machines).await,
                None => Box::pin(self.look(target)).await,
            }
        };
        let (unnamed, found) = tokio::join!(OptionFuture::from(asking), looking);
        let unnamed = match DeploymentError::contained(unnamed.transpose())? {
            Err(error) if is_data => Some(format!("nobody can tell what else it holds: {error}")),
            answered => answered?.flatten(),
        };
        unnamed.map_or(Ok(()), |reason| Err(DeploymentError::from(Reason::Unnamed(reason))))?;
        match found? {
            Effect::Object(Some(object)) if is_data && !is_named => Err(Reason::Stated(format!("it holds data ({object}). Name `{target}` to delete it")).into()),
            Effect::Forgotten(Forgotten::Machine(machine)) if !is_named => Err(Reason::Stated(format!("its data was on {machine}, which left the definition. Name `{target}` to forget it")).into()),
            effect => Ok(effect),
        }
    }
}

// --- [CONSUMERS]

pub(super) fn needed_by(consumer: &Address) -> Reason { Reason::Stated(format!("{consumer} needs it")) }
