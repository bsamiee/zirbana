use std::error::Report;

use zirbana_document::Document;
use zirbana_plan::StateUnit;
use zirbana_state::Holder;

use crate::host::{Host, Run, printed, store};
use crate::{DeploymentError, Printed, Unbucketed};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn unlock(run: &mut Run, document: &Document, unit: &StateUnit, host: &Host) -> Result<(), DeploymentError> {
    document.bucketed().ok_or_else(|| DeploymentError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Filed })?;
    let token = host.cloudflare(&document.backend)?;
    let held = run.bounded(async || Ok::<_, DeploymentError>(store(&document.backend, token).await?.unlock(unit.clone()).await?)).await?;
    let report = match held {
        Some(Ok(Holder { user, host: computer, engine, command, started })) => format!(
            "lock {unit}: removed\n  user: {user}\n  host: {computer}\n  \
             engine: {engine}\n  command: {command}\n  started: {started}\n"
        ),
        Some(Err(unread)) => format!("lock {unit}: removed\n  holder: {}\n", Report::new(unread)),
        None => format!("lock {unit}: absent\n"),
    };
    printed(Printed::Lock, report.as_bytes())
}
