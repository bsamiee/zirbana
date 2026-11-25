//! `zirbana emit`: prints the document a definition produces.

use core::num::NonZero;
use std::io::{self, Read as _};
use std::os::fd::AsRawFd as _;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use serde_json::error::Category;
use serde_path_to_error::Segment;
use zirbana_document::{Document, DocumentError};

use crate::{DEFINITION, EngineError, Operation};

/// Runs the definition in this directory and checks the document it printed, returning its bytes beside their decoding.
///
/// Node's stdout is the engine's stderr, so whatever the definition and its own processes write there reaches stderr, and its default export
/// alone reaches the engine, through the pipe Node holds as stdin.
///
/// Beside that pipe, Node inherits a second one under the descriptor `ZIRBANA_WRITTEN` names, and the script writes there first, and closes, the path of
/// each record of the export a builder of the declaring package returned, with the file and line of the call that built it, which the kernel's `written`
/// holds on the record. A refused document names the nearest of those its refused path is under, and a definition that wrote none is refused as before.
///
/// Node writes to a pipe on macOS without waiting for its reader and exits on an uncaught error without draining what it queued, its own report
/// of that error included, so the script reports the error itself and exits once stdout, then that report, has reached the pipe.
pub(crate) fn emitted() -> Result<(Vec<u8>, Document), EngineError> {
    const NODE: &str = "node";
    const PRINT: &str = concat!(
        r#"import { Socket } from "node:net"; import { closeSync, writeSync } from "node:fs"; import { relative } from "node:path"; "#,
        r#"import { fileURLToPath } from "node:url"; import { inspect } from "node:util"; "#,
        r#"process.on("uncaughtException", (error) => process.stdout.write("", () => process.stderr.write(`${inspect(error)}\n`, () => process.exit(1)))); "#,
        "const definition = await import(`./${process.argv[1]}`); ",
        r#"if (!Object.is(definition["module.exports"], definition.default)) { const printed = JSON.stringify(definition.default) ?? ""; "#,
        r#"const [kept, written] = [Error.prepareStackTrace, Symbol.for("zirbana.written")]; Error.prepareStackTrace = (_, frames) => frames; "#,
        r#"const placed = (value, path) => typeof value !== "object" || value === null ? [] : [value[written]?.stack?.[2]].flatMap((frame) => frame?.getFileName() "#,
        r#"? [[path, relative(".", frame.getFileName().startsWith("file:") ? fileURLToPath(frame.getFileName()) : frame.getFileName()), frame.getLineNumber()]] : []) "#,
        r#".concat(Object.entries(value).flatMap(([key, item]) => placed(item, [...path, Array.isArray(value) ? Number(key) : key]))); "#,
        r#"const sites = Number(process.env.ZIRBANA_WRITTEN); writeSync(sites, JSON.stringify(placed(definition.default, []))); closeSync(sites); "#,
        r#"Error.prepareStackTrace = kept; "#,
        r#"await new Promise((done, failed) => new Socket({ fd: 0, readable: false, writable: true }).on("error", failed).end(printed, done)); }"#,
    );
    let failed = |operation| move |source| EngineError::Io { operation, source };
    fs_err::File::open(DEFINITION).and_then(|mut file| file.read(&mut [0])).map_err(failed(Operation::Read))?;
    let (mut listed, mut printed, mut node) = io::pipe()
        .and_then(|(printed, written)| {
            let (listed, listing) = io::pipe()?;
            let inherited = rustix::io::dup(&listing)?;
            Command::new(NODE)
                .env_remove("NODE_OPTIONS")
                .env("ZIRBANA_WRITTEN", inherited.as_raw_fd().to_string())
                .args(["--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", "--input-type=module", "--eval", PRINT, DEFINITION])
                .stdin(written)
                .stdout(io::stderr())
                .spawn()
                .map(|node| (listed, printed, node))
        })
        .map_err(failed(Operation::Start(NODE)))?;
    let (mut placed, mut document) = (Vec::new(), Vec::new());
    listed.read_to_end(&mut placed).and_then(|_| printed.read_to_end(&mut document)).and_then(|_| node.wait()).map_err(failed(Operation::Read))?.exit_ok()?;
    (!document.is_empty()).ok_or(EngineError::Unprinted)?;
    let decoded = zirbana_document::decoded(&document).map_err(|source| {
        let refused = match &source {
            DocumentError::Shape(error) => error.path().iter().map_while(|segment| match segment {
                Segment::Seq { index } => Some(Value::from(*index)),
                Segment::Map { key } | Segment::Enum { variant: key } => Some(Value::from(key.as_str())),
                Segment::Unknown => None,
            }),
            DocumentError::Rules(_) => return EngineError::Refused { source, written: None },
        }
        .collect::<Vec<_>>();
        // An empty list of sites, which a runtime or a package that writes none leaves, or one no list of sites spells, names no line.
        let sites = match serde_path_to_error::deserialize::<_, Vec<(Vec<Value>, PathBuf, NonZero<u32>)>>(&mut serde_json::Deserializer::from_slice(&placed)) {
            Ok(sites) => sites,
            Err(unread) => match unread.into_inner().classify() {
                Category::Eof | Category::Syntax | Category::Data | Category::Io => Vec::new(),
            },
        };
        let nearest = sites.into_iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        EngineError::Refused { source, written: nearest.map(|(_, file, line)| (file, line)) }
    })?;
    Ok((document, decoded))
}

/// Prints the document the definition in this directory prints, unchanged, once it is checked.
pub(crate) fn run() -> Result<(), EngineError> { crate::printed("the document", &emitted()?.0) }
