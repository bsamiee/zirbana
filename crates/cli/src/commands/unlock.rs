use std::error::Report;

use zirbana_plan::StateUnit;
use zirbana_state::Holder;

use super::bootstrap::r2;
use crate::error::{EngineError, Printed, Unbucketed};
use crate::host::{Host, printed, ran};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(invoked: &'static str, unit: &StateUnit, host: &Host) -> Result<(), EngineError> {
    let held = ran(invoked, host, async |run, _, document| {
        document.bucketed().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Filed })?;
        let token = host.cloudflare_token.as_ref().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless })?;
        run.bounded(async move || Ok(r2(document.backend, token).await?.unlock(unit.clone()).await?)).await
    })?;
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
