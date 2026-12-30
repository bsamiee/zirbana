use std::collections::BTreeSet;

use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference};

use super::rollouts::failures;
use super::standing::{Selection, Standing};
use crate::DeploymentError;
use crate::application::copies::{Converged, Renewal, Waiting, converge, reap};
use crate::application::runtime::Platform;
use crate::definition::target;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::replicas::Member;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    let is_addressed = |member: &Member| member.addresses.is_some() && !member.ports.is_empty() || !member.paths.is_empty();
    let addressed = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(is_addressed)).filter_map(|(process, _)| ProcessReference::try_from(process).ok());
    let addressed = addressed.collect::<BTreeSet<_>>();
    if state.is_stopped() || addressed.is_empty() {
        return Ok(());
    }
    let apps = addressed.iter().map(|process| Address::from(&process.app)).collect();
    let looking = async |operator: &Operator<'_>, standing: &Standing<'_>| {
        let addresses =
            standing.connectivity(&state).current_addresses(state.replicas.values().flat_map(|replicas| replicas.members.values()), |machine| standing.running(&machine.clone().into()).is_some());
        let has_moved = |process: &&ProcessReference| state.replicas.get(&Address::from(*process)).is_some_and(|replicas| replicas.members.values().any(|member| addresses.differ_for(member)));
        let moved = addressed.iter().filter(has_moved).cloned().collect::<BTreeSet<_>>();
        if moved.is_empty() {
            return Ok(());
        }
        tracing::info!(processes = ?moved, "their machines or the servers they call have other private addresses, so their copies are replaced");
        let converged = Box::pin(converge(run, operator, standing, &moved)).await.and_then(|Converged { waiting, failed, .. }| {
            let staying = waiting.into_iter().filter(|(_, waiting)| matches!(waiting, Waiting::Outdated { renewal: Renewal::Interrupting, .. }));
            let staying = staying.map(|(process, waiting)| refused(&Address::from(&process), waiting.to_string()));
            DeploymentError::all(staying.chain(failures(failed).err()))
        });
        let reaped = Box::pin(reap(run, operator, standing, &moved)).await.and_then(|Converged { failed, .. }| failures(failed));
        DeploymentError::all([converged, reaped].into_iter().filter_map(Result::err))
    };
    Box::pin(Standing::during(run, &operator, &state, Selection::Apps(&apps), looking)).await
}
