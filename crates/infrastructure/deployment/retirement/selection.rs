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

use super::data::{Hosts, holds_data};
use super::report::{Effect, Forgotten, Outcome, Reason, Settlement, Target};
use super::workloads::Runtime;
use super::{objects, refusal};
use crate::changes::Protections;
use crate::continuity::recovery::Retention;
use crate::grants::{borrowers, yielding_borrowers};
use crate::host::each;
use crate::network::ingress::{declares, dns, edge};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::record::Instance;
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
    pub(super) emptied: BTreeSet<Name> = BTreeSet::new(),
    pub(super) forgotten: BTreeSet<Name> = BTreeSet::new(),
    pub(super) leaving: BTreeSet<Name> = BTreeSet::new(),
    pub(super) retiring: BTreeMap<Address, &'run Retirement>,
    pub(super) kept: StayingPrograms,
    pub(super) yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    granted: BTreeMap<Address, Reason>,
    retained: BTreeMap<Address, Retention>,
    stated: Protections,
    pub(super) state: Snapshot,
}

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
        let lent = operator.observed_grants(&state).await?;
        let borrowed = borrowers(&lent);
        let kept = state.staying(&borrowed, |owner| !placed.as_ref().is_some_and(|placed| declares(placed, owner)));
        let objects = borrowed.into_iter().map(|(object, users)| (object.clone(), Reason::Granted { object: Box::new(object), users })).collect::<BTreeMap<_, _>>();
        let programs = kept.programs.iter().filter_map(|(owner, used)| Some((owner.clone(), objects.get(used.first()?)?.clone()))).collect::<BTreeMap<_, _>>();
        let released = programs.keys().filter_map(|owner| state.work_of::<Contents>(&owner.child(Segment::Release))).flat_map(|contents| &contents.routes);
        let routes = released.chain(&recorded.routes).filter(|route| route.visibility() == Visibility::Public).filter_map(|route| {
            let reason = programs.get(&route.target.declared()?.owner())?;
            Some((Segment::Route(recorded.hostname(route).ok()??).into(), reason.clone()))
        });
        let routes = routes.collect::<Vec<_>>();

        let inputs = Self {
            operator,
            recorded,
            placed,
            retiring: named.retire_machines.iter().map(|request| (Address::from(&request.machine), request)).collect(),
            kept,
            yielding: yielding_borrowers(&lent),
            granted: chain!(objects, programs, routes).collect(),
            retained: state.retentions(),
            stated: Protections::from(&operator.view),
            state,
            ..
        };
        let (emptied, forgotten) = Survey { inputs: &inputs, state: &inputs.state, selection }.departures()?;
        let leaving = chain!(&emptied, &forgotten, inputs.retiring.values().map(|request| request.machine.name())).cloned().collect();
        Ok(Self { emptied, forgotten, leaving, ..inputs })
    }

    pub(super) fn as_recorded(&self) -> Operator<'_> { self.operator.with_environment(&self.recorded) }
    pub(super) fn serving(&self) -> Option<Reason> { self.granted.iter().find(|(address, _)| address.kind() == Kind::Route).map(|(_, reason)| reason.clone()) }
    pub(super) fn has_left(&self, machine: &Name) -> bool { !self.emptied.contains(machine) && self.operator.environment.machines.find(machine).is_none() }
    pub(super) fn emptied_machines(&self) -> impl Iterator<Item = &Machine> { self.recorded.machines.iter().filter(|machine| self.emptied.contains(machine.id.name())) }
    pub(super) fn retires_order(&self, state: &Snapshot, owner: &Address) -> bool { self.retiring.contains_key(owner) && state.lone_order(owner).is_some() }

    pub(super) fn declares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Volume(name)] => self.operator.environment.volumes.find(name).is_some(),
            _ => self.placed.as_ref().is_some_and(|placed| declares(placed, address)),
        }
    }

    pub(super) fn selected(&self, selection: RemovalSelection) -> RemovalSelection {
        let state = &self.state;
        let is_order_of = |held: &Address, owner: &Address| held.order().is_some_and(|(parent, _)| parent == *owner);
        let removed = |owner: &Address| state.records.iter().find(|(held, record)| record.removed().is_some() && is_order_of(held, owner)).map(|(held, _)| held.clone());
        selection.filter_map(|address| match (address.order(), state.lone_order(&address)) {
            (Some((owner, _)), _) => (!self.retires_order(state, &owner)).then_some(address),
            (None, Some(order)) if !self.retiring.contains_key(&address) => Some(address.child(Segment::Order(order.id))),
            (None, None) if state.record(&address).is_none() => Some(removed(&address).unwrap_or(address)),
            (None, _) => Some(address),
        })
    }

    fn is_forgotten(&self, address: &Address) -> bool { matches!(address.segments(), [Segment::Machine(machine)] if self.forgotten.contains(machine)) }
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(super) struct Survey<'run> {
    #[deref]
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) state: &'run Snapshot,
    pub(super) selection: &'run RemovalSelection,
}

impl Survey<'_> {
    pub(super) fn clears(&self, machine: &Name) -> bool { self.selection.is_whole() || self.emptied.contains(machine) }
    pub(super) fn is_disposable(&self) -> bool { self.inputs.operator.environment.preview }
    pub(super) fn is_chosen(&self, target: &Address) -> bool { self.selection.data().is_some_and(|data| data.contains(target)) }

    pub(super) fn holds(&self, address: &Address) -> bool {
        let state = self.state;
        let is_recorded = || state.record(address).is_some_and(|record| record.removed().is_none() && !record.is_vacant());
        match (address.order(), address.segments()) {
            (Some((owner, order)), _) => objects::failed(state, &owner, order).is_some(),
            (None, [Segment::Machine(machine)]) => state.hosts.contains_key(machine) || is_recorded(),
            (None, [Segment::Route(host)]) => state.names().any(|(named, _)| named == host) || is_recorded(),
            (None, _) => self.server(address).is_some() || state.volumes.selected(address).next().is_some() || is_recorded(),
        }
    }

    pub(super) fn protection(&self, address: &Address) -> Option<Reason> {
        if self.is_disposable() {
            return None;
        }
        let state = self.state;
        let release = matches!(address.segments(), [Segment::App(_), Segment::Process(_), ..]).then(|| Address::from(address.root().clone()).child(Segment::Release));
        let shares = state.services.servers().filter(|server| server.address().contains(address)).flat_map(|server| server.instance.shares()).map(|(_, owner)| owner);
        let home = state.services.home(address).map(|(name, _)| state.services.address(name));
        let disposed = chain!([address], shares, &home, &release).collect::<Vec<_>>();
        let hosted = state.volumes.at(address).into_iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        let is_disposed = |held: &&Address| disposed.iter().copied().chain(&hosted).any(|part| held.contains(part) || part.contains(held));
        let on_machine = |object: &Address| matches!(address.segments(), [Segment::Machine(name)] if state.services.home(object).is_some_and(|(server, _)| state.writes_on(server, Some(name))));
        let attached = state.outputs::<Attachment>(&address.child(Segment::Attachment)).filter(|_| address.kind() == Kind::Address).map(|attached| Address::from(&attached.machine));
        if let Some((_, reason)) = self.granted.iter().find(|(held, _)| is_disposed(held) || on_machine(held) || attached.as_ref() == Some(*held)) {
            return Some(reason.clone());
        }
        let is_lifted = |held: &Address| self.stated.of(held) == Some(false) && self.is_abandoned(held);
        let recorded = state.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).filter(is_disposed).find(|held| !is_lifted(held));
        let protected = recorded.or_else(|| self.stated.protected().find(is_disposed)).map(|held| Reason::Protected(held.clone()));
        protected.or_else(|| self.retained.iter().find(|(held, _)| is_disposed(held)).map(|(held, retention)| Reason::Restoring(Box::new(held.clone()), *retention)))
    }

    pub(super) async fn discover(&self) -> Result<Discovery, DeploymentError> {
        let ((machines, services, read), retired, ordered, programs) = tokio::join!(self.reach(), self.retired(), Box::pin(self.orders()), self.programs());
        let (forgotten, unread) = split(read);
        let mut left = self.state.clone();
        ordered.iter().filter(|(_, order)| order.is_ok()).filter_map(|(address, _)| address.order()).for_each(|(owner, order)| left.forget_order(&owner, order));
        let survey = Survey { state: &left, ..*self };
        let (mut leaving, kept) = split(survey.workloads(&machines, unread.iter().any(Outcome::blocks_retirement)));
        let (programs, running) = split(programs);
        leaving.extend(programs);
        let lost = survey.lost(&running);
        let running = running.into_iter().filter(|outcome| !outcome.target.resource().is_some_and(|address| lost.contains_key(address))).collect::<Vec<_>>();
        let absent = retired.iter().filter(|(_, judged)| matches!(judged, Ok(Effect::Object(None)))).filter_map(|(address, _)| address.on_machine().0);
        let absent = absent.chain(&self.forgotten).cloned().collect();
        let hosts = Hosts { machines: &machines, services: &services, absent: &absent, leaving: &leaving };
        let (withdrawn, objects, namespaces) = tokio::join!(survey.withdrawn(), Box::pin(survey.objects(hosts, &lost)), survey.namespaces(&running));
        let (objects, retained) = objects?;
        let gone = self.selection.data().into_iter().flatten().filter(|address| objects::was_removed(self.state, address) && !self.is_forgotten(address));
        let gone = gone.map(|address| Outcome { target: address.clone().into(), settlement: Settlement::Absent });
        let (found, failed) = split(chain!(withdrawn, retired, ordered, namespaces));

        let routed = dns::routed_resources(survey.state, |route| !found.contains_key(route));
        let erased = survey.erased(&objects);
        let is_erased = |target: &Target| matches!(target, Target::Volume { machine, name } if erased.get(machine.name()).is_some_and(|removed| removed.contains(name.as_str())));
        let kept = kept.into_iter().filter(|outcome| !is_erased(&outcome.target));
        let running = running.into_iter().filter(|outcome| !retained.contains(outcome)).collect::<Vec<_>>();
        let outcomes = chain!(unread, failed, gone, kept, running, retained).collect::<Vec<_>>();
        let units = iter::once(Segment::Daemons).chain((!outcomes.iter().any(Outcome::blocks_retirement)).then(|| HostDuty::Backup.into())).collect::<Vec<_>>();
        let supervised = machines.keys().filter(|_| self.selection.is_whole()).cartesian_product(units).map(|(machine, unit)| (Address::from(StepKind::Machine(machine)).child(unit), Effect::Units));
        let (emptying, standing) = split(survey.emptying(hosts, &outcomes, &erased).await);
        let outcomes = chain!(outcomes, standing, survey.allocations(&machines, &erased)).collect::<Vec<_>>();

        let staying = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Kept(_) | Settlement::Unavailable(_)));
        let staying = staying.filter_map(|outcome| outcome.target.resource()).collect::<BTreeSet<_>>();
        let held_back = |address: &Address| {
            let pending = routed.contains(address).then(|| Reason::Unnamed("a route still awaits DNS withdrawal".to_owned()));
            pending.or_else(|| self.crossed(address, |machine| staying.contains(&Address::from(StepKind::Machine(machine)))))
        };
        let (held, resources): (Vec<_>, Vec<_>) = chain!(found, forgotten, supervised, objects, emptying).partition_map(|(address, effect)| match held_back(&address) {
            Some(reason) => Either::Left(Outcome::kept(address, reason)),
            None => Either::Right((Target::from(address), effect)),
        });
        let outcomes = chain!(outcomes, held, survey.archived()).collect();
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

    fn erased<'held>(&'held self, objects: &'held BTreeMap<Address, Effect>) -> BTreeMap<&'held Name, BTreeSet<&'held str>> {
        let state = self.state;
        let servers = state.services.instances.iter().filter(|(name, held)| {
            let address = held.address(name);
            let is_kept = self.declares(&address) && !state.loses_data(name, |volume| volume.machine().is_some_and(|on| self.has_left(on)));
            held.volumes().next().is_none() && !is_kept && (objects.contains_key(&address.child(Segment::Runtime)) || held.is_shared() && held.owners().all(|owner| objects.contains_key(owner)))
        });
        let implicit = servers.flat_map(|(name, _)| state.service_volumes(name)).filter_map(|volume| Some((volume.machine()?, volume)));
        let selected = objects.values().filter_map(|effect| if let Effect::Storage { deleted, .. } = effect { Some(deleted) } else { None });
        let selected = selected.flatten().filter_map(|(on, volumes)| Some((on.try_as_machine_ref()?.name(), volumes))).flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume)));
        grouped(implicit.chain(selected).map(|(on, volume)| (on, [volume.name()])))
    }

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
            let shares = held.filter(|_| has_left).into_iter().flat_map(Instance::shares).map(|(_, owner)| owner.clone());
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
        let undeclared = chain!(undeclared, placed.filter(|named| data.contains(named)), storage, copies).filter(|address| !lost_with.contains(address));
        let is_default = |address: &Address| state.outputs::<NetworkPart>(address).is_some_and(|supplied| supplied.details.default);
        let (defaults, undeclared): (BTreeSet<_>, BTreeSet<_>) = undeclared.partition(is_default);

        let judged = undeclared.into_iter().map(|target| (target.clone(), self.refusal(&target).map_or(Ok(()), |reason| Err(Settlement::Kept(reason)))));
        let reading = each(self.unneeded(judged.collect(), &defaults), self.operator.run.parallel, async |(target, judged)| {
            let effect = match judged {
                Ok(()) => DeploymentError::contained(self.effect(hosts, &target).await)?.map_err(Settlement::from),
                Err(kept) => Err(kept),
            };
            Ok::<_, DeploymentError>((target, effect))
        });
        let (mut effects, mut outcomes) = split(self.unneeded(reading.await.into_iter().collect::<Result<_, _>>()?, &defaults));
        let defaults = defaults.into_iter().filter(|subnet| !effects.keys().any(|network| network.contains(subnet)));
        outcomes.extend(defaults.map(|subnet| Outcome::kept(subnet, Reason::Stated("the default subnet belongs to its network".to_owned()))));

        let answer = |address: &Address| outcomes.iter().find(|outcome| outcome.target.resource() == Some(address)).map(|outcome| &outcome.settlement);
        let unretained = || Reason::Unretained(outcomes.iter().filter_map(|outcome| outcome.target.resource()).cloned().collect());
        let unanswered = data.iter().filter_map(|address| match answer(address) {
            Some(Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))) => None,
            Some(Settlement::Kept(reason)) => Some(DeploymentError::from(reason.clone()).at(address.clone())),
            _ if effects.contains_key(address) || covered.contains(address) || lost_with.contains(address) => None,
            _ => Some(DeploymentError::from(unretained()).at(address.clone())),
        });
        DeploymentError::all(unanswered)?;
        effects.extend(lost.iter().map(|(cluster, held)| (cluster.clone(), Effect::Forgotten(Forgotten::Cluster(held.clone())))));
        Ok((effects, outcomes))
    }

    fn unneeded<T>(&self, mut judged: BTreeMap<Address, Result<T, Settlement>>, beside: &BTreeSet<Address>) -> BTreeMap<Address, Result<T, Settlement>> {
        let leaving = judged.iter().filter(|(_, judged)| judged.is_ok()).map(|(target, _)| target);
        let gone = chain!(leaving.clone(), beside, self.retiring.keys()).cloned().collect();
        let needed = leaving.filter_map(|target| Some((target.clone(), Err(Settlement::Kept(Reason::NeededBy(self.consumer(target, &gone)?)))))).collect::<Vec<_>>();
        if needed.is_empty() {
            return judged;
        }
        judged.extend(needed);
        self.unneeded(judged, beside)
    }

    fn consumer(&self, target: &Address, leaving: &BTreeSet<Address>) -> Option<Address> {
        let is_outlived = matches!(target.kind(), Kind::Volume | Kind::Cluster);
        let is_kept = |user: &Address| self.declares(user) || self.protection(user).is_some() || user.parent().is_some_and(|parent| parent.kind() == Kind::Instance && self.declares(&parent));
        self.state.consumers(target, leaving).find(|user| !is_outlived || is_kept(user)).filter(|_| !self.is_abandoned(target))
    }

    fn refusal(&self, target: &Address) -> Option<Reason> {
        let state = self.state;
        if let Some((_, name, on)) = state.service_copies().find(|(copy, ..)| copy == target) {
            let whole = state.services.address(name).child(Segment::Runtime);
            return state.writes_on(name, Some(on)).then_some(Reason::Writes(whole));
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
        let found = match &server {
            Some(server) => server.describe(target, hosts.machines).await?,
            None => Box::pin(self.look(target)).await?,
        };
        let asking = (server.is_none() && (is_named || !is_data) && found != Effect::Object(None)).then(|| Box::pin(self.unnamed(target)));
        let unnamed = match DeploymentError::contained(OptionFuture::from(asking).await.transpose())? {
            Err(error) if is_data => Some(format!("nobody can tell what else it holds: {error}")),
            answered => answered?.flatten(),
        };
        unnamed.map_or(Ok(()), |reason| Err(DeploymentError::from(Reason::Unnamed(reason))))?;
        match found {
            Effect::Object(Some(object)) if is_data && !is_named => Err(Reason::Stated(format!("it holds data ({object}). Name `{target}` to delete it")).into()),
            Effect::Forgotten(Forgotten::Machine(machine)) if !is_named => Err(Reason::Stated(format!("its data was on {machine}, which left the definition. Name `{target}` to forget it")).into()),
            effect => Ok(effect),
        }
    }
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Name, Runtime>,
    pub(super) removals: BTreeMap<Target, Effect>,
    pub(super) outcomes: Vec<Outcome>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        [Segment::Zone(_)] => dns::declared(named).contains_key(address),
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

pub(super) fn split<T: Into<Target> + Ord>(judged: impl IntoIterator<Item = (T, Result<Effect, impl Into<Settlement>>)>) -> (BTreeMap<T, Effect>, Vec<Outcome>) {
    judged.into_iter().partition_map(|(target, judged)| match judged {
        Ok(effect) => Either::Left((target, effect)),
        Err(settlement) => Either::Right(Outcome { target: target.into(), settlement: settlement.into() }),
    })
}

impl RemovalSelection {
    pub(super) const fn data(&self) -> Option<&BTreeSet<Address>> { if let Self::Obsolete { delete } = self { Some(delete) } else { None } }
    pub(super) const fn is_whole(&self) -> bool { self.data().is_none() }

    pub(super) fn filter_map(self, named: impl Fn(Address) -> Option<Address>) -> Self {
        match self {
            Self::Obsolete { delete } => Self::Obsolete { delete: delete.into_iter().filter_map(named).collect() },
            Self::Workloads => Self::Workloads,
        }
    }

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
