use zirbana_document::Document;
use zirbana_plan::StateUnit;
use zirbana_state::Holder;

use crate::host::{Run, printed, store};
use crate::{DeploymentError, Printed};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn unlock(run: &mut Run, document: &Document, unit: &StateUnit) -> Result<(), DeploymentError> {
    let Some(state) = &document.state else { return Err(DeploymentError::FileState { backend: document.backend.clone() }) };
    let held = run.bounded(async || Ok::<_, DeploymentError>(store(&document.backend, state).await?.unlock(unit.clone()).await?)).await?;
    let report = match held {
        Some(Holder { user, host: computer, engine, command, started }) => format!(
            "lock {unit}: removed\n  user: {user}\n  host: {computer}\n  \
             engine: {engine}\n  command: {command}\n  started: {started}\n"
        ),
        None => format!("lock {unit}: absent\n"),
    };
    printed(Printed::Lock, report.as_bytes())
}
