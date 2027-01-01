#![feature(array_try_map, default_field_values)]

use core::iter;
use core::num::NonZero;
use std::io;

use nonempty_collections::{NEBTreeSet, NEVec, nebts};
use zirbana::errors::InvalidValue;
use zirbana::hosting::ResourceKind;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Segment};
use zirbana::{Document, Environment, View, literal};
use zirbana_costs::rates::{Cost, Period, Rate};
use zirbana_declarations::{App, Autoscale, Machine, Process, ScalingTarget, Vpc};
use zirbana_declarations::{app, autoscale, backend, environment, machine, node, ssh, subnet, vpc};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::{Compute, Evidence, Limits, Server, Workload};
use zirbana_placement::placement::Placement;
use zirbana_placement::{MachineConflict, PlacementConflict, PlanError, scheduling::SearchLimits};
use zirbana_placement_tests::{Backend, deployed, observed, scheduled};
use zirbana_project_tests::document;

// --- [MODULES] -------------------------------------------------------------------------

mod assignments;
mod clusters;
mod connections;
mod names;
mod network;
mod scaling;
mod selection;
mod services;
mod supervision;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Value(#[from] InvalidValue),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("the variables of an app are refused: {0:?}")]
    Bindings(NEVec<PlanError>),
    #[error("the case holds no {0}")]
    Missing(&'static str),
}

#[derive(Debug, Clone)]
struct Fleet {
    document: Document,
    environment: Environment,
    evidence: Evidence,
}

impl Fleet {
    fn new(declared: &zirbana_declarations::Backend) -> Result<Self, Failure> {
        let document = document(declared)?;
        let environment = document.environments.first().cloned().ok_or(Failure::Missing("environment"))?;
        Ok(Backend { environment, document }.into())
    }

    fn view(&self) -> View<'_> { View::new(&self.document, &self.environment) }

    // --- [OBSERVATIONS]

    fn with(mut self, machine: &str, change: impl FnOnce(&mut Limits)) -> Self {
        change(self.evidence.machines.entry(literal!(Id<Machine>, machine)).or_default());
        self
    }

    fn each(mut self, change: impl Fn(&mut Limits)) -> Self {
        self.evidence.machines.values_mut().for_each(change);
        self
    }

    fn known(mut self, workload: Address, change: impl FnOnce(&mut Workload)) -> Self {
        change(self.evidence.workloads.entry(workload).or_default());
        self
    }

    fn running(self, workload: Address, on: Assignment) -> Self { self.known(workload, |known| known.running = Some(on)) }

    fn limited(self, workload: Address, machine: &str, mebibytes: u64) -> Self {
        let limits = Compute { memory: NonZero::new(mebibytes << 20).map(Size), .. };
        self.known(workload, |known| _ = known.compute.insert(literal!(Id<Machine>, machine).into(), limits))
    }

    fn storing(self, workload: Address, machines: &[&str]) -> Self { self.known(workload, |known| known.stored = machines.iter().map(|machine| literal!(Id<Machine>, machine)).collect()) }
    fn assigned(self, workload: Address, on: Assignment) -> Self { self.known(workload, |known| known.assigned = Some(on)) }
    fn desiring(self, workload: Address, copies: usize) -> Self { self.known(workload, |known| known.desired = Some(copies)) }

    fn keeping(self, server: Address, (kind, engine): (ResourceKind, ServiceEngine), machine: &str) -> Self {
        self.known(server.clone(), |known| known.server = Some(Server { category: kind.into(), engine, installation: None })).storing(server, &[machine])
    }

    fn unaddressed(mut self) -> Self {
        self.evidence.hosts.iter_mut().flat_map(|host| &mut host.interfaces).for_each(|interface| interface.attachment.address = None);
        self
    }

    fn deployed(self, placement: &Placement) -> Self { Self { evidence: deployed(placement, self.evidence), ..self } }

    // --- [PLACEMENTS]

    fn changed(&self, chosen: Option<NEBTreeSet<Address>>) -> Result<Placement, PlanError> {
        scheduled(&self.document, &self.environment, chosen, self.evidence.clone())?.solve(SearchLimits::default())
    }

    fn placed(&self) -> Result<Placement, PlanError> { self.changed(None) }
    fn applied(&self, chosen: Address) -> Result<Placement, PlanError> { self.changed(Some(nebts![chosen])) }

    fn admission(&self, placement: &Placement) -> Vec<PlacementConflict> {
        let Err(PlanError::Conflicts(conflicts)) = placement.admit(None, &self.evidence) else { return Vec::new() };
        conflicts.into_iter().collect()
    }
}

impl From<Backend> for Fleet {
    fn from(Backend { environment, document }: Backend) -> Self {
        let evidence = observed(&environment);
        Self { document, environment, evidence }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEFINITIONS]

fn studio(production: zirbana_declarations::Environment) -> zirbana_declarations::Backend { backend("studio").environments(production) }
fn production<const COUNT: usize>(machines: [&str; COUNT]) -> zirbana_declarations::Environment { environment("production").machines(machines.map(server)) }
fn server(name: &str) -> Machine { machine(name, ssh(format!("{name}.example.net"))) }
fn office<const COUNT: usize>(machines: [&str; COUNT]) -> Vpc { vpc("office", "10.30.0.0/16").subnets(subnet("10.30.1.0/24").machines(machines.map(server))) }
fn program(name: &str, process: Process) -> App { app(name, node(name)).processes("web", process) }
fn range() -> Autoscale { autoscale(1, 20, ScalingTarget::cpu(0.7)) }
fn waking() -> Autoscale { autoscale(0, 20, ScalingTarget::queue_age("1m")) }

// --- [INPUTS]

fn web(app: &str) -> Address { Address::from(Segment::App(literal!(Name, app))).child(Segment::Process(literal!(Name, "web"))) }
fn on(places: &[(&str, usize)]) -> Assignment { places.iter().map(|&(machine, copies)| (literal!(Id<Machine>, machine), copies)).collect() }
fn in_cluster(copies: usize) -> Assignment { iter::once((literal!(Id<Cluster>, "main"), copies)).collect() }
fn hourly(amount: i64) -> Option<Cost> { Some(Rate { amount: amount.into(), currency: "EUR".parse().ok()?, per: Period::Hour }.into()) }

// --- [OUTCOMES]

fn of_machine(conflict: &PlacementConflict) -> Option<&MachineConflict> { if let PlacementConflict::Machine { conflict, .. } = conflict { Some(conflict) } else { None } }
fn copies(placement: &Placement, app: &str) -> Assignment { Assignment(placement.on(&web(app)).occupied()) }

fn refusals(outcome: Result<Placement, PlanError>) -> Result<Vec<PlacementConflict>, PlanError> {
    match outcome {
        Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().collect()),
        placement => Ok(placement?.refused.into_values().flatten().collect()),
    }
}
