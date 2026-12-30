use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Producer, Segment};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason, Wait};
use zirbana_provisioning::record::{Record, Request};

use super::{is_disturbing, open, proceed};
use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::continuity::refused;
use crate::host::Run;
use crate::machines::hosts::Provision;
use crate::operator::Operator;
use crate::plan::Planner;
use crate::plan::graph::Planning;
use crate::plan::notes::Note;
use crate::releases::{Outcome, Unfinished};
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause};
use crate::state::work::lifecycle::MachineChange;
use crate::state::work::machines::MachineOrder;
use crate::state::work::observed::Observed;
use crate::state::work::{Infrastructure, Resource, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Planning<'_> {
    pub(crate) fn resizing(&self) -> impl Iterator<Item = (Address, ResourceObservation)> {
        self.named.machines.iter().filter(|machine| self.is_resized_in_service(machine)).filter_map(|machine| {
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
        let is_only_one = self.named.machines.iter().all(|other| other.id == machine.id);
        self.review.restates() && is_resized && is_settled && is_serving && !is_only_one && self.state.work(&address.child(Segment::Runtime)).is_some()
    }

    fn served_alone(&self, machine: &Machine) -> BTreeSet<Address> {
        let Resources { containers, daemons, instances, volumes } = &self.placement.resources;
        let on = &machine.id;
        let has_others = self.named.machines.iter().any(|other| other.id != *on && self.state.availability(other).accepts_work());
        let holds = |volume: &Id<{ Kind::Volume }>| {
            let mut held = volumes.iter().filter(|held| held.id == *volume).flat_map(|held| &held.on).filter_map(ComputeTarget::try_as_machine_ref);
            held.any(|place| place == on)
        };
        let is_bound = |process: &Address| {
            let mut rules = self.named.place.iter().filter(|rule| rule.workload.declared() == Some(process)).filter_map(|rule| rule.on.as_ref());
            rules.any(|targets| targets.addresses().eq([Address::from(on)]))
        };
        let processes = self.placement.processes.iter().filter(|run| !run.trigger.is_task() && run.on.hosts().eq([on]));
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

pub(crate) fn keeping(graph: Graph<Infrastructure>, state: &Snapshot, machines: &BTreeSet<Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
    if machines.is_empty() {
        return Ok(graph);
    }
    let changes = graph.iter().cloned().map(|change| match state.work(&change.address).filter(|_| machines.contains(&change.address)) {
        Some(recorded) => Change { action: Action::Keep, reason: Reason::Standing, work: recorded.clone(), observed: None, interruption: Interruption::None, ..change },
        None => change,
    });
    Ok(Graph::new(changes, [])?)
}

fn due<'run>(planner: &Planner<'run>, state: &Snapshot, serving: &BTreeSet<Address>) -> Vec<(&'run Machine, Option<Work>)> {
    let is_open = |machine: &Machine| matches!(open(state, machine), Some(Work::MachineChange(MachineChange::Resize)));
    let due = planner.named.machines.iter().filter_map(|machine| {
        let work = serving.contains(&Address::from(&machine.id)).then(|| MachineChange::Resize.into());
        (work.is_some() || is_open(machine)).then_some((machine, work))
    });
    due.sorted_by_key(|(machine, _)| !is_open(machine)).collect()
}

// --- [TURNS]

pub(crate) async fn follow(run: &Run, planner: &Planner<'_>, serving: &BTreeSet<Address>, outcome: Outcome) -> Outcome {
    let operator = &planner.operator;
    let reading = planner.is_whole().then(|| run.bounded(async || operator.state().await));
    let mut due = match OptionFuture::from(reading).await.transpose() {
        Ok(state) => state.map_or_default(|state| due(planner, &state, serving)).into_iter(),
        Err(failure) if failure.is_cancelled() => return outcome,
        Err(failure) => return Outcome { failures: outcome.failures.into_iter().chain([failure]).collect(), ..outcome },
    };
    let unready = outcome.unfinished.keys().filter(|address| address.root().try_as_machine_ref().is_some()).map(|address| Address::from(address.root().clone())).collect::<BTreeSet<_>>();
    let turns = stream::iter(due.by_ref()).map(Ok);
    let turns = turns.try_for_each(async |(machine, work)| resize(run, operator, machine, work).await.map_err(|failure| (Address::from(&machine.id), failure)));
    let failed = OptionFuture::from(unready.is_empty().then_some(turns)).await.and_then(Result::err);
    let held = unready.into_iter().chain(failed.as_ref().map(|(machine, _)| machine.clone())).map(|machine| (Producer::from(machine), Wait::Success)).collect::<BTreeMap<_, _>>();
    let withheld = due.map(|(machine, _)| (Address::from(&machine.id), Unfinished::Withheld(held.clone())));
    let failed = failed.map(|(machine, failure)| (machine, if failure.is_awaited() || failure.is_cancelled() { Unfinished::Pending(failure) } else { Unfinished::Failed(failure) }));
    Outcome { unfinished: withheld.chain(outcome.unfinished).chain(failed).collect(), ..outcome }
}

async fn resize(run: &Run, operator: &Operator<'_>, machine: &Machine, work: Option<Work>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let mut others = operator.environment.into_iter().flat_map(|named| &named.machines).filter(|other| other.id != machine.id);
    let away = others.find(|other| open(&state, other).is_some_and(is_disturbing));
    away.map_or(Ok(()), |other| {
        Err(refused(&machine.id, format_args!("keeps its size for now, as {} is out of service and one machine leaves at a time. Apply again once that one is back", other.id)))
    })?;
    proceed(run, operator, machine, work, None).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let refusal = rejected(&state, &machine.id).and_then(|order| order.outcome.as_ref()?.result.as_ref().err());
    let is_sized = state.work(&Address::from(&machine.id)).and_then(MachineOrder::work).is_some_and(|order| order.capacity == machine.capacity);
    match refusal {
        Some(refusal) => Err(refused(&machine.id, format_args!("is in service again with its former size, as its supplier refused the new one: {refusal}"))),
        None if is_sized => Ok(()),
        None => Err(refused(&machine.id, "is in service again with its former size")),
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
