use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use itertools::Either;
use nonempty_collections::NEVec;
use rustix::io::Errno;
use rustix::process::{Pid, RawPid, getuid, test_kill_process};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use zirbana_document::{Document, DocumentError, Environment};
use zirbana_types::{Id, Kind, Owner, ProcessReference, Refusal, Row, Subject, Thing, ZoneId, read, reserved};

use crate::error::{EngineError, Found, Operation};
use crate::host::printed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize)]
enum Key {
    #[serde(rename = "id")]
    Id,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Step {
    Index(usize),
    Key(String),
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(untagged)]
enum Field {
    Id(Key),
    Other(String),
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
    Record(BTreeMap<Field, Self>),
    Identity(Identity),
    Other(IgnoredAny),
}

impl Node {
    fn held(&self, subject: &Subject) -> Vec<Vec<Step>> {
        let holder = match subject {
            Subject::Local => return reserved(Kind::Environment).map(|local| vec![Step::Key(local.to_owned())]).into_iter().collect(),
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
        self.found(&holder)
    }

    fn found(&self, holder: &Subject) -> Vec<Vec<Step>> {
        let children = match self {
            Self::Record(fields)
                if let Some(Self::Identity(id)) = fields.get(&Field::Id(Key::Id))
                    && Subject::from(id) == *holder =>
                return vec![vec![]],
            Self::Record(fields) => Either::Left(fields.iter().filter_map(|(field, item)| match field {
                Field::Other(key) => Some((Step::Key(key.clone()), item)),
                Field::Id(Key::Id) => None,
            })),
            Self::List(items) => Either::Right(items.iter().enumerate().map(|(index, item)| (Step::Index(index), item))),
            Self::Identity(_) | Self::Other(IgnoredAny) => return Vec::new(),
        };
        children.flat_map(|(step, item)| item.found(holder).into_iter().map(move |path| iter::chain([step.clone()], path).collect())).collect()
    }
}

pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    sites: Vec<(Vec<Step>, PathBuf, NonZero<u32>)>,
    pub(crate) files: Vec<PathBuf>,
}

impl Written {
    pub(crate) fn refused(&self, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> EngineError {
        let node = match read::<Node>(&self.bytes) {
            Ok(node) => node,
            Err(unread) => {
                tracing::debug!(error = %Report::new(unread), "the document read as no records to find a refused subject in");
                Node::Other(IgnoredAny)
            }
        };
        let stated = environment.map_or(Subject::Local, |named| Subject::from(&named.id));
        let (holders, within) = match refusals.first() {
            Refusal::Duplicate { subject, by } => {
                let single = by.iter().next().filter(|_| by.len() == NonZero::<usize>::MIN);
                (node.held(subject).into_iter().rev().collect(), single)
            }
            Refusal::Unresolved { subject, names: _, within } => (node.held(subject), Some(&**within)),
            Refusal::Unhonored { subject, field: _, by: _ } => (node.held(subject), None),
            Refusal::Cycle { daemon } => (node.held(&Subject::from(daemon)), None),
            Refusal::Value { rule: _, found: _ } => (Vec::new(), None),
        };
        let scope = node.held(within.unwrap_or(&stated)).into_iter().next();
        let holder = holders.iter().find(|path| scope.as_ref().is_some_and(|prefix| path.starts_with(prefix))).or_else(|| holders.first());
        self.nearest(holder.map_or_default(Vec::as_slice), DocumentError::Rules(refusals))
    }

    fn nearest(&self, refused: &[Step], source: DocumentError) -> EngineError {
        let nearest = self.sites.iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        EngineError::Refused { source, written: nearest.map(|(_, written, line)| (written.clone(), *line)) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn emitted(home: &Path) -> Result<(Written, Document), EngineError> {
    const LANGUAGES: [(&str, &str, &[&str], &[&str]); 2] = [
        ("backend.ts", "node", &["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_RUNNER ?? "zirbana/definition")"#], &["NODE_OPTIONS"]),
        ("backend.py", "python3", &["-m", "zirbana.definition"], &["PYTHONSAFEPATH", "PYTHONINSPECT"]),
    ];
    const RUN: &str = "zirbana-";
    let [typescript, python] = LANGUAGES.map(|language| fs_err::exists(language.0).map(|held| (language, held)));
    let (file, program, arguments, settings) = match [typescript?, python?] {
        [(language, true), (_, false)] | [(_, false), (language, true)] => language,
        [(stated, both), (other, _)] => {
            let found = if both { Found::Both } else { Found::Neither };
            return Err(EngineError::Definitions { found, typescript: stated.0, python: other.0 });
        }
    };
    fs_err::File::open(file).and_then(|mut opened| opened.read(&mut [0])).map_err(|source| EngineError::Io { operation: Operation::Read, source })?;
    let own = getuid().as_raw();
    fs_err::read_dir(tempfile::env::temp_dir())?.try_for_each(|entry| {
        let entry = entry?;
        let name = entry.file_name();
        let engine = name.to_str().and_then(|text| text.strip_prefix(RUN)?.split_once('-')).map(|(pid, _)| pid.parse::<RawPid>());
        let stale = match engine {
            Some(Ok(raw)) => Pid::from_raw(raw).is_some_and(|pid| test_kill_process(pid) == Err(Errno::SRCH)),
            Some(Err(ParseIntError { .. })) | None => false,
        };
        let owned = stale.then(|| entry.metadata()).transpose().map(|metadata| metadata.is_some_and(|held| held.is_dir() && held.uid() == own));
        let removed = owned.and_then(|mine| mine.then(|| entry.path()).map_or(Ok(()), fs_err::remove_dir_all));
        removed.or_else(|unremoved| (unremoved.kind() == ErrorKind::NotFound).ok_or(unremoved))
    })?;
    let folder = TempDir::with_prefix(format!("{RUN}{}-", process::id()))?;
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
    let document = folder.path().join("document.json");
    let bytes = fs_err::read(document).map_err(|source| if source.kind() == ErrorKind::NotFound { EngineError::Unwritten(file) } else { source.into() })?;
    let sites = match fs_err::read(folder.path().join("written.json")).map(|map| read(&map)) {
        Ok(Ok(sites)) => sites,
        Ok(Err(undecoded)) => {
            tracing::debug!(error = %Report::new(undecoded), "the definition's run wrote a map of its records' sites this engine cannot read");
            Vec::new()
        }
        Err(unread) => {
            tracing::debug!(error = %Report::new(unread), "the definition's run wrote no map of its records' sites");
            Vec::new()
        }
    };
    let written = Written { bytes, sites, files: Vec::new() };
    let decoded = zirbana_document::decoded(&written.bytes).map_err(|source| match source {
        DocumentError::Shape(error) => {
            let refused = error
                .path()
                .iter()
                .map_while(|segment| match segment {
                    Segment::Seq { index } => Some(Step::Index(*index)),
                    Segment::Map { key } | Segment::Enum { variant: key } => Some(Step::Key(key.clone())),
                    Segment::Unknown => None,
                })
                .collect::<Vec<_>>();
            written.nearest(&refused, DocumentError::Shape(error))
        }
        DocumentError::Rules(refusals) => written.refused(None, refusals),
    })?;
    Ok((Written { files: crate::resources::kept(&decoded, &written.bytes, home)?, ..written }, decoded))
}

pub(crate) fn run(home: &Path) -> Result<(), EngineError> { printed("the document", &emitted(home)?.0.bytes) }
