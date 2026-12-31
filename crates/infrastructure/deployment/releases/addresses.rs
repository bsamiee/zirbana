use std::collections::BTreeSet;

use zirbana::reference::{Address, ProcessReference};

use super::fleet::{Fleet, Selection};
use crate::DeploymentError;
use crate::application::Platform;
use crate::application::copies::{Converged, Renewal, Waiting};
use crate::errors::refused;
use crate::operator::Operator;
use crate::state::replicas::Member;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn follow_addresses(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let is_addressed = |member: &Member| member.addresses.is_some() && !member.ports.is_empty() || !member.paths.is_empty();
        let addressed = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(is_addressed)).filter_map(|(process, _)| ProcessReference::try_from(process).ok());
        let addressed = addressed.collect::<BTreeSet<_>>();
        if state.is_stopped() || addressed.is_empty() {
            return Ok(());
        }
        let looking = async |fleet: &Fleet<'_>| {
            let connectivity = fleet.connectivity(&state);
            let is_moved = |member: &Member| connectivity.relocation(member, |machine| fleet.running(&machine.clone().into()).is_some()).is_some();
            let has_moved = |process: &&ProcessReference| state.replicas.get(&Address::from(*process)).is_some_and(|replicas| replicas.members.values().any(is_moved));
            let moved = addressed.iter().filter(has_moved).cloned().collect::<BTreeSet<_>>();
            if moved.is_empty() {
                return Ok(());
            }
            tracing::info!(processes = ?moved, "their machines or the servers they call have other private addresses, so their copies are replaced");
            let Converged { waiting, failures, .. } = fleet.settle(&moved).await?;
            let staying = waiting.into_iter().filter(|(_, waiting)| matches!(waiting, Waiting::Outdated { renewal: Renewal::Interrupting, .. }));
            DeploymentError::all(staying.map(|(process, waiting)| refused(&Address::from(&process), waiting.to_string())).chain(failures))
        };
        let apps = addressed.iter().map(|process| Address::from(&process.app)).collect();
        Box::pin(self.fleet(&state, Selection::Apps(&apps), looking)).await
    }
}
