use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use zirbana::environment::Environment;
use zirbana::hosting::{ComputeTargets, ServiceKind};
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason, Wait};
use zirbana_provisioning::record::{Record, Request};

use super::disturbed;
use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::continuity::refused;
use crate::machines::hosts::Provision;
use crate::operator::Operator;
use crate::plan::Planner;
use crate::plan::graph::Planning;
use crate::plan::notes::Note;
use crate::releases::{Outcome, Unfinished};
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause};
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{MachineChange, MachineOperation};
use crate::state::work::machines::MachineOrder;
use crate::state::work::observed::Observed;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Planning<'_> {
    pub(crate) fn resizing(&self) -> impl Iterator<Item = (Address, ResourceObservation)> {
        self.environment.machines.iter().filter(|machine| self.is_resized_in_service(machine)).filter_map(|machine| {
            let address = Address::from(&machine.id);
            let (observation, alone) = (self.inventory.observations.get(&address)?.clone(), self.served_alone(machine));
            let interruption = if alone.is_empty() { Interruption::Connections } else { Interruption::Service };
            Some((address, ResourceObservation { effects: Some((interruption, DataEffect::Retained)), observed: Some(Observed::Serving { alone }), ..observation }))
        })
    }

    fn is_resized_in_service(&self, machine: &Machine) -> bool {
        let address = Address::from(&machine.id);
        let is_resized = self.inventory.machines.get(machine.id.name()).is_some_and(|seen| seen.provision == Some(Provision::Resize) && seen.host.is_some());
        let is_settled = self.state.record(&address).is_some_and(|record| record.current.is_some() && record.open().is_none());
        let is_serving = matches!(self.state.availability(machine), Availability::Active | Availability::Cordoned { cause: Cause::Resize, .. });
        let is_only_one = self.environment.machines.iter().all(|other| other.id == machine.id);
        self.review.restates() && is_resized && is_settled && is_serving && !is_only_one && self.state.work(&address.child(Segment::Runtime)).is_some()
    }

    fn served_alone(&self, machine: &Machine) -> BTreeSet<Address> {
        let Resources { containers, daemons, instances, volumes } = &self.placement.resources;
        let on = &machine.id;
        let has_others = self.environment.machines.iter().any(|other| other.id != *on && self.state.availability(other).accepts_work());
        let holds = |volume: &Id<{ Kind::Volume }>| {
            let mut held = volumes.iter().filter(|held| held.id == *volume).flat_map(|held| held.on.machines());
            held.any(|place| place == on)
        };
        let alone = Some(ComputeTargets::Machines(NEBTreeSet::new(on.clone().into())));
        let is_bound = |process: &Address| self.environment.place.iter().any(|rule| rule.on == alone && rule.workload.declared() == Some(process));
        let processes = self.placement.processes.iter().filter(|run| !run.trigger.is_task() && run.on.machines().eq([on]));
        let processes = processes.filter(|run| !has_others || run.mounts.values().any(holds) || is_bound(&(&run.process).into())).map(|run| Address::from(&run.process));
        let servers = instances.iter().filter(|instance| instance.category != ServiceKind::ReverseProxy && instance.hosting.machines().eq([on])).map(Instance::address);
        let containers = containers.iter().filter(|container| container.on == *on).map(|container| Address::from(&container.id));
        let daemons = daemons.iter().filter(|daemon| daemon.on == *on).map(|daemon| Address::from(&daemon.id));
        let filesystems = self.connectivity.served_disks().filter(|(_, disk)| disk.on == *on).map(|(filesystem, _)| Address::from(&filesystem.id));
        let routes = self.placement.routes.iter().filter(|_| self.state.is_only_entrance(on)).map(|routed| Address::from(Segment::Route(routed.hostname.clone())));
        processes.chain(servers).chain(containers).chain(daemons).chain(filesystems).chain(routes).collect()
    }
}

pub(crate) fn notes(named: &Environment, graph: &Graph<Infrastructure>) -> Vec<Note> {
    let serving = graph.changes().filter_map(|change| if let Some(Observed::Serving { alone }) = &change.observed { Some((&change.address, alone)) } else { None }).collect::<BTreeMap<_, _>>();
    let leaving = named.machines.iter().map(|machine| Address::from(&machine.id)).filter(|machine| serving.contains_key(machine)).collect_vec();
    let former = iter::once(None).chain(leaving.iter().cloned().map(Some));
    let notes = iter::zip(&leaving, former).filter_map(|(machine, follows)| Some(Note::ResizedMachine { machine: machine.clone(), follows, alone: BTreeSet::clone(serving.get(machine)?) }));
    notes.collect()
}

// --- [ORDER]

pub(crate) fn serving(graph: &Graph<Infrastructure>) -> BTreeSet<Address> {
    graph.changes().filter(|change| matches!(change.observed, Some(Observed::Serving { .. }))).map(|change| change.address.clone()).collect()
}

pub(crate) fn keeping(graph: &Graph<Infrastructure>, state: &Snapshot, machines: &BTreeSet<Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
    if machines.is_empty() {
        return Ok(graph.clone());
    }
    let changes = graph.iter().cloned().map(|change| match state.work(&change.address).filter(|_| machines.contains(&change.address)) {
        Some(recorded) => Change { action: Action::Keep, reason: Reason::Standing, work: recorded.clone(), observed: None, interruption: Interruption::None, ..change },
        None => change,
    });
    Ok(Graph::new(changes, [])?)
}

fn due<'run>(planner: &Planner<'run>, state: &Snapshot, serving: &BTreeSet<Address>) -> Vec<(&'run Machine, Option<MachineOperation>)> {
    let is_open = |machine: &Machine| state.machine_operation(machine.id.name()).is_some_and(|open| *open.operation == MachineOperation::Change(MachineChange::Resize));
    let due = planner.environment.machines.iter().filter_map(|machine| {
        let requested = serving.contains(&Address::from(&machine.id)).then(|| MachineChange::Resize.into());
        (requested.is_some() || is_open(machine)).then_some((machine, requested))
    });
    due.sorted_by_key(|(machine, _)| !is_open(machine)).collect()
}

// --- [TURNS]

impl Planner<'_> {
    pub(crate) async fn resize_machines(&self, serving: &BTreeSet<Address>, outcome: Outcome) -> Outcome {
        let reading = self.is_whole().then(|| self.state());
        let mut due = match OptionFuture::from(reading).await.transpose() {
            Ok(state) => state.map_or_default(|state| due(self, &state, serving)).into_iter(),
            Err(failure) if failure.is_cancelled() => return outcome,
            Err(failure) => return Outcome { failures: outcome.failures.into_iter().chain([failure]).collect(), ..outcome },
        };
        let unready = outcome.unfinished.keys().filter(|address| address.root().try_as_machine_ref().is_some()).map(|address| Address::from(address.root().clone())).collect::<BTreeSet<_>>();
        let turns = stream::iter(due.by_ref()).map(Ok);
        let turns = turns.try_for_each(async |(machine, requested)| self.resize_machine(machine, requested).await.map_err(|failure| (Address::from(&machine.id), failure)));
        let failed = OptionFuture::from(unready.is_empty().then_some(turns)).await.and_then(Result::err);
        let held = unready.into_iter().chain(failed.as_ref().map(|(machine, _)| machine.clone())).map(|machine| (Producer::from(machine), Wait::Success)).collect::<BTreeMap<_, _>>();
        let withheld = due.map(|(machine, _)| (Address::from(&machine.id), Unfinished::Withheld(held.clone())));
        let failed = failed.map(|(machine, failure)| (machine, if failure.is_awaited() || failure.is_cancelled() { Unfinished::Pending(failure) } else { Unfinished::Failed(failure) }));
        Outcome { unfinished: withheld.chain(outcome.unfinished).chain(failed).collect(), ..outcome }
    }
}

impl Operator<'_> {
    async fn resize_machine(&self, machine: &Machine, requested: Option<MachineOperation>) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        disturbed(&state, &self.environment.machines, &machine.id).map_or(Ok(()), |other| {
            Err(refused(&machine.id, format_args!("keeps its size for now, as {} is out of service and one machine leaves at a time. Apply again once that one is back", other.id)))
        })?;
        self.change_machine(machine, requested, None).await?;
        let state = self.state().await?;
        let refusal = rejected(&state, &machine.id).and_then(|order| order.outcome.as_ref()?.result.as_ref().err());
        let is_sized = state.work_of::<MachineOrder>(&Address::from(&machine.id)).is_some_and(|order| order.capacity == machine.capacity);
        match refusal {
            Some(refusal) => Err(refused(&machine.id, format_args!("is in service again with its former size, as its supplier refused the new one: {refusal}"))),
            None if is_sized => Ok(()),
            None => Err(refused(&machine.id, "is in service again with its former size")),
        }
    }
}

// --- [REFUSALS]

pub(crate) fn is_refused(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
    let begun = state.record(&Address::from(machine).operation()).and_then(Record::open).map(|change| change.at);
    let ended = rejected(state, machine).and_then(|order| order.outcome.as_ref()).map(|outcome| outcome.at);
    begun.zip(ended).is_some_and(|(begun, ended)| begun <= ended)
}

fn rejected<'state>(state: &'state Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<&'state Request<Infrastructure>> {
    let record = state.record(&Address::from(machine)).filter(|record| record.current.is_some())?;
    record.latest.as_ref().filter(|order| order.action == Action::Update && order.is_rejected())
}
