use zirbana::environment::Environment;
use zirbana::project::Document;
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Evidence, Limits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn observed(environment: &Environment) -> Evidence {
    let limits = Limits { available: true, cpus: Some(8), memory_bytes: Some(8 * 1024_u64.pow(3)), gpus: Some(1), disk_bytes: Some(80 * 1024_u64.pow(3)), ..Limits::default() };
    Evidence { machines: environment.machines.iter().map(|machine| (machine.id.name().clone(), limits.clone())).collect(), ..Evidence::default() }
}

pub fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, PlanError> {
    let intent = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    intent.schedule(document, environment, Change::default(), evidence).solve(microlp::SolveOptions::default())
}
