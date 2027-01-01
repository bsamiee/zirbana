use zirbana::reference::{Address, Origin};
use zirbana_accounts::{ObjectReference, Provider};
use zirbana_provisioning::execution::Step;

use super::Snapshot;
use super::work::Infrastructure;
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Identities<'step> {
    pub state: &'step Snapshot,
    step: Option<&'step Step<'step, Infrastructure>> = None,
}

impl<'step> Identities<'step> {
    pub(crate) const fn of(state: &'step Snapshot, step: &'step Step<'step, Infrastructure>) -> Self { Self { state, step: Some(step) } }

    pub(crate) fn object(self, address: &Address) -> Option<&'step ObjectReference> { self.given(address).or_else(|| self.current(address).filter(|_| !self.awaits(address))) }
    pub(crate) fn id(self, address: &Address) -> Option<String> { self.object(address).map(|object| object.identity.id.clone()).or_else(|| self.step.is_none().then(|| address.to_string())) }

    pub(crate) fn current(self, address: &Address) -> Option<&'step ObjectReference> {
        self.step.and_then(|step| step.earlier(address)?.as_ref().ok()?.values.object()).or_else(|| self.state.object(address))
    }

    pub(crate) fn acquired(self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
        match self.given(address) {
            None if !self.awaits(address) => self.state.acquired(address, origin, provider),
            given => Ok(given.cloned()),
        }
    }

    fn given(self, address: &Address) -> Option<&'step ObjectReference> { self.step?.request.inputs.get(address) }
    fn awaits(self, address: &Address) -> bool { self.step.is_some_and(|step| step.change.inputs.contains(address) || step.change.dependencies.contains_key(address)) }
}

impl<'step> From<&'step Snapshot> for Identities<'step> {
    fn from(state: &'step Snapshot) -> Self { Self { state, .. } }
}
