use core::num::NonZero;

use zirbana_drivers::supervisor::{On, answered};
use zirbana_types::{Ready, Scope};

use crate::error::EngineError;
use crate::host::{SYSTEM, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), EngineError> { Ok(runtime()?.block_on(answered(On::Here(SYSTEM), scope, name, ready))?) }
