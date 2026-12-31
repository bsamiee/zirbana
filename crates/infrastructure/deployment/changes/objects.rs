use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana::reference::Origin;
use zirbana_accounts::{Lookup, ObjectReference, Observation, ProviderError, Resource, Supplier};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::{resources, supplier};

use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::work::{Infrastructure, Supplied};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn native_origin(declared: &Origin) -> supplier::Origin {
    match declared {
        Origin::Create => supplier::Origin::Create,
        Origin::Existing(id) => supplier::Origin::Existing(id.clone()),
        Origin::Adopt { id, mark } => supplier::Origin::Adopt { id: id.clone(), mark: *mark },
    }
}

// --- [OBSERVATION]

pub(crate) async fn find_supplied<T: Resource>(supplier: &dyn Supplier<T>, recorded: Option<&ObjectReference>, declared: Option<&str>) -> Result<Option<Observation<T>>, ProviderError> {
    match (recorded, declared) {
        (Some(object), _) => supplier.recorded(object).await,
        (None, Some(id)) => supplier.read(Lookup::Id(id)).await,
        (None, None) => Ok(None),
    }
}

pub(crate) fn review<T>(origin: &Origin, recorded: Option<&ObjectReference>, found: &Observation<T>, differing: impl IntoIterator<Item = String>) -> Result<BTreeSet<String>, String> {
    let differing = differing.into_iter().collect::<BTreeSet<_>>();
    let refusal = match origin {
        Origin::Create | Origin::Adopt { .. } => None,
        Origin::Existing(_) if !differing.is_empty() => Some(format!("differs from its declaration in {}", differing.iter().map(|field| format!("`{field}`")).format(", "))),
        Origin::Existing(_) => (!found.is_ready()).then(|| "is not ready".to_owned()),
    };
    refusal.map_or(Ok(()), |state| Err(format!("{state}, and `existing` never changes it. `adopt` takes it over")))?;
    let unsettled = [("object", recorded.is_none()), ("ready", !found.is_ready())].into_iter().filter(|(_, is_due)| *is_due);
    Ok(differing.into_iter().chain(unsettled.map(|(field, _)| field.to_owned())).collect())
}

// --- [STEPS]

impl Snapshot {
    pub(crate) async fn obtain<'input, T: Resource>(
        &self,
        supplier: &dyn Supplier<T>,
        declared: &Origin,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<(ObjectReference, Observation<T>), DeploymentError>,
        change: impl FnOnce(&Observation<T>) -> Result<Option<T::Change<'input>>, DeploymentError>,
    ) -> Result<(ObjectReference, Observation<T>), DeploymentError> {
        let current = self.acquired(&step.change.address, declared, Some(supplier.provider()))?;
        let (object, found) = step.obtain(supplier, &native_origin(declared), current, create).await?;
        let found = match change(&found)?.filter(|_| object.owner.is_some()) {
            Some(change) => step.change(supplier, &object, change, None).await?,
            None => found,
        };
        Ok((object, found))
    }
}

pub(crate) fn acquired<K: resources::Resource<Infrastructure, Outputs = Supplied<Details>>, Details>(
    step: &Step<'_, Infrastructure, DeploymentError>,
    object: ObjectReference,
    origin: &Origin,
    details: Details,
) -> Outputs<Infrastructure> {
    Outputs::of::<K>(Supplied::new(step.record.outputs_of::<K>(), object, origin, details))
}

pub(crate) async fn withdraw<T: Resource>(step: &mut Step<'_, Infrastructure, DeploymentError>, supplier: &dyn Supplier<T>, object: &ObjectReference, is_adopted: bool) -> Result<(), DeploymentError> {
    let withdrawn = if is_adopted { step.release(supplier, object).await } else { step.remove(supplier, object).await };
    Ok(withdrawn?)
}
