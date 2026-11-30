use core::num::NonZero;

use zirbana_deployment::DeploymentError;
use zirbana_document::{Ready, SYSTEM, Scope};
use zirbana_supervisor::{Endpoint, answered};

use crate::host::runtime;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> { Ok(runtime()?.block_on(answered(Endpoint::Here(SYSTEM), scope, name, ready))?) }
