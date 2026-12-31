use core::future::ready;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::app::source::{self, ImageDigest};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_build::{Development, Reaction, VariableName, WorkingTree};
use zirbana_filesystem::locks::Lock;

use super::cleanup::discard_builds;
use super::environment::{Inputs, Lease, LocalEnvironment};
use crate::DeploymentError;
use crate::application::image::Runnable;
use crate::application::sources::{BuildValues, Sources};
use crate::containers::pinned;
use crate::services::postgres::schemas::SchemaInputs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARTIFACTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Artifact {
    pub app: Id<{ Kind::App }>,
    pub reaction: Reaction,
}

impl Artifact {
    pub(super) fn of(document: &Document, process: &ProcessReference) -> Option<Self> {
        let develops = document.process(process)?.develop.is_some();
        Some(Self { app: process.app.clone(), reaction: if develops { Reaction::Reload } else { Reaction::Restart } })
    }

    pub(super) fn address(&self) -> Address { Address::from(&self.app).child(Segment::Artifacts) }
}

// --- [FILES]

#[derive(Default)]
pub(super) struct Files {
    pub(super) revision: Option<String>,
    pub(super) schemas: SchemaInputs,
    pub(super) unread: BTreeMap<Address, DeploymentError>,
    pub(super) sources: BTreeMap<Artifact, Arc<Source>>,
}

pub(super) struct Source {
    pub(super) digest: Option<Digest>,
    pub(super) tasks: BTreeMap<Address, String>,
    pub(super) written: Arc<[PathBuf]>,
    work: Result<Work, DeploymentError>,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool { (&self.digest, &self.tasks) == (&other.digest, &other.tasks) }
}

enum Work {
    Image(ImageDigest),
    Build { development: Box<Development>, secrets: BTreeMap<VariableName, SecretSlice<u8>> },
}

// --- [BUILDS]

pub(super) struct Prepared {
    image: Runnable,
    _archives: Option<Lock>,
}

#[derive(Clone)]
pub(super) struct Build {
    pub(super) source: Arc<Source>,
    pub(super) outcome: Option<Result<Arc<Prepared>, DeploymentError>>,
    pub(super) superseded: CancellationToken,
}

impl PartialEq for Build {
    fn eq(&self, other: &Self) -> bool { self.source == other.source && self.outcome.as_ref().map(Result::is_ok) == other.outcome.as_ref().map(Result::is_ok) }
}

impl Build {
    pub(super) fn new(source: &Arc<Source>) -> Self { Self { source: Arc::clone(source), outcome: source.work.as_ref().err().cloned().map(Err), superseded: CancellationToken::new() } }

    pub(super) fn image(&self) -> Option<&Runnable> { Some(&self.outcome.as_ref()?.as_ref().ok()?.image) }

    pub(super) fn refusal(&self) -> Option<&DeploymentError> { self.outcome.as_ref()?.as_ref().err() }

    pub(super) fn holds_for(&self, source: &Source) -> bool { source.digest.is_some() && source.digest == self.source.digest && !self.refusal().is_some_and(|failure| failure.class().is_transient()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name(tree: &WorkingTree) -> String { tree.tree().to_hex_with_len(9).to_string() }

impl LocalEnvironment<'_> {
    pub(super) fn image<'inputs>(&self, inputs: &'inputs Inputs, process: &ProcessReference) -> Option<(&'inputs Build, &'inputs Runnable)> {
        let build = inputs.builds.get(&Artifact::of(self.document, process)?)?;
        Some((build, build.image()?))
    }

    // --- [READING]

    pub(super) async fn files(&self, tree: impl Future<Output = Result<WorkingTree, DeploymentError>>) -> Result<Files, DeploymentError> {
        let files = self.schemas().await;
        let reading = (!self.selection.selected.processes.is_empty()).then(async || {
            let tree = tree.await?;
            Ok::<_, DeploymentError>((name(&tree), self.sources(tree).await?))
        });
        let (revision, sources) = OptionFuture::from(reading).await.transpose()?.unzip();
        Ok(Files { revision, sources: sources.unwrap_or_default(), ..files })
    }

    async fn sources(&self, tree: WorkingTree) -> Result<BTreeMap<Artifact, Arc<Source>>, DeploymentError> {
        let Lease { docker, daemon, .. } = self.leased()?;
        let values = self.apps().map(|app| (app, BuildValues::resolve(self.values(), app, |app| self.app_values(app, &self.recorded)))).collect::<Vec<_>>();
        let resolved = values.iter().filter_map(|(app, values)| Some((*app, values.as_ref().ok()?))).collect::<Vec<_>>();
        let sources = Sources::open(self, &resolved, ready(Ok(tree.clone()))).await?;
        let reading = values.iter().map(async |(app, values)| {
            let writing = async {
                let values = values.as_ref().map_err(Clone::clone)?;
                let is_read = self.connections.is_none() && !matches!(app.source, source::Source::Image(_));
                let written = if is_read { sources.write(&self.document.apps, app, values).await? } else { Vec::new() };
                Ok::<_, DeploymentError>((values, Arc::<[PathBuf]>::from(written)))
            };
            let written = writing.await;
            let processes = self.selection.selected.processes.iter().map(|run| &run.process).filter(|process| process.app == app.id);
            let artifacts = processes.filter_map(|process| Some((Artifact::of(self.document, process)?, process))).collect::<BTreeMap<_, _>>();
            let reading = artifacts.into_iter().map(async |(artifact, process)| {
                let reading = async {
                    let (values, written) = written.clone()?;
                    let (digest, work) = match &app.source {
                        source::Source::Image(image) => (image.reference.digest.clone(), Work::Image(image.reference.clone())),
                        source::Source::Base(_) | source::Source::Files(_) | source::Source::Dockerfile(_) => {
                            let development = sources.develop((app, artifact.reaction, process), (docker, &daemon.platform), &*self.development_registry(app)?, values).await?;
                            (development.digest().clone(), Work::Build { development: Box::new(development), secrets: values.secrets.clone() })
                        }
                    };
                    let releases = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Release));
                    let releases = releases.map(|(name, process)| (ProcessReference { app: app.id.clone(), process: name.clone() }, process));
                    let tasks = releases.filter(|(task, _)| Artifact::of(self.document, task).as_ref() == Some(&artifact)).map(async |(task, process)| {
                        let inputs = match process.inputs.as_slice() {
                            [] => digest.to_string(),
                            inputs => tree.scope(inputs.iter().map(|path| path.to_path_buf()).collect()).await?.tree().to_string(),
                        };
                        Ok::<_, DeploymentError>((Address::from(&task), inputs))
                    });
                    let tasks = DeploymentError::settled(tasks).await?;
                    Ok::<_, DeploymentError>(Source { digest: Some(digest), tasks, written, work: Ok(work) })
                };
                let source = reading.await.unwrap_or_else(|failure| Source { digest: None, tasks: BTreeMap::new(), written: Arc::default(), work: Err(self.located(failure)) });
                (artifact, Arc::new(source))
            });
            join_all(reading).await
        });
        Ok(join_all(reading).await.into_iter().flatten().collect())
    }

    // --- [BUILDING]

    pub(super) async fn build(&self, artifact: &Artifact, source: &Source) -> Result<Arc<Prepared>, DeploymentError> {
        let (Lease { docker, daemon, .. }, work) = (self.leased()?, source.work.as_ref().map_err(DeploymentError::clone)?);
        let docker = docker.clone().with(|docker| docker.observed(self.run.observer(&artifact.address())));
        let building = self.run.bounded(async || match work {
            Work::Image(image) => {
                let image = pinned(image);
                let held = docker.acquire(&image, Some(&daemon.platform)).await?;
                Ok((Runnable::new(image, held), None))
            }
            Work::Build { development, secrets } => {
                let built = self.develop_image(&docker, &daemon.platform, self.require::<App>(&artifact.app)?, development, secrets).await;
                built.map(|(image, archives)| (image, Some(archives)))
            }
        });
        building.await.map(|(image, archives)| Arc::new(Prepared { image, _archives: archives })).map_err(|failure| self.located(failure))
    }

    pub(super) async fn discard(&self) -> Result<(), DeploymentError> { discard_builds(&self.leased()?.docker, self.home()).await }
}
