use core::num::NonZero;

use zirbana_document::{Ready, SYSTEM, Scope};
use zirbana_supervisor::{Endpoint, answered};

use crate::error::EngineError;
use crate::host::runtime;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), EngineError> { Ok(runtime()?.block_on(answered(Endpoint::Here(SYSTEM), scope, name, ready))?) }
