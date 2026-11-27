use zirbana_store::{Holder, Unit, r2, unlocked};

use super::emit::emitted;
use crate::error::{EngineError, Unbucketed};
use crate::host::{Host, printed, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(unit: &Unit, host: &Host) -> Result<(), EngineError> {
    let (_, document) = emitted(&host.home.home)?;
    document.bucketed().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Filed })?;
    let token = host.cloudflare_token.as_ref().ok_or_else(|| EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless })?;
    let held = runtime()?.block_on(async { unlocked(&r2(document.backend, token).await?, unit.clone()).await })?;
    let report = match held {
        Some(Holder { user, host: computer, engine, command, started }) => format!(
            "lock {unit}: removed\n  user: {user}\n  host: {computer}\n  \
             engine: {engine}\n  command: {command}\n  started: {started}\n"
        ),
        None => format!("lock {unit}: absent\n"),
    };
    printed("the lock", report.as_bytes())
}
