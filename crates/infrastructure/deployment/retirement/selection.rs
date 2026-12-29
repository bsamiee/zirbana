use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use zirbana::reference::{Address, EnvironmentAddress, Kind, Segment};
use zirbana::{daemon::BACKUP, environment::Environment, errors::grouped, literal, machine::Machine, names::Name, project::Document};
use zirbana_placement::placement::Intent;
use zirbana_provisioning::record::Record;

use super::hosts::Departure;
use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::services::holds_data;
use super::volumes::Hosts;
use super::workloads::Runtime;
use super::{RemovalError, Selection, objects};
use crate::DeploymentError;
use crate::changes::{self, Protections};
use crate::continuity::recovery::former::{Retention, retaining};
use crate::grants::{Consumer, Grants};
use crate::host::{Host, Run};
use crate::network::ingress::{dns, edge};
use crate::operator::Operator;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Inputs<'definition> {
    pub(super) named: &'definition Environment,
    pub(super) operator: Operator<'definition>,
    pub(super) recorded: Environment,
    pub(super) placed: Option<Intent>,
    pub(super) state: Snapshot,
    pub(super) former: BTreeSet<Name>,
    pub(super) forgotten: BTreeSet<Name>,
    borrowers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    retained: BTreeMap<Address, Retention>,
    stated: Protections,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Name, Runtime>,
    pub(super) actions: Vec<(Target, Effect)>,
    pub(super) outcomes: Vec<Outcome>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn borrowers(grants: &Grants) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    grants
        .consumers()
        .into_iter()
        .filter_map(|(object, consumers)| {
            let users = consumers.into_iter().filter(Consumer::holds).map(|consumer| consumer.environment).collect::<BTreeSet<_>>();
            (!users.is_empty()).then_some((object, users))
        })
        .collect()
}

impl<'definition> Inputs<'definition> {
    pub(super) async fn read(run: &Run, document: &'definition Document, environment: &Name, host: &'definition Host, selection: &Selection) -> Result<Self, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        selectable(named, selection)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let state = run.bounded(async || operator.state().await).await?;
        let is_empty = named.machines.is_empty() && named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty();
        let is_placed = matches!(selection, Selection::Obsolete { .. }) && !is_empty;
        let placed = is_placed.then(|| crate::definition::target::placement(document, named, &state.native())).transpose()?;
        let recorded = state.declared.as_deref().cloned().unwrap_or_else(|| Environment { id: named.id.clone(), .. });
        let stated = Protections::stated(document, Some(named));
        let retained = retaining(&state)?;
        let grants = run.bounded(async || Grants::observe(&operator, &state).await).await?;
        let inputs = Self { named, operator, recorded, placed, state, former: BTreeSet::new(), forgotten: BTreeSet::new(), borrowers: borrowers(&grants), retained, stated };
        let (forgotten, former) = match selection {
            Selection::Obsolete { data } => inputs.departed(data)?,
            Selection::Workloads => Default::default(),
        };
        Ok(Self { former, forgotten, ..inputs })
    }

    // --- [DEFINITION]

    pub(super) fn declares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Volume(name)] => self.named.volumes.iter().any(|volume| volume.id.name() == name),
            _ => self.placed.as_ref().is_some_and(|placed| crate::network::ingress::declares(placed, address)),
        }
    }

    pub(super) fn protection(&self, state: &Snapshot, address: &Address) -> Option<Reason> {
        let release = match address.segments() {
            [app @ Segment::App(_), Segment::Process(_), ..] => Some(Address::from(app.clone()).child(Segment::Release)),
            _ => None,
        };
        let servers = state.services.instances.iter().filter(|(name, held)| held.address(name).contains(address));
        let shares = servers.flat_map(|(_, held)| &held.ownership).flat_map(|held| held.shares.values());
        let home = state.services.home(address).map(|(name, _)| state.services.address(name));
        let disposed = iter::once(address).chain(shares).chain(&home).collect::<Vec<_>>();
        let mounted = (address.kind() == Kind::Volume).then(|| state.volumes.of(address).next()).flatten().map(|(_, held)| &held.volume);
        let hosted = mounted.into_iter().flat_map(|volume| state.services.occupants(volume)).collect::<BTreeSet<_>>();
        let is_disposed = |held: &&Address| disposed.iter().copied().chain(&hosted).any(|part| held.contains(part) || part.contains(held));
        let on_machine = |object: &Address| match address.segments() {
            [Segment::Machine(name)] => state.services.home(object).and_then(|(server, _)| state.home(server)) == Some(name),
            _ => false,
        };
        let granted = self.borrowers.iter().find(|(object, _)| is_disposed(object) || on_machine(object));
        if let Some((object, users)) = granted {
            return Some(Reason::Granted { object: Box::new(object.clone()), users: users.clone() });
        }
        let is_lifted = |held: &Address| self.stated.of(held) == Some(false) && self.is_abandoned(state, held);
        let mounted_protection = state.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).filter(is_disposed);
        let recorded = state.protections(release.as_ref().unwrap_or(address)).chain(mounted_protection).find(|held| !is_lifted(held));
        let protected = recorded.or_else(|| self.stated.protected().find(is_disposed)).map(|held| Reason::Protected(held.clone()));
        protected.or_else(|| self.retained.iter().find(|(held, _)| is_disposed(held)).map(|(held, retention)| Reason::Restoring(Box::new(held.clone()), *retention)))
    }

    pub(super) fn has_left(&self, machine: &Name) -> bool { !self.former.contains(machine) && self.named.machines.iter().all(|declared| declared.id.name() != machine) }

    pub(super) fn machines(&self) -> impl Iterator<Item = &Machine> { self.named.machines.iter().chain(self.departing()) }

    pub(super) fn departing(&self) -> impl Iterator<Item = &Machine> { self.recorded.machines.iter().filter(|machine| self.former.contains(machine.id.name())) }

    pub(super) fn retiring(&self) -> BTreeSet<Address> { self.named.retire_machines.iter().map(|request| Address::from(&request.machine)).collect() }

    // --- [DISCOVERY]

    pub(super) async fn discover(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> Result<Discovery, DeploymentError> {
        let reached = async {
            let (machines, unread) = self.reach(state, selection, bound).await;
            let Departure { services, runtimes, settled } = self.depart(state, &machines, unread.iter().any(Outcome::blocks_retirement), bound).await;
            let machines = machines.into_iter().chain(runtimes).collect::<BTreeMap<_, _>>();
            (machines, unread, services, settled)
        };
        let ordered = async {
            match selection {
                Selection::Obsolete { data } => Box::pin(self.orders(state, data, bound)).await,
                Selection::Workloads => Vec::new(),
            }
        };
        let ((machines, unread, services, settled), retired, ordered) = tokio::join!(reached, self.retired(state, bound), ordered);
        let is_unread = unread.iter().any(Outcome::blocks_retirement);
        let (workloads, kept) = self.workloads(state, selection, &machines, is_unread)?;
        let objects = async {
            let Selection::Obsolete { data } = selection else { return Ok(Default::default()) };
            let forgotten = self.forgotten.iter().map(|name| changes::machine_address(name, None).to_string()).collect::<BTreeSet<_>>();
            let resources = (data - &forgotten).into_iter().filter(|text| !text.parse::<Address>().is_ok_and(|address| objects::key(&address).is_some())).collect();
            let absent = retired
                .iter()
                .filter_map(|retired| match retired {
                    Ok((Target::Resource(address), Effect::Machine(impact))) if impact.allocation.is_none() => address.root().try_as_machine_ref().cloned(),
                    _ => None,
                })
                .chain(self.forgotten.iter().cloned())
                .collect();
            let orders = ordered
                .iter()
                .filter_map(|result| match result {
                    Ok((Target::Resource(address), _)) => Some(address.clone()),
                    _ => None,
                })
                .collect();
            let hosts = Hosts { machines: &machines, absent: &absent, leaving: &workloads };
            Box::pin(self.objects(state, hosts, &resources, orders, bound)).await
        };
        let (withdrawn, objects) = tokio::join!(self.withdrawn(state, selection, (&machines, &unread), bound), objects);
        let (objects, retained) = objects?;
        let (found, failed): (Vec<_>, Vec<_>) = withdrawn.into_iter().chain(retired).chain(settled).chain(ordered).partition_result();
        let withdrawing = found
            .iter()
            .filter_map(|(target, _)| match target {
                Target::Resource(route) if route.kind() == Kind::Route => Some(route),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let routed = dns::routed_resources(state, |route| !withdrawing.contains(route))?;
        let (objects, pending): (Vec<_>, Vec<_>) = objects.into_iter().partition_map(|(target, effect)| match &target {
            Target::Resource(address) if routed.contains(address) => Either::Right(Outcome::kept(target, Reason::Unnamed("a route still awaits DNS withdrawal".to_owned()))),
            _ => Either::Left((target, effect)),
        });
        let workloads = workloads.into_iter().chain(objects).collect::<Vec<_>>();
        let emptied = self.emptied(state, &workloads);
        let kept = kept.into_iter().filter(|outcome| match &outcome.target {
            Target::Volume { machine, name } => emptied.get(machine.name()).is_none_or(|removed| !removed.contains(name.as_str())),
            _ => true,
        });
        let outcomes = unread.into_iter().chain(failed).chain(kept).chain(retained).chain(pending).collect::<Vec<_>>();
        let units = match selection {
            Selection::Obsolete { .. } => Vec::new(),
            Selection::Workloads if outcomes.iter().any(Outcome::blocks_retirement) => vec![Segment::Daemons],
            Selection::Workloads => vec![Segment::Daemons, Segment::Daemon(literal!(Name, BACKUP))],
        };
        let supervised = machines.keys().cartesian_product(units).map(|(machine, unit)| (Target::Resource(changes::machine_address(machine, Some(unit))), Effect::Units));
        let (emptying, standing): (Vec<_>, Vec<_>) = self.emptying(state, (&services, &machines), &workloads, &outcomes, &emptied).await.into_iter().partition_result();
        let outcomes = outcomes.into_iter().chain(standing).chain(self.allocations(state, &machines, &emptied)?).collect();
        let actions = found.into_iter().chain(supervised).chain(workloads).chain(emptying).collect();
        Ok(Discovery { machines, actions, outcomes })
    }

    fn emptied<'held>(&self, state: &'held Snapshot, actions: &'held [(Target, Effect)]) -> BTreeMap<&'held Name, BTreeSet<&'held str>> {
        let leaving = actions
            .iter()
            .filter_map(|(target, _)| match target {
                Target::Resource(address) => Some(address),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let servers = state.services.instances.iter().filter(|(name, held)| {
            let address = held.address(name);
            let is_kept = self.declares(&address) && state.home(name).is_none_or(|on| !self.has_left(on));
            held.volume.is_none() && !is_kept && (leaving.contains(&address.child(Segment::Runtime)) || held.is_shared() && held.owners().all(|owner| leaving.contains(owner)))
        });
        let implicit = servers.filter_map(|(name, _)| state.service_volume(name));
        let selected = actions.iter().flat_map(|(_, effect)| match effect {
            Effect::Storage { volumes, .. } => volumes.as_slice(),
            _ => &[],
        });
        grouped(implicit.chain(selected.map(|(point, held)| (point, held))).filter_map(|(point, held)| Some((point.replica.machine.as_ref()?, [held.volume.as_str()]))))
    }
}

fn selectable(named: &Environment, selection: &Selection) -> Result<(), RemovalError> {
    let Environment { machines, retire_machines, routes, daemons, .. } = named;
    match selection {
        Selection::Workloads if !retire_machines.is_empty() => {
            let listed = retire_machines.iter().map(|request| &request.machine).format(", ");
            Err(RemovalError::refused(format!("`--workloads` keeps every server, and `retireMachines` lists {listed}. Run `destroy` without it first")))
        }
        Selection::Obsolete { .. } if machines.is_empty() && !(routes.is_empty() && daemons.is_empty()) => {
            let left = routes.iter().map(|route| format!("a route to {}", route.target)).chain(daemons.iter().map(|daemon| daemon.id.to_string())).join(", ");
            Err(RemovalError::refused(format!("the environment declares no machine and still declares {left}. Remove them from the definition first")))
        }
        _ => Ok(()),
    }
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
        [Segment::Zone(_)] => dns::declared(named).any(|(zone, ..)| zone == *address),
        [Segment::Zone(_), Segment::Tunnel] => edge::tunnels(named).contains_key(address),
        [Segment::Machine(_), ..] | [Segment::App(_), Segment::Process(_)] => true,
        [Segment::Route(_)] => declares(address),
        [owner, Segment::Runtime | Segment::Release | Segment::Ingress] => !stays(address) || declares(&owner.clone().into()),
        _ => !stays(address) || declares(address),
    };
    state
        .records
        .iter()
        .filter(|(address, record)| address.kind() != Kind::Order && (record.current.is_some() || record.open().is_some()) && !is_current(address))
        .map(|(address, _)| address.clone())
        .collect()
}

impl Inputs<'_> {
    pub(super) async fn objects(
        &self,
        state: &Snapshot,
        hosts: Hosts<'_>,
        data: &BTreeSet<String>,
        orders: BTreeSet<Address>,
        bound: NonZero<usize>,
    ) -> Result<(Vec<(Target, Effect)>, Vec<Outcome>), DeploymentError> {
        let undeclared = undeclared(state, self.named, |address| self.declares(address)).into_iter().filter(|address| address.kind() != Kind::Route && !state.is_borrowed(address));
        let placed = state.stored().flat_map(|(name, on)| {
            let (address, held, has_left) = (state.services.address(name), state.services.instances.get(name), self.has_left(on));
            let shares = held.filter(|_| has_left).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.values().cloned());
            shares.chain((has_left || !self.declares(&address)).then(|| address.child(Segment::Runtime)))
        });
        let storage = data.iter().filter_map(|named| named.parse::<Address>().ok()).filter(|address| state.volumes.selected(address).next().is_some()).collect::<Vec<_>>();
        let covered = storage
            .iter()
            .filter(|target| {
                target.kind() == Kind::Replica
                    && storage.iter().any(|other| other.segments().len() < target.segments().len() && state.volumes.selected(target).all(|(point, _)| point.replica.selected(other)))
            })
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>();
        let storage = storage.into_iter().filter(|address| !covered.contains(&address.to_string()));
        let undeclared = undeclared.chain(placed.filter(|named| data.contains(&named.to_string()))).chain(storage).collect::<BTreeSet<_>>();
        let defaults = undeclared.iter().map(|address| Ok(state.is_default(address)?.then(|| address.clone()))).filter_map(Result::transpose);
        let defaults = defaults.collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let judged = (&undeclared - &defaults).into_iter().map(|target| {
            Ok(match self.refusal(state, &target, data.contains(&target.to_string()))? {
                Some(reason) => Either::Right(Outcome::kept(target, reason)),
                None => Either::Left(target),
            })
        });
        let (open, settled): (BTreeSet<_>, Vec<_>) = judged.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let beside = &defaults | &orders;
        let (asked, needed) = self.free(state, open, &beside);
        let reading = stream::iter(&asked).map(async |target| (target.clone(), self.effect(state, hosts, target, data, bound).await));
        let read = reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().map(|(target, effect)| {
            Ok(match DeploymentError::contained(effect)? {
                Ok(Ok(effect)) => Either::Left((target, effect)),
                Ok(Err(reason)) => Either::Right((target, Settlement::Kept(reason))),
                Err(error) => Either::Right((target, Settlement::unavailable(error))),
            })
        });
        let (effects, refused): (BTreeMap<_, _>, Vec<_>) = read.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let (leaving, stranded) = self.free(state, effects.keys().cloned().collect(), &beside);
        let gone = &(&leaving | &beside) | &self.retiring();
        let refused = refused.into_iter().map(|(target, settlement)| {
            let others = consumer(state, &target, &(&gone | &BTreeSet::from([target.clone()])));
            let settlement = others.map_or(settlement, |consumer| Settlement::Kept(needed_by(&consumer)));
            Outcome { target: Target::Resource(target), settlement }
        });
        let retained = defaults.into_iter().filter(|subnet| !leaving.iter().any(|target| target.contains(subnet)));
        let retained = retained.map(|subnet| Outcome::kept(subnet, Reason::Stated("the default subnet belongs to its network".to_owned())));
        let absent = state.records.iter().filter(|(address, record)| record.removed().is_some() && data.contains(&address.to_string()));
        let absent = absent.map(|(address, _)| Outcome { target: Target::Resource(address.clone()), settlement: Settlement::Absent });
        let outcomes = settled.into_iter().chain(needed).chain(refused).chain(stranded).chain(retained).chain(absent).collect::<Vec<_>>();
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Absent | Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))));
        let answered = answered.map(|outcome| outcome.target.to_string()).chain(leaving.iter().map(ToString::to_string)).chain(covered).collect::<BTreeSet<_>>();
        let unknown = data.difference(&answered).collect::<Vec<_>>();
        unknown.is_empty().ok_or_else(|| {
            let (chosen, others): (Vec<_>, Vec<_>) = outcomes.iter().partition(|outcome| unknown.contains(&&outcome.target.to_string()));
            let reasons = chosen.into_iter().format_with("", |outcome, out| out(&format_args!(". It {outcome}")));
            let stored = others.into_iter().map(|outcome| &outcome.target).format(", ");
            DeploymentError::Destination { name: unknown.iter().join(", "), reason: format!("only retained data can be selected for deletion{reasons}. Retained resources include {stored}") }
        })?;
        Ok((effects.into_iter().filter(|(target, _)| leaving.contains(target)).map(|(target, effect)| (Target::Resource(target), effect)).collect(), outcomes))
    }

    fn free(&self, state: &Snapshot, targets: BTreeSet<Address>, beside: &BTreeSet<Address>) -> (BTreeSet<Address>, Vec<Outcome>) {
        let leaving = targets.iter().chain(beside).cloned().chain(self.retiring()).collect::<BTreeSet<_>>();
        let needed = |target: &Address| {
            let mut users = consumers(state, target, &leaving);
            match target.kind() {
                Kind::Volume =>
                    users.find(|user| self.declares(user) || self.protection(state, user).is_some() || user.parent().is_some_and(|parent| parent.kind() == Kind::Instance && self.declares(&parent))),
                _ => users.next(),
            }
            .cloned()
        };
        let (free, needed): (BTreeSet<_>, Vec<_>) = targets.into_iter().partition_map(|target| match needed(&target) {
            None => Either::Left(target),
            Some(_) if self.is_abandoned(state, &target) => Either::Left(target),
            Some(consumer) => Either::Right(Outcome::kept(target, needed_by(&consumer))),
        });
        match needed.as_slice() {
            [] => (free, needed),
            _ => {
                let (free, further) = self.free(state, free, beside);
                (free, iter::chain(needed, further).collect())
            }
        }
    }

    fn refusal(&self, state: &Snapshot, target: &Address, is_named: bool) -> Result<Option<Reason>, DeploymentError> {
        let is_confirmed = self.server(state, target).is_some() || state.record(target).is_some_and(|record| record.current.is_some()) || state.volumes.selected(target).next().is_some();
        Ok(match self.protection(state, target) {
            Some(reason) => Some(reason),
            None if target.kind() == Kind::Volume && self.declares(target) && !self.is_abandoned(state, target) => Some(Reason::Declared),
            None if !is_confirmed => Some(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())),
            None if target.kind() != Kind::Disk && !is_named && state.is_adopted(target)? => Some(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))),
            None => None,
        })
    }

    async fn effect(&self, state: &Snapshot, hosts: Hosts<'_>, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let is_named = data.contains(&target.to_string());
        let volumes = state.volumes.selected(target).collect::<Vec<_>>();
        let [] = volumes.as_slice() else { return self.storage(state, target, is_named, &volumes, hosts).await };
        let server = self.server(state, target);
        let machines = hosts.machines;
        let is_data = server.is_some() || holds_data(state, target);
        let asking = (server.is_none() && (is_named || !is_data)).then(|| Box::pin(self.unnamed(state, target, data, bound)));
        let looking = async {
            match &server {
                Some(server) => match server.unread(machines) {
                    None => Ok(Ok(server.describe(target, data, machines).await?)),
                    Some(name) => {
                        let machine = changes::machine_address(name, None);
                        Ok(Err(Reason::Unnamed(format!("{machine} left the definition and was not read. Run `destroy` once it answers, or forget both with `--delete {target} --delete {machine}`"))))
                    }
                },
                None => Box::pin(self.look(state, target)).await.map(|found| found.map(Effect::Object)),
            }
        };
        let (unnamed, found) = tokio::join!(OptionFuture::from(asking), looking);
        let unnamed = match DeploymentError::contained(unnamed.transpose())? {
            Err(error) if is_data => Some(format!("nobody can tell what else it holds: {}", Report::new(error))),
            answered => answered?.flatten(),
        };
        match unnamed {
            Some(reason) => Ok(Err(Reason::Unnamed(reason))),
            None => Ok(match found? {
                Ok(Effect::Object(Some(object))) if is_data && !is_named => Err(Reason::Stated(format!("it holds data ({object}). Name `{target}` to delete it"))),
                Ok(Effect::Abandoned(machine)) if !is_named => Err(Reason::Stated(format!("its data was on {machine}, which left the definition. Name `{target}` to forget it"))),
                found => found,
            }),
        }
    }
}

// --- [CONSUMERS]

pub(crate) fn consumer(state: &Snapshot, removed: &Address, leaving: &BTreeSet<Address>) -> Option<Address> { consumers(state, removed, leaving).next().cloned() }

fn consumers<'state>(state: &'state Snapshot, removed: &Address, leaving: &BTreeSet<Address>) -> impl Iterator<Item = &'state Address> {
    let is_tracked = |address: &Address| {
        matches!(address.segments(), [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)] | [.., Segment::Gateway | Segment::Tunnel] | [Segment::Instance(_), Segment::Runtime])
    };
    let is_left = move |address: &Address| leaving.contains(address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
    let is_served = move |needed: &BTreeSet<Address>| matches!(removed.segments(), [Segment::Instance(_), Segment::Runtime]) && removed.parent().is_some_and(|server| needed.contains(&server));
    let volume = state.volumes.0.iter().filter_map(move |(point, held)| {
        let disk = Address::from(held.disk()?);
        (removed.contains(&disk) && !is_left(&point.replica.owner)).then_some(&point.replica.owner)
    });
    let staying = state.records.iter().filter_map(move |(address, record)| {
        let needs = |required: &BTreeSet<Address>| required.contains(removed) || is_served(required);
        let failed = record.abandoned.iter().any(|request| (needs(&request.dependencies) || needs(&request.references)) && !leaving.contains(&address.child(Segment::Order(request.id))));
        let active = !is_left(address)
            && !matches!(
                (address.segments(), removed.kind()),
                ([.., Segment::Attachment] | [Segment::Network(_), Segment::Ingress] | [Segment::Route(_)], _) | ([Segment::Disk(_), ..], Kind::Machine)
            )
            && record.current.iter().chain(record.open()).any(|request| needs(&request.dependencies) || needs(&request.references));
        (failed || active).then_some(address)
    });
    volume.chain(staying)
}

pub(super) fn needed_by(consumer: &Address) -> Reason { Reason::Stated(format!("{consumer} needs it")) }
