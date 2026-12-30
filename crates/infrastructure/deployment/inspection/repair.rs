use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_state::Scope;

use super::declared_machine;
use super::settlement::{self, Engine, Settlement, settle};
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
    pub resources: BTreeMap<Address, Settlement>,
}

impl RepairReport {
    #[must_use]
    pub fn is_partial(&self) -> bool { self.machine.is_none() && self.pending.is_some() || self.resources.values().any(Settlement::is_open) }
}

impl fmt::Display for RepairReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Recovery of {}", self.environment)?;
        self.pending.iter().try_for_each(|release| {
            let command = release.restores.map_or("apply", |_| "rollback");
            writeln!(out, "Release {} is pending. Run `{command}` to finish it", release.revision)
        })?;
        self.unrecorded.iter().try_for_each(|machine| writeln!(out, "{machine} has no recorded identity"))?;
        self.resources.iter().try_for_each(|(address, settlement)| writeln!(out, "{address} is {settlement}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn repair(run: &Run, document: &Document, host: &Host, environment: &Name, selected: Option<&Name>) -> Result<RepairReport, DeploymentError> {
    let named = target::environment(document, environment)?;
    let machines = match selected {
        Some(name) if named.retire_machines.iter().any(|retired| retired.machine.name() == name) => Vec::new(),
        Some(name) => vec![declared_machine(named, name)?],
        None => named.hosts().collect(),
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
        Err(failure) => Either::Right((runtime(machine), Settlement::unanswered(&failure))),
    });
    let (open, rejected): (BTreeMap<_, _>, Vec<_>) = settlement::requests(&state, named, selected).into_iter().partition_map(|(address, record, request)| match request.outcome {
        None => Either::Left((address, request.id)),
        Some(_) => Either::Right((address, Settlement::of(Some(record), request.id, None))),
    });
    let interrupted = engines.values().flat_map(|engine| engine.interrupted.values().cloned());
    let touched = open.keys().map(claimed).chain(interrupted).collect::<BTreeSet<_>>();
    let settled = if touched.is_empty() {
        BTreeMap::new()
    } else {
        let scope = Scope::write(&touched).reading([environment_address(), Segment::Backup.into()]);
        let repairing = operator.claimed(run, scope, format!("state repair {environment}"), async |claim| {
            let settled = settle(run, &operator, named, claim, &open.keys().map(|address| (address.clone(), None)).collect(), &engines).await?;
            let state = claim.state();
            let judged = settled.into_iter().map(|(address, settled)| {
                let settlement = match (open.get(&address), settled) {
                    (Some(id), settled) => Settlement::of(state.record(&address), *id, settled.err().as_ref()),
                    (None, Ok(())) => Settlement::Settled { object: None },
                    (None, Err(failure)) => Settlement::unanswered(&failure),
                };
                (address, settlement)
            });
            Ok(judged.collect::<BTreeMap<_, _>>())
        });
        repairing.await?
    };
    let idle = engines.iter().filter(|(_, engine)| engine.interrupted.is_empty()).map(|(machine, _)| (runtime(machine), Settlement::Settled { object: None }));
    Ok(RepairReport {
        environment: environment.clone(),
        machine: selected.cloned(),
        pending: state.releases.pending().cloned(),
        unrecorded: unrecorded.into_iter().map(|machine| machine.id.name().clone()).collect(),
        resources: idle.chain(rejected).chain(settled).chain(unreached).collect(),
    })
}
