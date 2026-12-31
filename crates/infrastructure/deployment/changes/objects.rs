use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana::reference::Origin;
use zirbana_accounts::{ObjectReference, Observation, Resource, Supplier};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::resources;

use crate::DeploymentError;
use crate::state::work::{Infrastructure, Supplied};

// --- [OPERATIONS] ----------------------------------------------------------------------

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

pub(crate) fn acquired<K: resources::Resource<Infrastructure, Outputs = Supplied<Details>>, Details>(
    step: &Step<'_, Infrastructure, DeploymentError>,
    object: ObjectReference,
    origin: &Origin,
    details: Details,
) -> Outputs<Infrastructure> {
    Outputs::of::<K>(Supplied::new(step.outputs_of::<K>(), object, origin, details))
}

pub(crate) async fn withdraw<T: Resource>(step: &mut Step<'_, Infrastructure, DeploymentError>, supplier: &dyn Supplier<T>, object: &ObjectReference, is_adopted: bool) -> Result<(), DeploymentError> {
    let withdrawn = if is_adopted { step.release(supplier, object).await } else { step.remove(supplier, object).await };
    Ok(withdrawn?)
}
