use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use clap::ValueEnum;
use itertools::Itertools;
use tempfile::TempDir;
use tokio::io::stderr;
use tokio::task::spawn_blocking;
use tokio_util::io::InspectWriter;
use zirbana::decoding;
use zirbana::diagnostics::{Diagnostic, Position, SourceMap};
use zirbana::{Document, DocumentError};
use zirbana_build::Edit;
use zirbana_filesystem::existing;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{self, ExitStatus};

use self::reads::Reads;
use crate::host::{DefinitionSource, Host, Run};
use crate::{Classified, DeploymentError, FailureClass, during};

// --- [MODULES] -------------------------------------------------------------------------

pub mod disclosure;
mod language;
mod reads;
pub mod starter;
pub mod target;
pub(crate) mod values;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Definition {
    bytes: Arc<[u8]>,
    document: Document,
    positions: SourceMap,
    reads: Option<Reads>,
}

impl Definition {
    pub async fn load(run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        match &host.definition {
            DefinitionSource::Project => Self::evaluate(run, host).await,
            DefinitionSource::Document(bytes) => Self::compile(Arc::clone(bytes), SourceMap::default(), None),
        }
    }

    async fn evaluate(run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        let language = run.bounded(async || Language::detect(&host.root).await).await?;
        let output = TempDir::new().map_err(during("create a folder for the definition's output"))?;
        let ended = Self::start(run, host, language, output.path()).await;
        let host = host.clone();
        let reading = spawn_blocking(move || {
            let definition = ended.and_then(|()| Self::read(&host, language, output.path()));
            DeploymentError::cleaned(definition, output.close().map_err(during("remove the definition's output folder")))
        });
        reading.await.map_err(io::Error::from)?
    }

    async fn start(run: &Run, host: &Host, language: Language, output: &Path) -> Result<(), DeploymentError> {
        let runtime = language.runtime();
        let _building = run.bounded(async || runtime.ready(host).await).await?;
        let mut evaluator = (runtime.evaluator)(output);
        evaluator.current_dir(&host.root).env("PATH", &host.path);
        let faults = Mutex::new(Capture::default());
        let record = |bytes: &[u8]| faults.lock().push(bytes);
        let console = Console::new(InspectWriter::new(stderr(), record), InspectWriter::new(stderr(), record));
        let status = process::run(evaluator, Some(console), Duration::ZERO, run.interrupted())
            .await
            .map_err(|source| DeploymentError::reported(FailureClass::Unavailable, source).during("evaluate the definition"))?
            .map_err(|cancel| run.ended(cancel))?;
        (status == ExitStatus::Exited(0)).ok_or_else(|| EvaluationError::Failed { language, status, stderr: String::from_utf8_lossy_owned(faults.into_inner().finish().into()) }.into())
    }

    fn read(host: &Host, language: Language, output: &Path) -> Result<Self, DeploymentError> {
        let document = read_output(language, output, "document.json", Ok)?;
        let positions = read_output(language, output, "positions.json", |bytes| decoding::read::<SourceMap>(&bytes))?;
        let reads = read_output(language, output, "reads.json", |bytes| decoding::read::<Reads>(&bytes))?;
        Self::compile(document.into(), positions, Some(reads.with_packages(host, language)))
    }

    fn compile(bytes: Arc<[u8]>, positions: SourceMap, reads: Option<Reads>) -> Result<Self, DeploymentError> {
        let stated = Document::decode(&bytes).map_err(|source| EvaluationError::Malformed { position: positions.shape(&source).cloned(), source })?;
        let document = stated.compile().map_err(|DocumentError { document, refusals }| positions.locate(&document, None, refusals))?;
        Ok(Self { bytes, document, positions, reads })
    }

    pub const fn document(&self) -> &Document { &self.document }
    pub fn into_document(self) -> Document { self.document }
    pub fn bytes(&self) -> &[u8] { &self.bytes }
    pub fn reads(&self) -> impl Iterator<Item = &Path> { self.reads.iter().flat_map(|reads| &reads.paths).map(PathBuf::as_path) }

    pub fn is_affected_by<'edits>(&self, edits: &'edits BTreeMap<PathBuf, Edit>) -> Option<&'edits Path> {
        let reads = self.reads.as_ref()?;
        edits.iter().find(|&(path, edit)| reads.is_affected_by(path, *edit)).map(|(path, _)| path.as_path())
    }

    pub(crate) const fn positions(&self) -> &SourceMap { &self.positions }

    pub(crate) fn with_document(&self, document: &Document) -> Result<Self, DeploymentError> { Self::compile(serde_json::to_vec(document)?.into(), self.positions.clone(), self.reads.clone()) }
}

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
}

impl Classified for EvaluationError {
    fn class(&self) -> FailureClass { FailureClass::Refused }

    fn diagnostics(&self) -> Vec<Diagnostic<String>> {
        match self {
            Self::Failed { stderr, .. } if !stderr.is_empty() => vec![Diagnostic { message: stderr.trim_end().to_owned(), position: None, related: Vec::new() }],
            Self::Malformed { source, position } => vec![Diagnostic { message: source.to_string(), position: position.clone(), related: Vec::new() }],
            Self::Missing | Self::Ambiguous { .. } | Self::Failed { .. } | Self::Unwritten { .. } | Self::Unreadable { .. } => Vec::new(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl DefinitionSource {
    pub(crate) async fn root(&self, folder: &Path) -> Result<Option<PathBuf>, DeploymentError> {
        match self {
            Self::Project => Language::project_at(folder).await.map(|(root, language)| language.map(|_| root)),
            Self::Document(_) => Ok(Some(folder.to_owned())),
        }
    }
}

fn unread(source: io::Error) -> DeploymentError { DeploymentError::from(source).during("read the definition") }

fn read_output<T>(language: Language, output: &Path, file: &'static str, decode: impl FnOnce(Vec<u8>) -> Result<T, serde_path_to_error::Error<serde_json::Error>>) -> Result<T, DeploymentError> {
    let bytes = existing(fs_err::read(output.join(file))).map_err(unread)?.ok_or(EvaluationError::Unwritten { language, file })?;
    Ok(decode(bytes).map_err(|source| EvaluationError::Unreadable { language, file, source })?)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use language::Language;
pub(crate) use language::install;
