//! `zirbana emit`: prints the document a definition produces.

use std::io::{self, Read as _};
use std::process::Command;

use zirbana_document::Document;

use crate::{DEFINITION, EngineError, Operation};

/// Runs the definition in this directory and checks the document it printed, returning its bytes beside their decoding.
///
/// Node's stdout is the engine's stderr, so whatever the definition and its own processes write there reaches stderr, and its default export
/// alone reaches the engine, through the pipe Node holds as stdin.
///
/// Node writes to a pipe on macOS without waiting for its reader and exits on an uncaught error without draining what it queued, its own report
/// of that error included, so the script reports the error itself and exits once stdout, then that report, has reached the pipe.
pub(crate) fn emitted() -> Result<(Vec<u8>, Document), EngineError> {
    const NODE: &str = "node";
    const PRINT: &str = concat!(
        r#"import { Socket } from "node:net"; import { inspect } from "node:util"; "#,
        r#"process.on("uncaughtException", (error) => process.stdout.write("", () => process.stderr.write(`${inspect(error)}\n`, () => process.exit(1)))); "#,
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
    let decoded = zirbana_document::decoded(&document)?;
    Ok((document, decoded))
}

/// Prints the document the definition in this directory prints, unchanged, once it is checked.
pub(crate) fn run() -> Result<(), EngineError> { crate::printed("the document", &emitted()?.0) }
