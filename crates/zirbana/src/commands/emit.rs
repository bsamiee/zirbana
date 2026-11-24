//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};

use crate::{EngineError, Operation};

/// Runs the definition in this directory, checks the document it printed, and prints that document unchanged.
pub(crate) fn run() -> Result<(), EngineError> {
    const DEFINITION: &str = "backend.ts";
    const NODE: &str = "node";
    const PRINT: &str = concat!(
        "const write = process.stdout.write.bind(process.stdout); ",
        "process.stdout.write = process.stderr.write.bind(process.stderr); ",
        "const definition = await import(`./${process.argv[1]}`); ",
        r#"if (!("module.exports" in definition)) write(JSON.stringify(definition.default) ?? "");"#,
    );
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::read(DEFINITION).map_err(failed(Operation::Read))?;
    let document = Command::new(NODE)
        .args(["--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", "--input-type=module", "--eval", PRINT, DEFINITION])
        .stderr(Stdio::inherit())
        .output()
        .map_err(failed(Operation::Start(NODE)))?
        .exit_ok()?
        .stdout;
    (!document.is_empty()).ok_or(EngineError::Unprinted)?;
    zirbana_types::decoded(&document)?;
    let mut stdout = io::stdout().lock();
    crate::unread(stdout.write_all(&document).and_then(|()| stdout.flush())).map_err(failed(Operation::Print))
}
