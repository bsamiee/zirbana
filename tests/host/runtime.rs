mod interruption;
mod readiness;
mod services;
mod session;
mod stores;
use zirbana_deployment::DeploymentError;

const BUSYBOX: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

fn cause<E: core::error::Error + 'static>(failure: &DeploymentError) -> Option<&E> {
    match failure {
        DeploymentError::At { source, .. } => cause(source),
        DeploymentError::Foreign(foreign) => foreign.downcast_ref(),
        _ => None,
    }
}
