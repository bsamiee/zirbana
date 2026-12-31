use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_provisioning::graph::{Action, Graph, Interruption};

use super::consumers::PendingWork;
use super::{OpenRotation, Selection};
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::Operator;
use crate::plan::{Proposal, report};
use crate::state::Snapshot;
use crate::state::work::rotation::{Direction, Phase};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub environment: Name,
    pub id: Option<Uuid>,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub programs: BTreeMap<Address, Interruption>,
    pub machines: BTreeSet<Address>,
    pub pending: BTreeSet<PendingWork>,
    pub unsupported: BTreeMap<Address, String>,
    pub retained: BTreeSet<Address>,
    pub refusals: BTreeMap<Address, String>,
}

impl Plan {
    pub(super) async fn new(operator: &Operator<'_>, recorded: &Snapshot, rotation: &OpenRotation, interrupt: bool) -> Result<Self, DeploymentError> {
        let (OpenRotation { id, work, progress, credentials }, named) = (rotation, operator.environment);
        let state = rotation.settled(recorded);
        let plan = Self {
            environment: operator.name().clone(),
            id: OpenRotation::recorded(recorded).map(|recorded| recorded.id).filter(|recorded| recorded == id),
            phase: progress.phase,
            addresses: progress.addresses.clone(),
            programs: BTreeMap::new(),
            machines: BTreeSet::new(),
            pending: BTreeSet::new(),
            unsupported: Selection { operator, state: &state, requested: &work.requested, .. }.supplied().chain(progress.unsupported.clone()).collect(),
            retained: rotation.retained(&state),
            refusals: BTreeMap::new(),
        };
        match progress.phase {
            Phase::Retiring | Phase::Complete | Phase::Withdrawing | Phase::Withdrawn => Ok(plan),
            Phase::Issuing | Phase::Moving | Phase::Returning => {
                let mut expected = state.clone();
                for service in &credentials.services {
                    let instance = expected.services.instances.get_mut(&service.instance).ok_or_else(|| PlanError::unrecorded(&service.instance))?;
                    service.renew_generations(instance, progress.phase.direction(), *id);
                }
                let releasing = rotation.release(operator, &expected, Some(&expected), async |proposal: Proposal<'_>| proposal.plan.resolved());
                let released = Box::pin(releasing).await?;
                let programs = released.iter().flat_map(|report| programs(report, named)).map(|(address, interruption)| (address.clone(), interruption)).collect::<BTreeMap<_, _>>();
                let is_apart = |work: &PendingWork| !matches!(work, PendingWork::Copies(process) if programs.contains_key(&Address::from(process)));
                let pending = rotation.pending(operator, &expected).await?.into_iter().filter(is_apart).collect();
                let may_stop = |address: &Address| interrupt || progress.interrupted.contains(address);
                Ok(Self {
                    programs,
                    machines: credentials.services.iter().filter(|service| service.is_administered()).flat_map(|service| service.hosts(&state)).map(Address::from).collect(),
                    pending,
                    refusals: released.iter().flat_map(|report| refusals(report, named, may_stop)).chain(rotation.rolling(&state)).collect(),
                    ..plan
                })
            }
        }
    }

    pub(super) fn interrupted(&self) -> impl Iterator<Item = Address> { self.programs.iter().filter(|(_, interruption)| **interruption == Interruption::Service).map(|(address, _)| address.clone()) }

    pub fn failures(&self) -> impl Iterator<Item = DeploymentError> { self.refusals.iter().map(|(address, reason)| refused(address, reason.as_str())) }
}

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id {
            None => writeln!(out, "Rotation of {}", self.environment),
            Some(id) => writeln!(out, "Rotation {id} of {} {}", self.environment, self.phase.summary()),
        }?;
        let change = |address: &Address| match (StepKind::of(address), self.phase.direction()) {
            (Some(StepKind::Membership(..)), Direction::Forward) => "gets a new key, and its connections stay",
            (Some(StepKind::Account), Direction::Forward) => "gets a new key at its certificate authority",
            (Some(StepKind::Membership(..) | StepKind::Account), Direction::Back) => "keeps its former key",
            (_, Direction::Forward) => "gets a new login",
            (_, Direction::Back) => "keeps its former login",
        };
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address} {}", change(address)))?;
        self.programs.iter().try_for_each(|(address, interruption)| match interruption {
            Interruption::Service => writeln!(out, "  {address} stops, then starts with that login"),
            Interruption::None | Interruption::Queries | Interruption::Connections | Interruption::Unknown => writeln!(out, "  {address} is replaced and gets that login"),
        })?;
        self.machines.iter().try_for_each(|address| writeln!(out, "  {address} restarts its relay and monitor with that login"))?;
        self.pending.iter().try_for_each(|work| writeln!(out, "  {work}, and no login ends before that"))?;
        self.retained.iter().try_for_each(|address| writeln!(out, "  {address} keeps the logins of its standbys and routers, which do not rotate yet"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} cannot rotate because {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn programs<'plan>(report: &'plan report::Plan, named: &'plan Environment) -> impl Iterator<Item = (&'plan Address, Interruption)> {
    let is_scheduled = move |name: &Name| named.daemons.iter().any(|daemon| daemon.schedule.is_some() && daemon.id.name() == name);
    let changes = report.changes.iter().flat_map(Graph::changes);
    changes.filter_map(move |change| match StepKind::of(&change.address)? {
        StepKind::Process(..) | StepKind::Container(_) => Some((&change.address, change.interruption)),
        StepKind::Daemon(name) if is_scheduled(name) => Some((&change.address, Interruption::None)),
        StepKind::Daemon(_) => Some((&change.address, Interruption::Service)),
        _ => None,
    })
}

pub(super) fn refusals(report: &report::Plan, named: &Environment, may_stop: impl Fn(&Address) -> bool) -> BTreeMap<Address, String> {
    let is_kept = |address: &Address| Id::<{ Kind::Container }>::try_from(address).is_ok_and(|id| named.containers.iter().any(|container| container.keep_running && container.id == id));
    let is_server = |address: &Address| matches!(StepKind::of(address), Some(StepKind::Runtime(_) | StepKind::ServerRuntime(_)));
    let servers = report.changes.iter().flat_map(Graph::changes).filter(|change| is_server(&change.address) && matches!(change.action, Action::Create | Action::Replace | Action::Remove));
    let servers = servers.map(|change| (&change.address, "a rotation never replaces the containers of a server"));
    let stopping = programs(report, named).filter(|(_, interruption)| *interruption == Interruption::Service);
    let stopping = stopping.filter_map(|(address, _)| match (is_kept(address), may_stop(address)) {
        (true, _) => Some((address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources")),
        (false, false) => Some((address, "it has to stop while it gets the new login. Allow that with `--interrupt`")),
        (false, true) => None,
    });
    servers.chain(stopping).map(|(address, reason)| (address.clone(), reason.to_owned())).collect()
}
