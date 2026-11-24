//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, ErrorKind, Write as _};
use std::process::{Command, Output, Stdio};

use crate::{EngineError, Operation};

/// File Node imports as the definition, whose default export is the backend.
pub(crate) const DEFINITION: &str = "backend.ts";

/// Runs the definition in this directory, checks the document it printed, and prints that document unchanged.
pub(crate) fn run() -> Result<(), EngineError> {
    const NODE: [&str; 2] = ["--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", "--input-type=module"];
    const PRINT: &str = r#"process.stdout.write(JSON.stringify((await import(`./${process.argv[1]}`)).default) ?? "");"#;
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::metadata(DEFINITION).map_err(failed(Operation::Read))?;
    match Command::new("node").args(NODE).args(["--eval", PRINT, DEFINITION]).stderr(Stdio::inherit()).output().map_err(failed(Operation::Start))? {
        Output { status, stdout: _, stderr: _ } if !status.success() => Err(EngineError::Failed { status }),
        Output { status: _, stdout, stderr: _ } if stdout.is_empty() => Err(EngineError::Unprinted),
        Output { status: _, stdout, stderr: _ } => {
            zirbana_types::decoded(&stdout).map_err(|source| EngineError::Refused { source })?;
            io::stdout().write_all(&stdout).and_then(|()| io::stdout().flush()).or_else(|source| (source.kind() == ErrorKind::BrokenPipe).then_some(()).ok_or_else(|| failed(Operation::Print)(source)))
        }
    }
}
