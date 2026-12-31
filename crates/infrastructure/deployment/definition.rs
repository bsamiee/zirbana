use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use clap::ValueEnum;
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::stderr;
use tokio::task::spawn_blocking;
use tokio_util::io::InspectWriter;
use zirbana::decoding;
use zirbana::diagnostics::{Diagnostic, Position, SourceMap};
use zirbana::errors::grouped;
use zirbana::overrides::{Binding, DataOwner, ExternalEndpoint, Override, SchemaAuthority};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana::resource::connection::Property;
use zirbana::{Document, DocumentError, Project};
use zirbana_build::Edit;
use zirbana_filesystem::existing;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{self, ExitStatus};

use self::reads::Reads;
use crate::host::ownership::checkout;
use crate::host::paths::EngineHome;
use crate::host::{DefinitionSource, Host, Run};
use crate::state::Snapshot;
use crate::state::checkouts::{BranchedDatabase, recorded};
use crate::{Classified, DeploymentError, FailureClass, during};

// --- [MODULES] -------------------------------------------------------------------------

pub mod disclosure;
mod language;
mod reads;
pub mod starter;
pub mod target;
pub(crate) mod values;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

impl DefinitionSource {
    pub(crate) async fn root(&self, folder: &Path) -> Result<Option<PathBuf>, DeploymentError> {
        match self {
            Self::Project => Language::project_at(folder).await.map(|(root, language)| language.map(|_| root)),
            Self::Document(_) => Ok(Some(folder.to_owned())),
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
        match status {
            ExitStatus::Exited(0) => Ok(()),
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => Err(EvaluationError::Failed { language, status, stderr: String::from_utf8_lossy_owned(faults.into_inner().finish().into()) }.into()),
        }
    }

    fn read(host: &Host, language: Language, output: &Path) -> Result<Self, DeploymentError> {
        let document = read_output(language, output, "document.json", Ok)?;
        let positions = read_output(language, output, "positions.json", |bytes| decoding::read::<SourceMap>(&bytes))?;
        let reads = read_output(language, output, "reads.json", |bytes| decoding::read::<Reads>(&bytes))?;
        Self::compile(document.into(), positions, Some(reads.with_packages(host, language)))
    }

    fn compile(bytes: Arc<[u8]>, positions: SourceMap, reads: Option<Reads>) -> Result<Self, DeploymentError> {
        let project = Project::from_json(&bytes).map_err(|error| match error {
            DocumentError::Shape(source) => EvaluationError::Malformed { position: positions.shape(&source).cloned(), source }.into(),
            DocumentError::Rules { document, refusals } => DeploymentError::from(positions.locate(&document, None, refusals)),
        })?;
        Ok(Self { bytes, project, positions, reads })
    }

    // --- [CONTENT]

    pub const fn document(&self) -> &Document { self.project.document() }

    pub fn into_document(self) -> Document { self.project.into_document() }

    pub fn bytes(&self) -> &[u8] { &self.bytes }

    pub fn value(&self) -> Result<Value, DeploymentError> { Ok(decoding::read(&self.bytes)?) }

    // --- [CHECKOUTS]

    pub(crate) async fn bound(&self, host: &Host) -> Result<Option<Self>, DeploymentError> {
        let document = self.document();
        let state = recorded(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).await?;
        let Some(bound) = branched(document, &state) else { return Ok(None) };
        Self::compile(serde_json::to_vec(&bound)?.into(), self.positions.clone(), self.reads.clone()).map(Some)
    }

    // --- [EDITS]

    pub fn reads(&self) -> impl Iterator<Item = &Path> { self.reads.iter().flat_map(|reads| &reads.paths).map(PathBuf::as_path) }

    pub fn is_affected_by<'edits>(&self, edits: &'edits BTreeMap<PathBuf, Edit>) -> Option<&'edits Path> {
        let reads = self.reads.as_ref()?;
        edits.iter().find(|&(path, edit)| reads.is_affected_by(path, *edit)).map(|(path, _)| path.as_path())
    }

    // --- [POSITIONS]

    pub(crate) const fn positions(&self) -> &SourceMap { &self.positions }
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

pub(crate) fn branched(document: &Document, state: &Snapshot) -> Option<Document> {
    let now = Timestamp::now();
    let (current, ended): (Vec<_>, Vec<_>) = state.branched_databases().partition(|(_, database)| database.expires.is_none_or(|expires| expires > now));
    ended.into_iter().for_each(|(owner, BranchedDatabase { environment, .. })| {
        tracing::warn!(%owner, "its branch has ended, so a server of this checkout holds it. `zirbana copy {environment} --replace` starts it from another");
    });
    (!current.is_empty()).then(|| bind(document, current))
}

pub(crate) fn bind<'bound>(document: &Document, databases: impl IntoIterator<Item = (&'bound Address, &'bound BranchedDatabase)>) -> Document {
    let bindings = databases.into_iter().filter_map(|(owner, BranchedDatabase { url, environment, .. })| {
        let [Segment::App(app), Segment::Database(key)] = owner.segments() else { return None };
        let owner = DataOwner::Environment(EnvironmentAddress { backend: document.backend.clone(), environment: environment.0.clone().into() });
        let endpoint = ExternalEndpoint { fields: BTreeMap::from([(Property::Url, url.clone().into())]), owner, schema: SchemaAuthority::Reconcile, .. };
        Some((Id::<{ Kind::App }>::from(app.clone()), [(key.clone(), Binding::Endpoint(endpoint))]))
    });
    let (mut bindings, mut bound) = (grouped::<_, _, BTreeMap<_, _>>(bindings), document.clone());
    let overrides = &mut bound.local.environment.overrides;
    overrides.iter_mut().for_each(|stated| stated.resources.extend(bindings.remove(&stated.app).unwrap_or_default()));
    overrides.extend(bindings.into_iter().map(|(app, resources)| Override { app, resources, .. }));
    bound
}

fn unread(source: io::Error) -> DeploymentError { DeploymentError::from(source).during("read the definition") }

fn read_output<T>(language: Language, output: &Path, file: &'static str, decode: impl FnOnce(Vec<u8>) -> Result<T, serde_path_to_error::Error<serde_json::Error>>) -> Result<T, DeploymentError> {
    let bytes = existing(fs_err::read(output.join(file))).map_err(unread)?.ok_or(EvaluationError::Unwritten { language, file })?;
    Ok(decode(bytes).map_err(|source| EvaluationError::Unreadable { language, file, source })?)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use language::Language;
pub(crate) use language::install;
