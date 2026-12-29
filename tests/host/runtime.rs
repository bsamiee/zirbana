use zirbana_deployment::DeploymentError;

// --- [MODULES] -------------------------------------------------------------------------

mod interruption;
mod readiness;
mod services;
mod session;
mod stores;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cause<E: core::error::Error + 'static>(failure: &DeploymentError) -> Option<&E> {
    match failure {
        DeploymentError::At { source, .. } | DeploymentError::During { source, .. } => cause(source),
        DeploymentError::Shared(source) => cause(source),
        DeploymentError::Failed(errors) => errors.iter().find_map(cause),
        DeploymentError::Foreign(foreign) => foreign.downcast_ref(),
        _ => None,
    }
}
