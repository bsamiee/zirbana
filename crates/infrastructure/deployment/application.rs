use std::collections::BTreeSet;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use zirbana::names::Name;
use zirbana_docker::projects::{Observation, plan::Policy};

use crate::host::ownership::Component;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod artifacts;
pub(crate) mod builders;
pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod copies;
pub(crate) mod generated_files;
pub(crate) mod image;
pub(crate) mod observation;
pub(crate) mod pods;
pub(crate) mod runtime;
pub(crate) mod sources;
pub(crate) mod task;
pub(crate) mod workloads;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn launching(observed: &Observation, serving: BTreeSet<String>) -> Policy {
    let restarting = observed.containers.iter().filter(|held| held.has_ended() && !held.is_completed()).map(|held| held.id.clone()).collect();
    Policy { serving, restarting, keeps_undeclared: true, admits_foreign_endpoints: true, .. }
}

pub(crate) fn application(held: &ContainerSummary) -> Option<Name> {
    match Component::read(held.labels.as_ref())? {
        Component::Process { process, .. } => Some(process.app.into()),
        Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
    }
}

pub(crate) const fn is_over(held: &ContainerSummary) -> bool { matches!(held.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD)) }
