use core::ops::ControlFlow;

use zirbana::reference::{Address, Origin};
use zirbana_accounts::{ObjectReference, Observation, Provider, Supplier};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::supplier::{self, Native};

use super::Snapshot;
use super::work::Infrastructure;
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Identities<'step> {
    pub state: &'step Snapshot,
    step: Option<&'step Step<'step, Infrastructure, DeploymentError>> = None,
}

impl<'step> From<&'step Snapshot> for Identities<'step> {
    fn from(state: &'step Snapshot) -> Self { Self { state, .. } }
}

impl<'step> Identities<'step> {
    pub(crate) const fn of(state: &'step Snapshot, step: &'step Step<'step, Infrastructure, DeploymentError>) -> Self { Self { state, step: Some(step) } }

    pub(crate) fn object(self, address: &Address) -> Option<&'step ObjectReference> {
        match self.supplied(address) {
            ControlFlow::Break(object) => object,
            ControlFlow::Continue(()) => self.current(address),
        }
    }

    pub(crate) fn current(self, address: &Address) -> Option<&'step ObjectReference> {
        self.step.and_then(|step| step.earlier(address).value()?.values.object()).or_else(|| self.state.object(address))
    }

    pub(crate) fn acquired(self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
        match self.supplied(address) {
            ControlFlow::Break(object) => Ok(object.cloned()),
            ControlFlow::Continue(()) => self.state.acquired(address, origin, provider),
        }
    }

    fn supplied(self, address: &Address) -> ControlFlow<Option<&'step ObjectReference>> {
        let Some(step) = self.step else { return ControlFlow::Continue(()) };
        match step.request.inputs.get(address) {
            Some(object) => ControlFlow::Break(Some(object)),
            None if step.change.inputs.contains(address) || step.change.dependencies.contains_key(address) => ControlFlow::Break(None),
            None => ControlFlow::Continue(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) async fn obtain<T: Native>(
        &self,
        supplier: &dyn Supplier<T>,
        declared: &Origin,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<(ObjectReference, Observation<T>), DeploymentError>,
    ) -> Result<(ObjectReference, Observation<T>), DeploymentError> {
        let current = self.acquired(&step.change.address, declared, Some(supplier.provider()))?;
        let origin = match declared {
            Origin::Create => supplier::Origin::Create,
            Origin::Adopt(adoption) => supplier::Origin::Adopt { id: &adoption.id, owner: adoption.mark },
            Origin::Existing(id) => supplier::Origin::Existing(id),
        };
        step.obtain(supplier, origin, current, create).await
    }
}
