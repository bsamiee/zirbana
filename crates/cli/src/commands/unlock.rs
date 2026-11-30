use std::error::Report;

use zirbana_plan::StateUnit;
use zirbana_state::{Holder, unlocked};

use super::bootstrap::r2;
use super::emit::emitted;
use crate::error::{EngineError, Printed, Unbucketed};
use crate::host::{Host, printed, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(unit: &StateUnit, host: &Host) -> Result<(), EngineError> {
    let (_, document) = emitted(&host.home.home)?;
    document.bucketed().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Filed })?;
    let token = host.cloudflare_token.as_ref().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless })?;
    let held = runtime()?.block_on(async { Ok::<_, EngineError>(unlocked(&r2(document.backend, token).await?, unit.clone()).await?) })?;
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
