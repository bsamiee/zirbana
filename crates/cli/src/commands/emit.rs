//! `zirbana emit`: prints the document a definition produces.

use core::num::NonZero;
use std::io::{self, ErrorKind, Read as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;
use serde_json::error::Category;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use zirbana_document::{Document, DocumentError};

use crate::{EngineError, Operation};

/// Runs the definition in this directory and checks the document it wrote, returning its bytes beside their decoding.
///
/// The directory holds one definition, in TypeScript or in Python, and one holding none or both is refused naming both files (decision 521). Its runtime
/// starts with no stdin and its stdout as the engine's stderr, so whatever the definition and its own processes print reaches stderr, and the runner writes
/// its backend alone as `document.json`, with `written.json` beside it, into a fresh folder named in `ZIRBANA_OUTDIR`, which the engine reads once the
/// definition exited with status 0 (decision 517), and which goes with whatever the definition wrote into it once the run ends, whatever its outcome.
/// `written.json` holds the path of each record a builder of the declaring package returned, with the file and line of the writer's call that built it: a
/// refused document names the nearest of those its refused path is under, and a map that is absent or unread names none.
pub(crate) fn emitted() -> Result<(Vec<u8>, Document), EngineError> {
    // Each language a definition is written in: the file in the directory a command runs in that holds it, the program, with the arguments before that file,
    // that runs it through the runner its declaring package holds, and the caller's setting of that program the run leaves out, since it can keep the
    // runner from reading the definition as a writer runs it: type stripping turned off, or the definition's folder off the module path (decision 518).
    const LANGUAGES: [(&str, &str, &[&str], &str); 2] = [
        ("backend.ts", "node", &["--input-type=module", "--eval", r#"await import("zirbana/definition")"#], "NODE_OPTIONS"),
        ("backend.py", "python3", &["-m", "zirbana.definition"], "PYTHONSAFEPATH"),
    ];
    let [typescript, python] = LANGUAGES.map(|language| fs_err::exists(language.0).map(|held| (language, held)));
    let (file, program, arguments, setting) = match [typescript?, python?] {
        [(language, true), (_, false)] | [(_, false), (language, true)] => language,
        held @ ([(_, false), (_, false)] | [(_, true), (_, true)]) => return Err(EngineError::Definitions(held.map(|((file, _, _, _), held)| (file, held)))),
    };
    fs_err::File::open(file).and_then(|mut opened| opened.read(&mut [0])).map_err(|source| EngineError::Io { operation: Operation::Read, source })?;
    let folder = TempDir::with_prefix("zirbana-")?;
    Command::new(program)
        .env_remove(setting)
        .env("ZIRBANA_OUTDIR", folder.path())
        .args(arguments)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()
        .map_err(|source| EngineError::Io { operation: Operation::Start(program), source })?
        .exit_ok()
        .map_err(|source| EngineError::Failed { definition: file, source })?;
    let document = fs_err::read(folder.path().join("document.json")).map_err(|source| if source.kind() == ErrorKind::NotFound { EngineError::Unwritten(file) } else { source.into() })?;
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
        // A map no file holds, which a runtime that writes none leaves, or one no list of sites spells, names no line.
        let placed = fs_err::read(folder.path().join("written.json")).map_err(serde_json::Error::io).and_then(|placed| {
            serde_path_to_error::deserialize::<_, Vec<(Vec<Value>, PathBuf, NonZero<u32>)>>(&mut serde_json::Deserializer::from_slice(&placed)).map_err(serde_path_to_error::Error::into_inner)
        });
        let sites = match placed {
            Ok(sites) => sites,
            Err(unread) => match unread.classify() {
                Category::Eof | Category::Syntax | Category::Data | Category::Io => Vec::new(),
            },
        };
        let nearest = sites.into_iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        EngineError::Refused { source, written: nearest.map(|(_, written, line)| (written, line)) }
    })?;
    Ok((document, decoded))
}

/// Prints the document the definition in this directory declares, unchanged, once it is checked.
pub(crate) fn run() -> Result<(), EngineError> { crate::printed("the document", &emitted()?.0) }
