//! `zirbana emit`: prints the document a definition produces.

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Read as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use itertools::Either;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use zirbana_document::{Document, DocumentError};
use zirbana_types::{Owner, ProcessReference, Refusal, Row, Subject, Thing};

use crate::{EngineError, Operation};

/// The document a definition wrote, as its bytes, with the site of each record of it a builder of the declaring package returned: the record's path of
/// keys and indexes, and the file and line of the writer's call that built it (decision 451).
pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    sites: Vec<(Vec<Value>, PathBuf, NonZero<u32>)>,
    /// Each app's file of its resources the run kept, in the order of the apps.
    pub(crate) files: Vec<PathBuf>,
}

impl Written {
    /// `refusals` of the document as the engine's refusal of it, naming the site of the record nearest the subject the first refusal names: the record
    /// that repeats a duplicate's subject, and the record that holds the subject of any other, the backend's own where no record holds it.
    pub(crate) fn refused(&self, refusals: NEVec<Refusal>) -> EngineError {
        let path = match refusals.first() {
            Refusal::Duplicate { subject, by: _ } => self.holders(subject).pop(),
            Refusal::Unresolved { subject, names: _, within: _ } | Refusal::Unhonored { subject, field: _, by: _ } => self.holders(subject).into_iter().next(),
            Refusal::Cycle { daemon } => self.holders(&Subject::from(daemon)).into_iter().next(),
            Refusal::Value { rule: _, found: _ } => None,
        };
        self.nearest(&path.unwrap_or_default(), DocumentError::Rules(refusals))
    }

    /// The path of each record that holds `subject` in the document, in the document's order: `local`, or each record its identity opens.
    fn holders(&self, subject: &Subject) -> Vec<Vec<Value>> {
        let identity = match subject {
            Subject::Local => return vec![vec![Value::from("local")]],
            Subject::Thing { kind, name } => format!("{kind}:{name}"),
            Subject::Zone(zone) | Subject::Row(Row::Route { zone, subdomain: _, path: _ }) => zone.to_string(),
            Subject::Owner(Owner::App { app, key: _ })
            | Subject::Variable { app, name: _ }
            | Subject::Process(ProcessReference { app, process: _ })
            | Subject::Row(Row::Place { thing: Thing::Process(ProcessReference { app, process: _ }) } | Row::Set { app }) => app.to_string(),
            Subject::Row(Row::Place { thing: Thing::Container(id) }) => id.to_string(),
            Subject::Row(Row::Place { thing: Thing::Daemon(id) }) => id.to_string(),
            Subject::Row(Row::Place { thing: Thing::Instance(id) }) => id.to_string(),
            // The backend and its queue are the document's own, and a port, a daemon's program, a secret, the store's config, and a part's word are held
            // by no record of their own.
            Subject::Backend
            | Subject::Owner(Owner::Backend { name: _ })
            | Subject::Port(_)
            | Subject::Program(_)
            | Subject::Secret(_)
            | Subject::Config { project: _, config: _ }
            | Subject::Row(Row::Place { thing: Thing::Part(_) }) => return Vec::new(),
        };
        match serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&self.bytes)) {
            Ok(document) => Node::found(&document, &identity),
            Err(unread) => {
                tracing::debug!(error = %Report::new(unread), %identity, "the document read as no records to find an identity in");
                Vec::new()
            }
        }
    }

    /// `source` naming the site nearest `refused`: the longest path of a site that `refused` is under.
    fn nearest(&self, refused: &[Value], source: DocumentError) -> EngineError {
        let nearest = self.sites.iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        EngineError::Refused { source, written: nearest.map(|(_, written, line)| (written.clone(), *line)) }
    }
}

/// A JSON document read for the records it holds: each by its fields, and a text kept for the `id` of one to be read.
#[derive(Deserialize)]
#[serde(untagged)]
enum Node {
    Text(String),
    List(Vec<Self>),
    Record(BTreeMap<String, Self>),
    Other(IgnoredAny),
}

impl Node {
    /// The path under this node of each record whose `id` is `identity`, in the order its lists hold them.
    fn found(&self, identity: &str) -> Vec<Vec<Value>> {
        let children = match self {
            Self::Record(fields) if matches!(fields.get("id"), Some(Self::Text(id)) if id == identity) => return vec![Vec::new()],
            Self::Record(fields) => Either::Left(fields.iter().map(|(key, item)| (Value::from(key.as_str()), item))),
            Self::List(items) => Either::Right(items.iter().enumerate().map(|(index, item)| (Value::from(index), item))),
            Self::Text(_) | Self::Other(_) => return Vec::new(),
        };
        children.flat_map(|(step, item)| item.found(identity).into_iter().map(move |path| iter::once(step.clone()).chain(path).collect())).collect()
    }
}

/// Runs the definition in this directory and checks the document it wrote, returning it as written beside its decoding.
///
/// The directory holds one definition, in TypeScript or in Python, and one holding none or both is refused naming both files (decision 521). Its runtime
/// starts with no stdin and its stdout as the engine's stderr, so whatever the definition and its own processes print reaches stderr, and the runner writes
/// its backend alone as `document.json`, with `written.json` beside it, into a fresh folder named in `ZIRBANA_OUTDIR`, which the engine reads once the
/// definition exited with status 0 (decision 517), and which goes with whatever the definition wrote into it once the run ends, whatever its outcome.
/// `written.json` holds the path of each record a builder of the declaring package returned, with the file and line of the writer's call that built it: a
/// refused document names the nearest of those its refused path or the subject of its first refusal is under, and a map that is absent or unread names
/// none.
pub(crate) fn emitted() -> Result<(Written, Document), EngineError> {
    // Each language a definition is written in: the file in the directory a command runs in that holds it, the program, with the arguments before that file,
    // that runs it through the runner its declaring package holds, and the caller's settings of that program the run leaves out, since each can keep the
    // runner from reading the definition as a writer runs it or reporting its throw as the writer's runtime does: type stripping turned off, the
    // definition's folder off the module path, or an interactive prompt after a throw (decision 518).
    const LANGUAGES: [(&str, &str, &[&str], &[&str]); 2] = [
        ("backend.ts", "node", &["--input-type=module", "--eval", r#"await import("zirbana/definition")"#], &["NODE_OPTIONS"]),
        ("backend.py", "python3", &["-m", "zirbana.definition"], &["PYTHONSAFEPATH", "PYTHONINSPECT"]),
    ];
    let [typescript, python] = LANGUAGES.map(|language| fs_err::exists(language.0).map(|held| (language, held)));
    let (file, program, arguments, settings) = match [typescript?, python?] {
        [(language, true), (_, false)] | [(_, false), (language, true)] => language,
        held @ ([(_, false), (_, false)] | [(_, true), (_, true)]) => return Err(EngineError::Definitions(held.map(|((file, _, _, _), held)| (file, held)))),
    };
    fs_err::File::open(file).and_then(|mut opened| opened.read(&mut [0])).map_err(|source| EngineError::Io { operation: Operation::Read, source })?;
    let folder = TempDir::with_prefix("zirbana-")?;
    settings
        .iter()
        .fold(&mut Command::new(program), |command, setting| command.env_remove(setting))
        .env("ZIRBANA_OUTDIR", folder.path())
        .args(arguments)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()
        .map_err(|source| EngineError::Io { operation: Operation::Start(program), source })?
        .exit_ok()
        .map_err(|source| EngineError::Failed { definition: file, source })?;
    let bytes = fs_err::read(folder.path().join("document.json")).map_err(|source| if source.kind() == ErrorKind::NotFound { EngineError::Unwritten(file) } else { source.into() })?;
    // A map no file holds, which a runtime that writes none leaves, or one no list of sites spells whole, names no line.
    let sites = fs_err::read(folder.path().join("written.json"))
        .map_err(serde_json::Error::io)
        .and_then(|map| {
            let mut json = serde_json::Deserializer::from_slice(&map);
            serde_path_to_error::deserialize(&mut json).map_err(serde_path_to_error::Error::into_inner).and_then(|sites| json.end().map(|()| sites))
        })
        .unwrap_or_else(|unread| {
            tracing::debug!(error = %Report::new(unread), "the definition's run wrote no map of where its records were written");
            Vec::new()
        });
    let written = Written { bytes, sites, files: Vec::new() };
    let decoded = zirbana_document::decoded(&written.bytes).map_err(|source| match source {
        DocumentError::Shape(error) => {
            let refused = error
                .path()
                .iter()
                .map_while(|segment| match segment {
                    Segment::Seq { index } => Some(Value::from(*index)),
                    Segment::Map { key } | Segment::Enum { variant: key } => Some(Value::from(key.as_str())),
                    Segment::Unknown => None,
                })
                .collect::<Vec<_>>();
            written.nearest(&refused, DocumentError::Shape(error))
        }
        DocumentError::Rules(refusals) => written.refused(refusals),
    })?;
    Ok((Written { files: crate::resources::kept(&decoded, &written.bytes)?, ..written }, decoded))
}

/// Prints the document the definition in this directory declares, unchanged, once it is checked.
pub(crate) fn run() -> Result<(), EngineError> { crate::printed("the document", &emitted()?.0.bytes) }
