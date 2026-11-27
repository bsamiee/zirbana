use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use itertools::Either;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use zirbana_document::{Document, DocumentError};
use zirbana_types::{Id, Kind, Owner, ProcessReference, Refusal, Row, Subject, Thing, ZoneId};

use crate::{EngineError, Operation};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    sites: Vec<(Vec<Value>, PathBuf, NonZero<u32>)>,
    pub(crate) files: Vec<PathBuf>,
}

impl Written {
    pub(crate) fn refused(&self, refusals: NEVec<Refusal>) -> EngineError {
        let path = match refusals.first() {
            Refusal::Duplicate { subject, by: _ } => self.holders(subject).pop(),
            Refusal::Unresolved { subject, names: _, within: _ } | Refusal::Unhonored { subject, field: _, by: _ } => self.holders(subject).into_iter().next(),
            Refusal::Cycle { daemon } => self.holders(&Subject::from(daemon)).into_iter().next(),
            Refusal::Value { rule: _, found: _ } => None,
        };
        self.nearest(&path.unwrap_or_default(), DocumentError::Rules(refusals))
    }

    fn holders(&self, subject: &Subject) -> Vec<Vec<Value>> {
        let holder = match subject {
            Subject::Local => return vec![vec![Value::from("local")]],
            Subject::Thing { kind: _, name: _ } => subject.clone(),
            Subject::Zone(zone) | Subject::Row(Row::Route { zone, subdomain: _, path: _ }) => Subject::from(zone),
            Subject::Owner(Owner::App { app, key: _ })
            | Subject::Variable { app, name: _ }
            | Subject::Process(ProcessReference { app, process: _ })
            | Subject::Row(Row::Place { thing: Thing::Process(ProcessReference { app, process: _ }) } | Row::Set { app }) => Subject::from(app),
            Subject::Row(Row::Place { thing: Thing::Container(id) }) => Subject::from(id),
            Subject::Row(Row::Place { thing: Thing::Daemon(id) }) => Subject::from(id),
            Subject::Row(Row::Place { thing: Thing::Instance(id) }) => Subject::from(id),
            Subject::Backend
            | Subject::Owner(Owner::Backend { name: _ })
            | Subject::Port(_)
            | Subject::Folder(_)
            | Subject::Program(_)
            | Subject::Image(_)
            | Subject::Registry(_)
            | Subject::Secret(_)
            | Subject::Config { project: _, config: _ }
            | Subject::Row(Row::Place { thing: Thing::Part(_) }) => return Vec::new(),
        };
        match serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&self.bytes)) {
            Ok(document) => Node::found(&document, &holder),
            Err(unread) => {
                tracing::debug!(error = %Report::new(unread), %holder, "the document read as no records to find an identity in");
                Vec::new()
            }
        }
    }

    fn nearest(&self, refused: &[Value], source: DocumentError) -> EngineError {
        let nearest = self.sites.iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        EngineError::Refused { source, written: nearest.map(|(_, written, line)| (written.clone(), *line)) }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Identity {
    App(Id<{ Kind::App }>),
    Container(Id<{ Kind::Container }>),
    Daemon(Id<{ Kind::Daemon }>),
    Machine(Id<{ Kind::Machine }>),
    Environment(Id<{ Kind::Environment }>),
    Instance(Id<{ Kind::Instance }>),
    Zone(ZoneId),
}

impl From<&Identity> for Subject {
    fn from(value: &Identity) -> Self {
        match value {
            Identity::App(id) => Self::from(id),
            Identity::Container(id) => Self::from(id),
            Identity::Daemon(id) => Self::from(id),
            Identity::Machine(id) => Self::from(id),
            Identity::Environment(id) => Self::from(id),
            Identity::Instance(id) => Self::from(id),
            Identity::Zone(zone) => Self::from(zone),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Node {
    List(Vec<Self>),
    Record {
        id: Option<Identity>,
        #[serde(flatten)]
        fields: BTreeMap<String, Self>,
    },
    Other(IgnoredAny),
}

impl Node {
    fn found(&self, holder: &Subject) -> Vec<Vec<Value>> {
        let children = match self {
            Self::Record { id: Some(id), fields: _ } if Subject::from(id) == *holder => return vec![Vec::new()],
            Self::Record { id: _, fields } => Either::Left(fields.iter().map(|(key, item)| (Value::from(key.as_str()), item))),
            Self::List(items) => Either::Right(items.iter().enumerate().map(|(index, item)| (Value::from(index), item))),
            Self::Other(IgnoredAny) => return Vec::new(),
        };
        children.flat_map(|(step, item)| item.found(holder).into_iter().map(move |path| iter::once(step.clone()).chain(path).collect())).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn emitted(home: &Path) -> Result<(Written, Document), EngineError> {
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
    Ok((Written { files: crate::resources::kept(&decoded, &written.bytes, home)?, ..written }, decoded))
}

pub(crate) fn run(home: &Path) -> Result<(), EngineError> { crate::printed("the document", &emitted(home)?.0.bytes) }
