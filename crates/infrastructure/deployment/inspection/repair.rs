use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_state::Scope;

use super::declared_machine;
use super::settlement::{self, Engine, reason, settle};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::definition::target;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::{DeploymentIdentity, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RepairReport {
    pub environment: Name,
    pub machine: Option<Name>,
    pub pending: Option<DeploymentIdentity>,
    pub unrecorded: BTreeSet<Name>,
    pub resources: BTreeMap<Address, Result<(), String>>,
}

impl RepairReport {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.machine.is_none() && self.pending.is_some() || self.resources.values().any(Result::is_err) }
}

impl fmt::Display for RepairReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|release| writeln!(out, "Release {} is pending. Run `apply` to finish it", release.revision))?;
        self.unrecorded.iter().try_for_each(|machine| writeln!(out, "{machine} has no recorded identity"))?;
        self.resources.iter().try_for_each(|(address, result)| match result {
            Ok(()) => writeln!(out, "{address} settled"),
            Err(reason) => writeln!(out, "{address} pending ({reason})"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn repair(run: &Run, document: &Document, host: &Host, environment: &Name, selected: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = target::environment(document, environment)?;
    let machines = match selected {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.machines.iter().filter(|machine| machine.reach() != Reach::Priced).collect(),
    };
    let operator = Operator::connecting(run, document, Some(named), host);
    let (state, unrecorded, observed) = run
        .bounded(async || {
            let (state, connections) = (operator.state().await?, operator.connections(named));
            let is_recorded = |machine: &&Machine| state.hosts.contains_key(machine.id.name()) || state.record(&(&machine.id).into()).is_some_and(|record| record.current.is_some());
            let (recorded, unrecorded): (Vec<_>, Vec<_>) = machines.into_iter().partition(is_recorded);
            let observing = stream::iter(recorded).map(async |machine| (&machine.id, Engine::observe(&connections, machine, &operator.project, &state).await));
            let observed = observing.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
            Ok::<_, DeploymentError>((state, unrecorded, observed))
        })
        .await?;
    let runtime = |machine: &Id<{ Kind::Machine }>| machine_address(machine.name(), Some(Segment::Runtime));
    let (engines, unreached): (BTreeMap<_, _>, Vec<_>) = observed.into_iter().partition_map(|(machine, engine)| match engine {
        Ok(engine) => Either::Left((machine.clone(), engine)),
        Err(failure) => Either::Right((runtime(machine), Err(failure))),
    });
    let open = settlement::open(&state, named, selected)?.into_iter().map(|address| (address, None)).collect::<BTreeMap<_, _>>();
    let interrupted = engines.values().flat_map(|engine| engine.interrupted.values().cloned());
    let touched = open.keys().map(claimed).chain(interrupted).collect::<BTreeSet<_>>();
    let settled = if touched.is_empty() {
        BTreeMap::new()
    } else {
        let scope = Scope::write(&touched).reading([environment_address(), Segment::Backup.into()]);
        operator.claimed(run, scope, format!("state repair {environment}"), async |claim| settle(run, &operator, named, claim, &open, &engines).await).await?
    };
    let idle = engines.iter().filter(|(_, engine)| engine.interrupted.is_empty()).map(|(machine, _)| (runtime(machine), Ok(())));
    Ok(RepairReport {
        environment: environment.clone(),
        machine: selected.cloned(),
        pending: state.pending().cloned(),
        unrecorded: unrecorded.into_iter().map(|machine| machine.id.name().clone()).collect(),
        resources: settled.into_iter().chain(unreached).chain(idle).map(|(address, result)| (address, result.map_err(reason))).collect(),
    })
}
