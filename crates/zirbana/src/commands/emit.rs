//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, Read as _, Write as _};
use std::process::{Command, Stdio};

use crate::{DEFINITION, EngineError, Operation};

/// Runs the definition in this directory, checks the document it printed, and prints that document unchanged.
pub(crate) fn run() -> Result<(), EngineError> {
    const NODE: &str = "node";
    const PRINT: &str = concat!(
        "const write = process.stdout.write.bind(process.stdout); ",
        "process.stdout.write = process.stderr.write.bind(process.stderr); ",
        "const definition = await import(`./${process.argv[1]}`); ",
        r#"if (!("module.exports" in definition)) write(JSON.stringify(definition.default) ?? "");"#,
    );
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::File::open(DEFINITION).and_then(|mut file| file.read(&mut [0])).map_err(failed(Operation::Read))?;
    let document = Command::new(NODE)
        .env_remove("NODE_OPTIONS")
        .args(["--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", "--input-type=module", "--eval", PRINT, DEFINITION])
        .stderr(Stdio::inherit())
        .output()
        .map_err(failed(Operation::Start(NODE)))?
        .exit_ok()?
        .stdout;
    (!document.is_empty()).ok_or(EngineError::Unprinted)?;
    zirbana_types::decoded(&document)?;
    let mut stdout = io::stdout().lock();
    crate::unread(try {
        stdout.write_all(&document)?;
        stdout.flush()?
    })
    .map_err(failed(Operation::Print))
}
