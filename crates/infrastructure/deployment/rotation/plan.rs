use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_placement::PlanError;
use zirbana_provisioning::graph::{Action, Graph, Interruption};

use super::{OpenRotation, OutOfService, meshes};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::{Proposal, report};
use crate::state::Snapshot;
use crate::state::work::rotation::{Direction, Phase};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub struct AwaitedRun {
    pub workload: Address,
    pub id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub environment: Name,
    pub id: Option<Uuid>,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub programs: BTreeMap<Address, Interruption>,
    pub machines: BTreeSet<Address>,
    pub runs: BTreeSet<AwaitedRun>,
    pub backups: BTreeSet<Address>,
    pub unsupported: BTreeMap<Address, String>,
    pub retained: BTreeSet<Address>,
    pub refusals: BTreeMap<Address, String>,
}

impl Plan {
    pub(super) async fn new(
        run: &Run,
        operator: &Operator<'_>,
        (document, named): (&Document, &Environment),
        state: &Snapshot,
        rotation: &OpenRotation,
        interrupt: bool,
    ) -> Result<Self, DeploymentError> {
        let environment = named.id.name();
        let plan = Self {
            environment: environment.clone(),
            id: OpenRotation::recorded(state).map(|recorded| recorded.id).filter(|id| *id == rotation.id),
            phase: rotation.progress.phase,
            addresses: rotation.progress.addresses.clone(),
            programs: BTreeMap::new(),
            machines: BTreeSet::new(),
            runs: BTreeSet::new(),
            backups: BTreeSet::new(),
            unsupported: meshes::supplied(state, &rotation.work.requested).chain(rotation.progress.unsupported.clone()).collect(),
            retained: rotation.retained(state),
            refusals: BTreeMap::new(),
        };
        match rotation.progress.phase {
            Phase::Retiring | Phase::Complete | Phase::Withdrawing | Phase::Withdrawn => Ok(plan),
            Phase::Issuing | Phase::Moving | Phase::Returning => {
                let mut expected = state.clone();
                for service in &rotation.credentials.services {
                    let instance = expected.services.instances.get_mut(&service.instance).ok_or_else(|| PlanError::unrecorded(&service.instance))?;
                    service.renew_generations(instance, rotation.progress.phase.direction(), rotation.id);
                }
                let releasing = rotation.release(run, operator, (document, named), (&expected, Some(&expected)), async |proposal: Proposal<'_>| proposal.into_report().resolved());
                let released = Box::pin(releasing).await?;
                let awaited = rotation.awaited(run, operator, named, &expected, &OutOfService::of(state, named)).await?;
                Ok(Self {
                    programs: released.iter().flat_map(|report| programs(report, named)).map(|(address, interruption)| (address.clone(), interruption)).collect(),
                    machines: rotation.credentials.services.iter().filter(|service| service.is_administered()).flat_map(|service| service.hosts(state)).map(Address::from).collect(),
                    runs: awaited.runs,
                    backups: awaited.backups.iter().map(Address::from).collect(),
                    refusals: released
                        .iter()
                        .flat_map(|report| refusals(report, named, |address| interrupt || rotation.progress.interrupted.contains(address)))
                        .chain(rotation.rolling(state))
                        .collect(),
                    ..plan
                })
            }
        }
    }

    pub(super) fn interrupted(&self) -> BTreeSet<Address> { self.programs.iter().filter(|(_, interruption)| **interruption == Interruption::Service).map(|(address, _)| address.clone()).collect() }

    pub fn failures(&self) -> impl Iterator<Item = DeploymentError> { self.refusals.iter().map(|(address, reason)| refused(address, reason.as_str())) }
}

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id {
            None => writeln!(out, "Rotation of {}", self.environment),
            Some(id) => writeln!(out, "Rotation {id} of {} {}", self.environment, self.phase.summary()),
        }?;
        let change = |address: &Address| match (address.segments(), self.phase.direction()) {
            ([Segment::Machine(_), Segment::Mesh(_)], Direction::Forward) => "gets a new key, and its connections stay",
            ([Segment::Ingress, Segment::Certificate], Direction::Forward) => "gets a new key at its certificate authority",
            ([Segment::Machine(_), Segment::Mesh(_)] | [Segment::Ingress, Segment::Certificate], Direction::Back) => "keeps its former key",
            (_, Direction::Forward) => "gets a new login",
            (_, Direction::Back) => "keeps its former login",
        };
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address} {}", change(address)))?;
        self.programs.iter().try_for_each(|(address, interruption)| match interruption {
            Interruption::Service => writeln!(out, "  {address} stops, then starts with that login"),
            Interruption::None | Interruption::Queries | Interruption::Connections | Interruption::Unknown => writeln!(out, "  {address} is replaced and gets that login"),
        })?;
        self.machines.iter().try_for_each(|address| writeln!(out, "  {address} restarts its relay and monitor with that login"))?;
        self.runs.iter().try_for_each(|AwaitedRun { workload, id }| writeln!(out, "  {workload} still has run {id}, and no login ends before it"))?;
        self.backups.iter().try_for_each(|address| writeln!(out, "  {address} is taking a backup, and no login ends before it"))?;
        self.retained.iter().try_for_each(|address| writeln!(out, "  {address} keeps the logins of its standbys and routers, which do not rotate yet"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} cannot rotate because {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn programs<'plan>(report: &'plan report::Plan, named: &'plan Environment) -> impl Iterator<Item = (&'plan Address, Interruption)> {
    let is_scheduled = move |address: &Address| named.daemons.iter().any(|daemon| daemon.schedule.is_some() && Address::from(&daemon.id) == *address);
    let changes = report.changes.iter().flat_map(Graph::changes);
    changes.filter_map(move |change| match change.address.segments() {
        [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] => Some((&change.address, change.interruption)),
        [Segment::Daemon(_)] if is_scheduled(&change.address) => Some((&change.address, Interruption::None)),
        [Segment::Daemon(_)] => Some((&change.address, Interruption::Service)),
        _ => None,
    })
}

pub(super) fn refusals(report: &report::Plan, named: &Environment, may_stop: impl Fn(&Address) -> bool) -> BTreeMap<Address, String> {
    let is_kept = |address: &Address| named.containers.iter().any(|container| container.keep_running && Address::from(&container.id) == *address);
    let servers = report
        .changes
        .iter()
        .flat_map(Graph::changes)
        .filter(|change| matches!((change.address.segments(), change.action), ([Segment::Machine(_) | Segment::Instance(_), Segment::Runtime], Action::Create | Action::Replace | Action::Remove)));
    let servers = servers.map(|change| (&change.address, "a rotation never replaces the containers of a server"));
    let stopping = programs(report, named).filter(|(_, interruption)| *interruption == Interruption::Service);
    let stopping = stopping.filter_map(|(address, _)| match (is_kept(address), may_stop(address)) {
        (true, _) => Some((address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources")),
        (false, false) => Some((address, "it has to stop while it gets the new login. Allow that with `--interrupt`")),
        (false, true) => None,
    });
    servers.chain(stopping).map(|(address, reason)| (address.clone(), reason.to_owned())).collect()
}
