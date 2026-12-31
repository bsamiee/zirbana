use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use zirbana::machine::{Machine, Retirement};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana::{daemon::HostDuty, environment::Environment, errors::grouped, names::Name};
use zirbana_placement::placement::Intent;
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use super::hosts::{Departure, Opened};
use super::report::{Effect, Forgotten, Outcome, Reason, Removals, ServerRemoval, Settlement, Target};
use super::services::holds_data;
use super::volumes::Hosts;
use super::workloads::Runtime;
use super::{RemovalError, Selection, objects};
use crate::DeploymentError;
use crate::changes::Protections;
use crate::continuity::recovery::{Retention, retaining};
use crate::definition::target;
use crate::grants::{borrowers, yielding_borrowers};
use crate::host::each;
use crate::network::ingress::{declares, dns, edge};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::release::Contents;
use crate::state::work::filesystems::{DiskExport, FilesystemMount};
use crate::state::work::networks::NetworkPart;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::Attachment;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Inputs<'run> {
    pub(super) operator: &'run Operator<'run>,
    pub(super) recorded: Environment,
    pub(super) placed: Option<Intent>,
    pub(super) departing: BTreeMap<Name, Departure>,
    pub(super) retiring: BTreeMap<Address, &'run Retirement>,
    pub(super) kept: StayingPrograms,
    pub(super) yielding: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    published: BTreeMap<Address, Address>,
    borrowers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    retained: BTreeMap<Address, Retention>,
    stated: Protections,
    pub(super) state: Snapshot,
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(super) struct Survey<'run> {
    #[deref]
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) state: &'run Snapshot,
    pub(super) selection: &'run Selection,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Name, Runtime>,
    pub(super) removals: Removals,
    pub(super) outcomes: Vec<Outcome>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Inputs<'run> {
    pub(super) async fn read(operator: &'run Operator<'run>, selection: &Selection) -> Result<Self, DeploymentError> {
        let (document, named) = (operator.document, operator.environment);
        selection.require_open(named)?;
        let state = operator.state().await?;
        let is_empty = named.machines.is_empty() && named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty();
        let placed = (!selection.is_whole() && !is_empty).then(|| target::placement(document, named, &state.native())).transpose()?;
        let recorded = state.declared.as_deref().cloned().unwrap_or_else(|| Environment { id: named.id.clone(), .. });
        let unapplied = named.clusters.iter().filter(|cluster| recorded.clusters.iter().all(|known| known.id != cluster.id)).cloned().collect::<Vec<_>>();
        let recorded = Environment { clusters: [recorded.clusters.clone(), unapplied].concat(), ..recorded };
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
            published: BTreeMap::new(),
            borrowers: borrowers(&lent),
            retained: retaining(&state),
            stated: Protections::from(operator.view),
            state,
        };
        let departing = Survey { inputs: &inputs, state: &inputs.state, selection }.departures()?;
        let kept = inputs.state.staying(&inputs.borrowers, |owner| !inputs.declares(owner));
        let published = published(&inputs.state, &inputs.recorded, &kept);
        Ok(Self { departing, kept, published, ..inputs })
    }

    pub(super) fn as_recorded(&self) -> Operator<'_> { self.operator.with_environment(&self.recorded) }

    // --- [DEFINITION]

    pub(super) fn declares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Volume(name)] => self.operator.environment.volumes.iter().any(|volume| volume.id.name() == name),
            _ => self.placed.as_ref().is_some_and(|placed| declares(placed, address)),
        }
    }

    pub(super) fn serving(&self) -> Option<Reason> { self.used(self.published.values().next()?) }

    fn used(&self, owner: &Address) -> Option<Reason> {
        let (object, users) = self.borrowers.get_key_value(self.kept.programs.get(owner)?.first()?)?;
        Some(Reason::Granted { object: Box::new(object.clone()), users: users.clone() })
    }

    // --- [MACHINES]

    pub(super) fn empties(&self, machine: &Name) -> bool { self.departing.get(machine) == Some(&Departure::Emptied) }

    pub(super) fn forgets(&self, machine: &Name) -> bool { self.departing.get(machine) == Some(&Departure::Forgotten) }

    pub(super) fn has_left(&self, machine: &Name) -> bool { !self.empties(machine) && self.operator.environment.machines.iter().all(|declared| declared.id.name() != machine) }

    pub(super) fn emptied_machines(&self) -> impl Iterator<Item = &Machine> { self.recorded.machines.iter().filter(|machine| self.empties(machine.id.name())) }

    pub(super) fn leaving(&self) -> BTreeSet<Name> { self.departing.keys().chain(self.retiring.values().map(|request| request.machine.name())).cloned().collect() }

    // --- [NAMES]

    pub(super) fn retires_order(&self, state: &Snapshot, owner: &Address) -> bool { self.retiring.contains_key(owner) && state.lone_order(owner).is_some() }

    pub(super) fn selected(&self, selection: Selection) -> Selection {
        let named = |address: Address| match address.order() {
            Some((owner, _)) => (!self.retires_order(&self.state, &owner)).then_some(address),
            None if self.retires_order(&self.state, &address) => Some(address),
            None => Some(objects::order_at(&self.state, &address).unwrap_or(address)),
        };
        match selection {
            Selection::Obsolete { data } => Selection::Obsolete { data: data.into_iter().filter_map(named).collect() },
            Selection::Workloads => Selection::Workloads,
        }
    }
}

impl Selection {
    fn require_open(&self, named: &Environment) -> Result<(), RemovalError> {
        let Environment { machines, clusters, retire_machines, routes, daemons, .. } = named;
        match self {
            Self::Workloads if !retire_machines.is_empty() => {
                let listed = retire_machines.iter().map(|request| &request.machine).format(", ");
                Err(RemovalError::refused(format!("`--workloads` keeps every server, and `retireMachines` lists {listed}. Run `destroy` without it first")))
            }
            Self::Obsolete { .. } if machines.is_empty() && clusters.is_empty() && !(routes.is_empty() && daemons.is_empty()) => {
                let left = routes.iter().map(|route| format!("a route to {}", route.target)).chain(daemons.iter().map(|daemon| daemon.id.to_string())).join(", ");
                Err(RemovalError::refused(format!("the environment declares no machine or cluster and still declares {left}. Remove them from the definition first")))
            }
            Self::Obsolete { .. } | Self::Workloads => Ok(()),
        }
    }
}

fn published(state: &Snapshot, recorded: &Environment, kept: &StayingPrograms) -> BTreeMap<Address, Address> {
    let released = kept.programs.keys().filter_map(|owner| state.work_of::<Contents>(&owner.child(Segment::Release))).flat_map(|contents| &contents.routes);
    let routes = released.chain(&recorded.routes).filter(|route| route.visibility == Visibility::Public).filter_map(|route| {
        let owner = Address::from(route.target.declared()?.root().clone());
        let hostname = recorded.hostname(route).ok()??;
        kept.programs.contains_key(&owner).then(|| (Segment::Route(hostname).into(), owner))
    });
    routes.collect()
}

// --- [DISCOVERY]

impl Survey<'_> {
    pub(super) async fn discover(&self) -> Result<Discovery, DeploymentError> {
        let reached = async {
            let (machines, unread) = self.reach().await;
            let opened = self.open_emptied(&machines, unread.iter().any(Outcome::blocks_retirement)).await;
            (machines, unread, opened)
        };
        let ((machines, unread, Opened { services, runtimes, settled }), retired, ordered, (programs, running)) = tokio::join!(reached, self.retired(), Box::pin(self.orders()), self.programs());
        let machines = machines.into_iter().chain(runtimes).collect::<BTreeMap<_, _>>();
        let left = objects::without(self.state, ordered.iter().filter(|(_, order)| order.is_ok()).map(|(address, _)| address));
        let survey = Survey { state: &left, ..*self };
        let (docker, kept) = survey.workloads(&machines, unread.iter().any(Outcome::blocks_retirement));
        let lost = survey.lost(&running);
        let running = running.into_iter().filter(|outcome| !outcome.target.resource().is_some_and(|address| lost.contains_key(address))).collect::<Vec<_>>();
        let absent = retired.iter().filter(|(_, judged)| matches!(judged, Ok(Effect::Server(ServerRemoval { allocation: None, .. })))).filter_map(|(address, _)| address.on_machine().0);
        let absent = absent.chain(self.departing.keys().filter(|machine| self.forgets(machine))).cloned().collect();
        let hosts = Hosts { machines: &machines, absent: &absent, docker: &docker, programs: &programs };
        let (withdrawn, objects, namespaces) = tokio::join!(survey.withdrawn(), Box::pin(survey.objects(hosts, &lost)), survey.namespaces(&running));
        let (objects, retained) = objects?;
        let gone = self
            .selection
            .data()
            .into_iter()
            .flatten()
            .filter(|address| objects::was_removed(self.state, address))
            .map(|address| Outcome { target: address.clone().into(), settlement: Settlement::Absent });
        let (found, failed) = split(chain!(withdrawn, retired, settled, ordered, namespaces));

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
            Selection::Obsolete { .. } => Vec::new(),
            Selection::Workloads if outcomes.iter().any(Outcome::blocks_retirement) => vec![Segment::Daemons],
            Selection::Workloads => vec![Segment::Daemons, HostDuty::Backup.into()],
        };
        let supervised = machines.keys().cartesian_product(units).map(|(machine, unit)| (Address::from(StepKind::Machine(machine)).child(unit), Effect::Units));
        let (emptying, standing) = split(survey.emptying(&services, &machines, &docker, &outcomes, &emptied).await);
        let outcomes = chain!(outcomes, standing, survey.allocations(&machines, &emptied)).collect::<Vec<_>>();

        let staying = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Kept(_) | Settlement::Unavailable(_)));
        let staying = staying.filter_map(|outcome| outcome.target.resource()).collect::<BTreeSet<_>>();
        let (crossed, resources): (Vec<_>, BTreeMap<_, _>) =
            chain!(found, supervised, objects, emptying).partition_map(|(address, effect)| match self.crossed(&address, |machine| staying.contains(&Address::from(machine))) {
                Some(reason) => Either::Left(Outcome::kept(address, reason)),
                None => Either::Right((address, effect)),
            });
        let removals = Removals { docker, programs, resources };
        Ok(Discovery { machines, removals, outcomes: chain!(outcomes, crossed, survey.archived()).collect() })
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
        let state = self.state;
        let release = match address.segments() {
            [app @ Segment::App(_), Segment::Process(_), ..] => Some(Address::from(app.clone()).child(Segment::Release)),
            _ => None,
        };
        let servers = state.services.instances.iter().filter(|(name, held)| held.address(name).contains(address));
        let shares = servers.flat_map(|(_, held)| &held.ownership).flat_map(|held| held.shares.values());
        let home = state.services.home(address).map(|(name, _)| state.services.address(name));
        let disposed = iter::once(address).chain(shares).chain(&home).collect::<Vec<_>>();
        let hosted = state.volumes.named_at(address).into_iter().flat_map(|(_, recorded)| state.services.occupants(&recorded.volume)).collect::<BTreeSet<_>>();
        let is_disposed = |held: &&Address| disposed.iter().copied().chain(&hosted).any(|part| held.contains(part) || part.contains(held));
        let on_machine = |object: &Address| match address.segments() {
            [Segment::Machine(name)] => state.services.home(object).and_then(|(server, _)| state.writer(server).ok()?.machine).map(Id::name) == Some(name),
            _ => false,
        };
        let attached = state.outputs::<Attachment>(&address.child(Segment::Attachment)).filter(|_| address.kind() == Kind::Address).map(|attached| Address::from(&attached.machine));
        let granted = self.borrowers.iter().find(|(object, _)| is_disposed(object) || on_machine(object) || attached.as_ref() == Some(*object));
        let needed = || self.kept.programs.keys().find(is_disposed).or_else(|| self.published.get(address)).and_then(|owner| self.used(owner));
        let granted = granted.map(|(object, users)| Reason::Granted { object: Box::new(object.clone()), users: users.clone() });
        if let Some(reason) = granted.or_else(needed) {
            return Some(reason);
        }
        let is_lifted = |held: &Address| self.stated.of(held) == Some(false) && self.is_abandoned(held);
        let mounted_protection = state.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).filter(is_disposed);
        let recorded = state.protections(release.as_ref().unwrap_or(address)).chain(mounted_protection).find(|held| !is_lifted(held));
        let protected = recorded.or_else(|| self.stated.protected().find(is_disposed)).map(|held| Reason::Protected(held.clone()));
        protected.or_else(|| self.retained.iter().find(|(held, _)| is_disposed(held)).map(|(held, retention)| Reason::Restoring(Box::new(held.clone()), *retention)))
    }
}

pub(super) fn split(judged: impl IntoIterator<Item = (Address, Result<Effect, DeploymentError>)>) -> (BTreeMap<Address, Effect>, Vec<Outcome>) {
    judged.into_iter().partition_map(|(address, judged)| match judged {
        Ok(effect) => Either::Left((address, effect)),
        Err(error) => Either::Right(Outcome { target: address.into(), settlement: error.into() }),
    })
}

// --- [RESOURCES]

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let stays = |address: &Address| holds_data(state, address) || state.record(address).is_some_and(Record::is_protected);
    let network = |name: &Name| named.networks.iter().find(|network| network.id.name() == name && network.provider.is_some());
    let subnet = |name: &Name, cidr| network(name).and_then(|network| network.subnets.iter().find(|held| held.cidr == cidr));
    let is_current = |address: &Address| match address.segments() {
        [Segment::Network(name)] => network(name).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr)] => subnet(name, *cidr).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => subnet(name, *cidr).is_some_and(|held| held.nat.is_some()),
        [Segment::Network(left), Segment::Peering(right)] => network(left).zip(network(right)).is_some_and(|(first, second)| first.peers.contains(&second.id) || second.peers.contains(&first.id)),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => named.assets().any(|asset| asset.address() == *address),
        [Segment::SharedFilesystem(name)] | [Segment::SharedFilesystem(name), Segment::Subnet(_)] =>
            state.outputs::<DiskExport>(address).is_some() || named.shared_filesystems.iter().any(|filesystem| filesystem.id.name() == name),
        [Segment::Zone(_)] => dns::declared(named).any(|(zone, ..)| zone == *address),
        [Segment::Services, Segment::Backup, ..] => named.backup.as_ref().is_some_and(|policy| policy.branches.is_some()),
        [Segment::Cluster(name)] => named.clusters.iter().any(|cluster| cluster.id.name() == name),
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
        let Some(selected) = self.selection.data() else { return Ok(Default::default()) };
        let is_forgotten = |address: &Address| matches!(address.segments(), [Segment::Machine(machine)] if self.forgets(machine));
        let data = &selected.iter().filter(|address| address.order().is_none() && !is_forgotten(address)).cloned().collect::<BTreeSet<_>>();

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
        let is_left = |name: &Name, on: &Name| (self.has_left(on) || !self.declares(&state.services.address(name))) && !writes(state, name, on);
        let copies = state.service_copies().filter(|(copy, name, on)| data.contains(copy) || is_left(name, on)).map(|(copy, ..)| copy);
        let lost_with = lost.iter().flat_map(|(cluster, held)| held.iter().chain([cluster])).cloned().collect::<BTreeSet<_>>();
        let undeclared = chain!(undeclared, placed.filter(|named| data.contains(named)), storage, copies).filter(|address| !lost_with.contains(address)).collect::<BTreeSet<_>>();
        let is_default = |address: &&Address| state.outputs::<NetworkPart>(address).is_some_and(|supplied| supplied.details.default);
        let defaults = undeclared.iter().filter(is_default).cloned().collect::<BTreeSet<_>>();

        let (open, settled): (BTreeSet<_>, Vec<_>) = (&undeclared - &defaults).into_iter().partition_map(|target| match self.refusal(&target) {
            Some(reason) => Either::Right(Outcome::kept(target, reason)),
            None => Either::Left(target),
        });
        let (asked, needed) = self.free(open, &defaults);
        let reading = each(asked, self.operator.run.parallel, async |target| {
            let effect = DeploymentError::contained(self.effect(hosts, &target).await)?;
            Ok::<_, DeploymentError>((target, effect))
        });
        let (effects, refused) = split(reading.await.into_iter().collect::<Result<Vec<_>, _>>()?);
        let (leaving, stranded) = self.free(effects.keys().cloned().collect(), &defaults);
        let gone = chain!(&leaving, &defaults, self.retiring.keys()).cloned().collect::<BTreeSet<_>>();
        let refused = refused.into_iter().map(|outcome| {
            let others = outcome.target.resource().and_then(|target| state.consumers(target, &(&gone | &BTreeSet::from([target.clone()]))).next());
            match others {
                Some(consumer) => Outcome { settlement: Settlement::Kept(needed_by(&consumer)), ..outcome },
                None => outcome,
            }
        });
        let retained = defaults.into_iter().filter(|subnet| !leaving.iter().any(|target| target.contains(subnet)));
        let retained = retained.map(|subnet| Outcome::kept(subnet, Reason::Stated("the default subnet belongs to its network".to_owned())));
        let absent = state.records.iter().filter(|(address, record)| record.removed().is_some() && data.contains(*address));
        let absent = absent.map(|(address, _)| Outcome { target: address.clone().into(), settlement: Settlement::Absent });
        let outcomes = chain!(settled, needed, refused, stranded, retained, absent).collect::<Vec<_>>();
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Absent | Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))));
        let answered = chain!(answered.filter_map(|outcome| outcome.target.resource()), &leaving, &covered, &lost_with).cloned().collect::<BTreeSet<_>>();
        let unknown = data.difference(&answered).collect::<Vec<_>>();
        unknown.is_empty().ok_or_else(|| {
            let (chosen, others): (Vec<_>, Vec<_>) = outcomes.iter().partition(|outcome| outcome.target.resource().is_some_and(|address| unknown.contains(&address)));
            let reasons = chosen.into_iter().format_with("", |outcome, out| out(&format_args!(". It {outcome}")));
            let stored = others.into_iter().map(|outcome| &outcome.target).format(", ");
            DeploymentError::Destination { name: unknown.iter().join(", "), reason: format!("only retained data can be selected for deletion{reasons}. Retained resources include {stored}") }
        })?;
        let forgotten = lost.iter().map(|(cluster, held)| (cluster.clone(), Effect::Forgotten(Forgotten::Cluster(held.clone()))));
        Ok((effects.into_iter().filter(|(target, _)| leaving.contains(target)).chain(forgotten).collect(), outcomes))
    }

    fn free(&self, targets: BTreeSet<Address>, beside: &BTreeSet<Address>) -> (BTreeSet<Address>, Vec<Outcome>) {
        let leaving = targets.iter().chain(beside).cloned().chain(self.retiring.keys().cloned()).collect::<BTreeSet<_>>();
        let needed = |target: &Address| {
            let mut users = self.state.consumers(target, &leaving);
            match target.kind() {
                Kind::Volume | Kind::Cluster =>
                    users.find(|user| self.declares(user) || self.protection(user).is_some() || user.parent().is_some_and(|parent| parent.kind() == Kind::Instance && self.declares(&parent))),
                _ => users.next(),
            }
        };
        let (free, needed): (BTreeSet<_>, Vec<_>) = targets.into_iter().partition_map(|target| match needed(&target) {
            Some(consumer) if !self.is_abandoned(&target) => Either::Right(Outcome::kept(target, needed_by(&consumer))),
            Some(_) | None => Either::Left(target),
        });
        match needed.as_slice() {
            [] => (free, needed),
            [_, ..] => {
                let (free, further) = self.free(free, beside);
                (free, iter::chain(needed, further).collect())
            }
        }
    }

    pub(super) fn is_chosen(&self, target: &Address) -> bool { self.selection.data().is_some_and(|data| data.contains(target)) }

    fn refusal(&self, target: &Address) -> Option<Reason> {
        let state = self.state;
        if let Some((_, name, on)) = state.service_copies().find(|(copy, ..)| copy == target) {
            let whole = state.services.address(name).child(Segment::Runtime);
            return writes(state, name, on).then(|| Reason::Stated(format!("it writes. Let another server take over first, or name `{whole}` to delete the instance")));
        }
        let is_confirmed =
            target.kind() == Kind::Cluster || self.server(target).is_some() || state.record(target).is_some_and(|record| record.current.is_some()) || state.volumes.selected(target).next().is_some();
        let mounting = state.records.iter().filter(|(_, record)| record.outputs_of::<FilesystemMount>().is_some()).filter_map(|(address, _)| match (address.segments(), target.segments()) {
            ([filesystem, machine @ Segment::Machine(_)], [removed @ Segment::SharedFilesystem(_), ..]) if filesystem == removed => Some(Address::from(machine.clone()).to_string()),
            _ => None,
        });
        let mounting = mounting.collect::<BTreeSet<_>>();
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
            let Some(server) = &server else { return Box::pin(self.look(target)).await };
            if let Some(name) = server.unread(hosts.machines) {
                let machine = Address::from(StepKind::Machine(name));
                let next = format!("Run `destroy` once it answers, or forget both with `--delete {target} --delete {machine}`");
                return Err(Reason::Unnamed(format!("{machine} left the definition and was not read. {next}")).into());
            }
            match server.left_behind(target) {
                copies if copies.is_empty() => server.describe(target, hosts.machines).await,
                copies => {
                    let copies = copies.iter().format_with(" and ", |copy, out| out(&format_args!("`{copy}`"))).to_string();
                    Err(Reason::Unnamed(format!("a copy of its data would stay on another machine. Name {copies} with `--delete` too")).into())
                }
            }
        };
        let (unnamed, found) = tokio::join!(OptionFuture::from(asking), looking);
        let unnamed = match DeploymentError::contained(unnamed.transpose())? {
            Err(error) if is_data => Some(format!("nobody can tell what else it holds: {}", Report::new(error))),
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

fn writes(state: &Snapshot, instance: &Name, machine: &Name) -> bool { state.writer(instance).is_ok_and(|server| server.machine.map(Id::name) == Some(machine)) }

pub(super) fn needed_by(consumer: &Address) -> Reason { Reason::Stated(format!("{consumer} needs it")) }
