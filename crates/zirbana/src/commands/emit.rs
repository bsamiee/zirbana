//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};

use crate::{EngineError, Operation};

/// Runs the definition in this directory, checks the document it printed, and prints that document unchanged.
pub(crate) fn run() -> Result<(), EngineError> {
    const DEFINITION: &str = "backend.ts";
    const PRINT: &str = r#"import { pathToFileURL } from "node:url"; const definition = await import(pathToFileURL(process.argv[1]).href); process.stdout.write(JSON.stringify(definition.default));"#;
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::metadata(DEFINITION).map_err(failed(Operation::Read))?;
    let output = Command::new("node").args(["--input-type=module", "--eval", PRINT, DEFINITION]).stdin(Stdio::null()).stderr(Stdio::inherit()).output().map_err(failed(Operation::Start))?;
    let document = output.status.success().then_some(output.stdout).ok_or(EngineError::Failed { status: output.status })?;
    zirbana_types::decoded(&document).map_err(|source| EngineError::Refused { source })?;
    io::stdout().lock().write_all(&document).map_err(failed(Operation::Print))
}
