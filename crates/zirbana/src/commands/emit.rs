//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, Read as _, Write as _};
use std::process::Command;

use crate::{DEFINITION, EngineError, Operation};

/// Runs the definition in this directory, checks the document it printed, and prints that document unchanged.
///
/// Node's stdout is the engine's stderr, so whatever the definition and its own processes write there reaches stderr, and its default export
/// alone reaches the engine, through the pipe Node holds as stdin.
pub(crate) fn run() -> Result<(), EngineError> {
    const NODE: &str = "node";
    const PRINT: &str = concat!(
        r#"import { Socket } from "node:net"; "#,
        "const definition = await import(`./${process.argv[1]}`); ",
        r#"if (!Object.is(definition["module.exports"], definition.default)) await new Promise((done, failed) => "#,
        r#"new Socket({ fd: 0, readable: false, writable: true }).on("error", failed).end(JSON.stringify(definition.default) ?? "", done));"#,
    );
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::File::open(DEFINITION).and_then(|mut file| file.read(&mut [0])).map_err(failed(Operation::Read))?;
    let (mut printed, mut node) = io::pipe()
        .and_then(|(printed, written)| {
            Command::new(NODE)
                .env_remove("NODE_OPTIONS")
                .args(["--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", "--input-type=module", "--eval", PRINT, DEFINITION])
                .stdin(written)
                .stdout(io::stderr())
                .spawn()
                .map(|node| (printed, node))
        })
        .map_err(failed(Operation::Start(NODE)))?;
    let mut document = Vec::new();
    printed.read_to_end(&mut document).and_then(|_| node.wait()).map_err(failed(Operation::Read))?.exit_ok()?;
    (!document.is_empty()).ok_or(EngineError::Unprinted)?;
    zirbana_document::decoded(&document)?;
    let mut stdout = io::stdout().lock();
    crate::unread(try {
        stdout.write_all(&document)?;
        stdout.flush()?
    })
    .map_err(failed(Operation::Print))
}
