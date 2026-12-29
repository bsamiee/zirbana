use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use clap::ValueEnum;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Deserialize;
use tempfile::TempDir;
use tokio::io::stderr;
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio_util::io::InspectWriter;
use zirbana::decoding;
use zirbana::diagnostics::{Diagnostic, Position, SourceMap};
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project};
use zirbana_build::Edit;
use zirbana_build::ecosystems::is_manifest;
use zirbana_filesystem::existing;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{self, ExitStatus, Streams};

use crate::host::{Host, Run};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod configuration;
pub mod disclosure;
mod language;
pub mod target;
pub(crate) mod values;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DOCUMENT]

#[derive(derive_more::Debug, Clone, Default)]
pub enum Source {
    #[default]
    Project,
    #[debug("Document")]
    Document(Arc<[u8]>),
}

impl Source {
    pub(crate) async fn root(&self, folder: &Path) -> Result<Option<PathBuf>, DeploymentError> {
        match self {
            Self::Project => Language::project_at(folder).await.map(|(root, language)| language.map(|_| root)),
            Self::Document(_) => Ok(Some(folder.to_owned())),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Coverage {
    Lookups,
    Reads,
    Partial,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reads {
    paths: BTreeSet<PathBuf>,
    coverage: Coverage,
}

impl Reads {
    fn in_project(self, root: &Path) -> Self {
        let is_repository = |folder: &&Path| [".git", ".jj"].iter().any(|store| fs_err::exists(folder.join(store)).unwrap_or(false));
        let workspace = root.ancestors().find(is_repository).unwrap_or(root);
        let entries = root.ancestors().take_while(|folder| folder.starts_with(workspace)).flat_map(fs_err::read_dir).flatten().flatten();
        let manifests = entries.map(|entry| entry.path()).filter(|path| is_manifest(path));
        let relative = |path: PathBuf| match path.strip_prefix(root) {
            Ok(inside) => inside.to_owned(),
            Err(_) => path,
        };
        Self { paths: self.paths.into_iter().chain(manifests).map(relative).collect(), ..self }
    }

    fn is_affected_by(&self, path: &Path, edit: Edit) -> bool {
        match (self.coverage, edit) {
            (Coverage::Partial, Edit::Created | Edit::Modified | Edit::Removed) | (Coverage::Reads, Edit::Created | Edit::Removed) => true,
            (Coverage::Lookups | Coverage::Reads, Edit::Modified) => self.paths.contains(path),
            (Coverage::Lookups, Edit::Created | Edit::Removed) => path.ancestors().any(|place| self.paths.contains(place)) || path.parent() == Some(Path::new("")) && is_manifest(path),
        }
    }
}

#[derive(Debug)]
pub struct Definition {
    bytes: Arc<[u8]>,
    project: Project,
    positions: SourceMap,
    reads: Option<Reads>,
}

impl Definition {
    // --- [EVALUATION]

    pub async fn load(run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        match &host.definition {
            Source::Project => Self::evaluate(run, host).await,
            Source::Document(bytes) => Ok(Self::compile(Arc::clone(bytes), SourceMap::default(), None)?),
        }
    }

    async fn evaluate(run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        let language = run.bounded(async || Language::detect(&host.root).await).await?;
        let output = TempDir::new().map_err(|source| DeploymentError::from(source).during("create a folder for the definition's output"))?;
        let ended = Self::start(run, host, language, output.path()).await;
        let root = host.root.clone();
        let reading = spawn_blocking(move || {
            let definition = ended.and_then(|()| Self::read(&root, language, output.path()));
            DeploymentError::cleaned(definition, output.close().map_err(|source| DeploymentError::from(source).during("remove the definition's output folder")))
        });
        reading.await.map_err(io::Error::from)?
    }

    async fn start(run: &Run, host: &Host, language: Language, output: &Path) -> Result<(), DeploymentError> {
        let mut command = Command::new(language.runtime().program);
        language.configure(command.current_dir(&host.root).env("PATH", &host.path), output);
        let lock = async || (language.runtime().lock)(host.root.clone()).await.map_err(|source| DeploymentError::from(source).during("wait for another evaluation of the definition"));
        let _evaluating = run.bounded(lock).await?;
        let faults = Mutex::new(Capture::default());
        let record = |bytes: &[u8]| faults.lock().push(bytes);
        let streams = Streams::Copied { input: None, stdout: &mut InspectWriter::new(stderr(), record), stderr: &mut InspectWriter::new(stderr(), record) };
        let status = process::run(command, streams, Duration::ZERO, run.interrupted())
            .await
            .map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source).during("evaluate the definition"))?
            .map_err(|cancel| run.ended(cancel))?;
        match status {
            ExitStatus::Exited(0) => Ok(()),
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => Err(EvaluationError::Failed { language, status, stderr: String::from_utf8_lossy_owned(faults.into_inner().finish().into()) }.into()),
        }
    }

    fn read(root: &Path, language: Language, output: &Path) -> Result<Self, DeploymentError> {
        let document = read_output(language, output, "document.json", Ok)?;
        let positions = read_output(language, output, "positions.json", |bytes| decoding::read::<SourceMap>(&bytes))?;
        let reads = read_output(language, output, "reads.json", |bytes| decoding::read::<Reads>(&bytes))?;
        Ok(Self::compile(document.into(), positions, Some(reads.in_project(root)))?)
    }

    fn compile(bytes: Arc<[u8]>, positions: SourceMap, reads: Option<Reads>) -> Result<Self, EvaluationError> {
        let project = Project::from_json(&bytes).map_err(|error| match error {
            DocumentError::Shape(source) => EvaluationError::Malformed { position: positions.shape(&source).cloned(), source },
            DocumentError::Rules { document, refusals } => EvaluationError::Refused(positions.locate(&document, None, refusals)),
        })?;
        Ok(Self { bytes, project, positions, reads })
    }

    // --- [CONTENT]

    #[must_use]
    pub const fn document(&self) -> &Document { self.project.document() }

    #[must_use]
    pub fn into_document(self) -> Document { self.project.into_document() }

    #[must_use]
    pub fn bytes(&self) -> &[u8] { &self.bytes }

    pub fn value(&self) -> Result<serde_json::Value, DeploymentError> { Ok(decoding::read(&self.bytes)?) }

    // --- [EDITS]

    pub fn reads(&self) -> impl Iterator<Item = &Path> { self.reads.iter().flat_map(|reads| &reads.paths).map(PathBuf::as_path) }

    #[must_use]
    pub fn is_affected_by<'edits>(&self, edits: &'edits BTreeMap<PathBuf, Edit>) -> Option<&'edits Path> {
        let reads = self.reads.as_ref()?;
        edits.iter().find(|&(path, edit)| reads.is_affected_by(path, *edit)).map(|(path, _)| path.as_path())
    }

    // --- [POSITIONS]

    pub(crate) const fn positions(&self) -> &SourceMap { &self.positions }

    #[must_use]
    pub fn with_source(&self, error: DeploymentError) -> DeploymentError { self.with_source_in(error, None) }

    pub(crate) fn with_source_in(&self, error: DeploymentError, environment: Option<&Name>) -> DeploymentError { locate_error(error, self.document(), &self.positions, environment) }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EvaluationError {
    #[error("no definition ({}) was found for this directory", Language::value_variants().iter().format(" or "))]
    Missing,
    #[error("`{}` holds both {}. Keep the definition in one file", folder.display(), languages.iter().format(" and "))]
    Ambiguous { folder: PathBuf, languages: Vec<Language> },
    #[error("definition {language} failed: `{}` {status}", language.runtime().program)]
    Failed { language: Language, status: ExitStatus, stderr: String },
    #[error("definition {language} ended before its evaluator wrote `{file}`")]
    Unwritten { language: Language, file: &'static str },
    #[error("the evaluator of definition {language} wrote a `{file}` this engine cannot read")]
    Unreadable { language: Language, file: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("this engine refuses the document of the definition{}", position.iter().format_with("", |site, out| out(&format_args!(", written at {site}"))))]
    Malformed { source: serde_path_to_error::Error<serde_json::Error>, position: Option<Position> },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Diagnostic>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unread(source: io::Error) -> DeploymentError { DeploymentError::from(source).during("read the definition") }

fn read_output<T>(language: Language, output: &Path, file: &'static str, decode: impl FnOnce(Vec<u8>) -> Result<T, serde_path_to_error::Error<serde_json::Error>>) -> Result<T, DeploymentError> {
    let bytes = existing(fs_err::read(output.join(file))).map_err(unread)?.ok_or(EvaluationError::Unwritten { language, file })?;
    Ok(decode(bytes).map_err(|source| EvaluationError::Unreadable { language, file, source })?)
}

pub(crate) fn locate_error(error: DeploymentError, document: &Document, positions: &SourceMap, within: Option<&Name>) -> DeploymentError {
    error.map_leaves(within, &|leaf, within| match leaf {
        DeploymentError::Refused { refusals, environment } => {
            let environment = environment.as_ref().or(within).and_then(|name| document.environment(name));
            EvaluationError::Refused(positions.locate(document, environment, refusals)).into()
        }
        DeploymentError::PartialPlan(mut plan) => {
            plan.map_failures(|failure, environment| locate_error(failure, document, positions, Some(environment)));
            DeploymentError::PartialPlan(plan)
        }
        leaf => leaf,
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use language::Language;
pub(crate) use language::{Evaluator, install};
