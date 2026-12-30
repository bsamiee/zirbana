use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use tokio::time::sleep;
use zirbana::environment::Environment;
use zirbana::reference::{Address, Id, Kind, ProcessReference};

use super::plan::AwaitedRun;
use super::services::Usage;
use super::{OpenRotation, OutOfService, administrators};
use crate::DeploymentError;
use crate::application::copies::{self, Converged};
use crate::application::workloads;
use crate::host::Run;
use crate::operator::Operator;
use crate::releases::rollouts::failures;
use crate::releases::standing::{Selection, Standing};
use crate::state::Snapshot;
use crate::state::replicas::Member;

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Awaited {
    pub runs: BTreeSet<AwaitedRun>,
    pub backups: BTreeSet<Id<{ Kind::Machine }>>,
    pub copies: BTreeSet<ProcessReference>,
}

impl Awaited {
    pub(super) const fn is_empty(&self) -> bool { self.runs.is_empty() && self.backups.is_empty() && self.copies.is_empty() }

    pub(super) async fn end(&self, run: &Run, operator: &Operator<'_>, named: &Environment) -> Result<(), DeploymentError> {
        let state = run.bounded(async || operator.state().await).await?;
        for AwaitedRun { workload, id } in &self.runs {
            tracing::info!(%workload, %id, "waiting for a run before a login ends");
            run.bounded(async || workloads::wait_until_ended(run, operator, workload, *id).await).await?;
        }
        for machine in &self.backups {
            tracing::info!(%machine, "waiting for a backup before a login ends");
            run.bounded(async || administrators::wait_for_backup(operator, named, &state, machine).await).await?;
        }
        let mut told = BTreeMap::new();
        while let Some(reasons) = reap(run, operator, named).await? {
            for (process, reason) in reasons.iter().filter(|(process, reason)| told.get(*process) != Some(*reason)) {
                tracing::info!(%process, %reason, "waiting for copies before their login ends");
            }
            told = reasons;
            run.bounded(async || {
                sleep(LOOK).await;
                Ok::<_, DeploymentError>(())
            })
            .await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OpenRotation {
    pub(super) fn draining(&self, state: &Snapshot, away: &OutOfService) -> BTreeSet<ProcessReference> {
        let holds_former = |member: &Member| {
            let is_away = member.on.try_as_machine_ref().is_some_and(|machine| away.holds(machine));
            !is_away && Usage::of(&member.credentials, state, &self.credentials.services) == Usage::Former
        };
        let replicas = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(holds_former));
        replicas.filter_map(|(process, _)| ProcessReference::try_from(process).ok()).collect()
    }
}

async fn reap(run: &Run, operator: &Operator<'_>, named: &Environment) -> Result<Option<BTreeMap<Address, String>>, DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let processes = OpenRotation::recorded(&state).map_or_default(|rotation| rotation.draining(&state, &OutOfService::of(&state, named)));
    if processes.is_empty() {
        return Ok(None);
    }
    let apps = processes.iter().map(|process| Address::from(&process.app)).collect();
    let reaping = async |operator: &Operator<'_>, standing: &Standing<'_>| {
        let Converged { waiting, failed, .. } = copies::converge(run, operator, standing, &processes).await?;
        failures(failed)?;
        failures(copies::reap(run, operator, standing, &processes).await?.failed)?;
        let reason = |process: &ProcessReference| waiting.get(process).map_or_else(|| "finishes the work it has".to_owned(), ToString::to_string);
        Ok(processes.iter().map(|process| (process.into(), reason(process))).collect())
    };
    Box::pin(Standing::during(run, operator, &state, Selection::Apps(&apps), reaping)).await.map(Some)
}
