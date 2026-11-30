use std::error::Report;

use zirbana_document::Document;
use zirbana_plan::StateUnit;
use zirbana_state::Holder;

use crate::bootstrap::r2;
use crate::host::{Host, Run, printed};
use crate::{DeploymentError, Printed, Unbucketed};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn unlock(run: &mut Run, document: &Document, unit: &StateUnit, host: &Host) -> Result<(), DeploymentError> {
    let held = {
        document.bucketed().ok_or_else(|| DeploymentError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Filed })?;
        let token = host.cloudflare_token.as_ref().ok_or_else(|| DeploymentError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless })?;
        run.bounded(async move || Ok::<_, DeploymentError>(r2(document.backend.clone(), token).await?.unlock(unit.clone()).await?)).await?
    };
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
