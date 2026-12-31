#![feature(array_try_map, default_field_values)]

use core::iter;
use core::num::NonZero;
use std::io;

use nonempty_collections::{NEVec, nebts};
use zirbana::errors::InvalidValue;
use zirbana::hosting::ResourceKind;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Segment};
use zirbana::values::View;
use zirbana::{Document, Environment, literal};
use zirbana_costs::rates::{Period, Rate};
use zirbana_declarations::{App, Autoscale, Machine, Process, ScalingTarget, Vpc};
use zirbana_declarations::{app, autoscale, backend, environment, machine, node, ssh, subnet, vpc};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::{Compute, Evidence, Limits, Quota};
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::Change;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::{Backend, changed, deployed, observed};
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

impl From<Backend> for Fleet {
    fn from(Backend { environment, document }: Backend) -> Self {
        let evidence = observed(&environment);
        Self { document, environment, evidence }
    }
}

impl Fleet {
    fn new(declared: &zirbana_declarations::Backend) -> Result<Self, Failure> {
        let document = document(declared)?;
        let environment = document.environments.first().cloned().ok_or(Failure::Missing("environment"))?;
        Ok(Backend { environment, document }.into())
    }

    const fn view(&self) -> View<'_> { View { document: &self.document, environment: Some(&self.environment) } }

    // --- [OBSERVATIONS]

    fn with(mut self, machine: &str, change: impl FnOnce(&mut Limits)) -> Self {
        change(self.evidence.machines.entry(literal!(Name, machine)).or_default());
        self
    }

    fn each(mut self, change: impl Fn(&mut Limits)) -> Self {
        self.evidence.machines.values_mut().for_each(change);
        self
    }

    fn running(mut self, workload: Address, on: Assignment) -> Self {
        self.evidence.running.insert(workload, on);
        self
    }

    fn stopped(mut self) -> Self {
        self.evidence.running.clear();
        self
    }

    fn limited(mut self, workload: Address, machine: &str, mebibytes: u64) -> Self {
        let limits = Compute { memory: NonZero::new(mebibytes << 20).map(Size), .. };
        self.evidence.compute.entry(workload).or_default().insert(literal!(Name, machine), limits);
        self
    }

    fn storing(mut self, workload: Address, machines: &[&str]) -> Self {
        self.evidence.retained.insert(workload, machines.iter().map(|machine| literal!(Name, machine)).collect());
        self
    }

    fn assigned(mut self, workload: Address, on: Assignment) -> Self {
        self.evidence.assigned.insert(workload, on);
        self
    }

    fn unlisted(mut self, owner: &Address) -> Self {
        self.evidence.present.retain(|address| !owner.contains(address));
        self
    }

    fn desiring(mut self, workload: Address, copies: usize) -> Self {
        self.evidence.desired.insert(workload, copies);
        self
    }

    fn holding(mut self, database: Address, messages: &[&str]) -> Self {
        self.evidence.messages.insert(database, messages.iter().map(ToString::to_string).collect());
        self
    }

    fn connecting(mut self, database: Address, most: usize) -> Self {
        self.evidence.connections.insert(database, most);
        self
    }

    fn keeping(mut self, server: Address, (kind, engine): (ResourceKind, ServiceEngine), machine: &str) -> Self {
        self.evidence.servers.insert(server.clone(), (kind.into(), engine));
        self.storing(server, &[machine])
    }

    fn within(mut self, quota: Quota) -> Self {
        self.evidence.quotas.push(quota);
        self
    }

    fn unaddressed(mut self) -> Self {
        self.evidence.hosts.iter_mut().flat_map(|host| &mut host.interfaces).for_each(|interface| interface.attachment.address = None);
        self
    }

    fn deployed(self, placement: &Placement) -> Self { Self { evidence: deployed(placement, self.evidence), ..self } }

    // --- [PLACEMENTS]

    fn changed(&self, change: Change) -> Result<Placement, PlanError> { changed(&self.document, &self.environment, change, self.evidence.clone()) }

    fn placed(&self) -> Result<Placement, PlanError> { self.changed(Change::default()) }

    fn applied(&self, chosen: Address) -> Result<Placement, PlanError> { self.changed(Change { chosen: Some(nebts![chosen]), .. }) }

    fn admission(&self, placement: &Placement) -> Result<Vec<PlacementConflict>, PlanError> {
        match placement.admit(&self.evidence).result {
            Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().collect()),
            admitted => admitted.map(|()| Vec::new()),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn studio(production: zirbana_declarations::Environment) -> zirbana_declarations::Backend { backend("studio").environments(production) }

fn production<const COUNT: usize>(machines: [&str; COUNT]) -> zirbana_declarations::Environment { environment("production").machines(machines.map(server)) }

fn server(name: &str) -> Machine { machine(name, ssh(format!("{name}.example.net"))) }

fn office<const COUNT: usize>(machines: [&str; COUNT]) -> Vpc { vpc("office", "10.30.0.0/16").subnets(subnet("10.30.1.0/24").machines(machines.map(server))) }

fn program(name: &str, process: Process) -> App { app(name, node(name)).processes("web", process) }

fn range() -> Autoscale { autoscale(1, 20, ScalingTarget::cpu(0.7)) }

fn waking() -> Autoscale { autoscale(0, 20, ScalingTarget::queue_age("1m")) }

// --- [PLACES]

fn web(app: &str) -> Address { Address::from(Segment::App(literal!(Name, app))).child(Segment::Process(literal!(Name, "web"))) }

fn on(places: &[(&str, usize)]) -> Assignment { places.iter().map(|&(machine, copies)| (literal!(Id<Machine>, machine), copies)).collect() }

fn in_cluster(copies: usize) -> Assignment { iter::once((literal!(Id<Cluster>, "main"), copies)).collect() }

fn copies(placement: &Placement, app: &str) -> Assignment { Assignment(placement.on(&web(app)).occupied()) }

fn refusals(outcome: Result<Placement, PlanError>) -> Result<Vec<PlacementConflict>, PlanError> {
    match outcome {
        Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().collect()),
        placement => Ok(placement?.refused.into_values().flatten().collect()),
    }
}

fn hourly(amount: i64, currency: &str) -> Option<Rate> { Rate::new(amount.into(), currency.parse().ok()?, Period::Hour).ok() }
