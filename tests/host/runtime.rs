mod interruption;
mod readiness;
mod services;
mod session;
mod stores;
use zirbana_deployment::DeploymentError;

fn cause<E: core::error::Error + 'static>(failure: &DeploymentError) -> Option<&E> {
    match failure {
        DeploymentError::At { source, .. } => cause(source),
        DeploymentError::Foreign(foreign) => foreign.downcast_ref(),
        _ => None,
    }
}
