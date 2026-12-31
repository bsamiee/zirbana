use core::future::ready;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::{self, ImageDigest};
use zirbana::declaration::Lookup;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_build::{Development, Reaction, VariableName, WorkingTree};
use zirbana_filesystem::locks::Lock;

use super::cleanup::discard_builds;
use super::environment::{Inputs, LocalEnvironment, Reached};
use crate::DeploymentError;
use crate::application::image::Runnable;
use crate::application::sources::{BuildValues, Sources};
use crate::services::postgres::schemas::SchemaInputs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARTIFACTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Artifact {
    pub app: Id<{ Kind::App }>,
    pub reaction: Reaction,
}

impl Artifact {
    pub(super) fn new(app: &App, process: &Process, reloads: bool) -> Self {
        let reaction = match &process.develop {
            Some(_) if reloads => Reaction::Reload,
            Some(_) | None => Reaction::Restart,
        };
        Self { app: app.id.clone(), reaction }
    }

    pub(super) fn of(document: &Document, process: &ProcessReference, reloads: bool) -> Option<Self> {
        let app = document.apps.find(process.app.name())?;
        Some(Self::new(app, app.process(&process.process)?, reloads))
    }

    pub(super) fn address(&self) -> Address { Address::from(&self.app).child(Segment::Artifacts) }
}

pub(crate) struct Prepared {
    pub image: Runnable,
    pub source: Digest,
    _archives: Option<Lock>,
}

#[derive(Clone)]
pub(super) struct Image {
    pub(super) prepared: Arc<Prepared>,
    pub(super) superseded: CancellationToken,
}

impl Image {
    pub(super) fn new(prepared: Arc<Prepared>) -> Self { Self { prepared, superseded: CancellationToken::new() } }
}

// --- [FILES]

#[derive(Default)]
pub(super) struct Files {
    pub(super) revision: Option<String>,
    pub(super) schemas: SchemaInputs,
    pub(super) unread: Vec<(Address, Arc<DeploymentError>)>,
    pub(super) sources: BTreeMap<Artifact, Result<Source, Arc<DeploymentError>>>,
}

impl Files {
    pub(super) fn source(&self, artifact: &Artifact) -> Option<&Source> { self.sources.get(artifact)?.as_ref().ok() }

    pub(super) fn refused(&self, is_ours: impl Fn(&Address) -> bool) -> impl Iterator<Item = (Address, DeploymentError)> {
        self.unread.iter().filter(move |(owner, _)| is_ours(owner)).map(|(owner, failure)| (owner.clone(), Arc::clone(failure).into()))
    }
}

pub(super) struct Source {
    pub(super) tasks: BTreeMap<Address, String>,
    pub(super) written: Arc<[PathBuf]>,
    work: Work,
}

impl Source {
    pub(super) fn digest(&self) -> &Digest { self.work.digest() }
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool { (self.digest(), &self.tasks) == (other.digest(), &other.tasks) }
}

enum Work {
    Image(ImageDigest),
    Build { development: Box<Development>, secrets: BTreeMap<VariableName, SecretSlice<u8>> },
}

impl Work {
    fn digest(&self) -> &Digest {
        match self {
            Self::Image(image) => &image.digest,
            Self::Build { development, .. } => development.digest(),
        }
    }

    fn development(&self) -> Option<&Development> {
        match self {
            Self::Image(_) => None,
            Self::Build { development, .. } => Some(development),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name(tree: &WorkingTree) -> String { tree.tree().to_hex_with_len(9).to_string() }

impl LocalEnvironment<'_> {
    fn artifact(&self, process: &ProcessReference) -> Option<Artifact> { Artifact::of(self.document, process, self.connections.is_none()) }

    pub(super) fn image<'inputs>(&self, inputs: &'inputs Inputs, process: &ProcessReference) -> Option<&'inputs Image> { inputs.images.get(&self.artifact(process)?) }

    // --- [READING]

    pub(super) async fn files(&self, tree: impl Future<Output = Result<WorkingTree, DeploymentError>>, earlier: Option<&Files>) -> Result<Files, DeploymentError> {
        let files = self.schemas().await;
        let reading = (!self.selection.selected.processes.is_empty()).then(async || {
            let tree = tree.await?;
            Ok::<_, DeploymentError>((name(&tree), self.sources(tree, earlier).await?))
        });
        let (revision, sources) = OptionFuture::from(reading).await.transpose()?.unzip();
        Ok(Files { revision, sources: sources.unwrap_or_default(), ..files })
    }

    async fn sources(&self, tree: WorkingTree, earlier: Option<&Files>) -> Result<BTreeMap<Artifact, Result<Source, Arc<DeploymentError>>>, DeploymentError> {
        let Reached { docker, daemon, .. } = self.reached()?;
        let artifacts = |app: &App| {
            let processes = self.selection.selected.processes.iter().map(|run| &run.process).filter(|process| process.app == app.id);
            processes.filter_map(|process| Some((self.artifact(process)?, process))).collect::<BTreeMap<_, _>>()
        };
        let refused = |failure| Arc::new(self.located(failure));
        let (resolved, unresolved): (Vec<_>, Vec<_>) = self.apps().partition_map(|app| match BuildValues::resolve(self.values(), app, |app| self.app_values(app, &self.recorded)) {
            Ok(values) => Either::Left((app, values)),
            Err(failure) => Either::Right((app, refused(failure))),
        });
        let unresolved = unresolved.into_iter().flat_map(|(app, failure)| artifacts(app).into_keys().map(move |artifact| (artifact, Err(Arc::clone(&failure)))));
        let values = resolved.iter().map(|(app, values)| (*app, values)).collect::<Vec<_>>();
        let sources = Sources::open(self, &values, ready(Ok(tree.clone()))).await?;
        let reading = resolved.iter().map(async |(app, values)| {
            let writing = (self.connections.is_none() && !matches!(app.source, source::Source::Image(_))).then(|| sources.write(&self.document.apps, app));
            let written = OptionFuture::from(writing).await.transpose().map_err(refused);
            let written = written.map(|files| Arc::<[PathBuf]>::from(files.unwrap_or_default()));
            let reading = artifacts(app).into_iter().map(async |(artifact, process)| {
                let read = async |written| {
                    let work = match &app.source {
                        source::Source::Image(image) => Work::Image(image.reference.clone()),
                        source::Source::Base(_) | source::Source::Files(_) | source::Source::Dockerfile(_) => {
                            let earlier = earlier.and_then(|earlier| earlier.source(&artifact)?.work.development());
                            let development = sources.develop((app, artifact.reaction, process), (docker, &daemon.platform), &*self.development_registry(app)?, earlier, values).await?;
                            Work::Build { development: Box::new(development), secrets: values.secrets.clone() }
                        }
                    };
                    let releases = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Release));
                    let releases = releases.map(|(name, process)| (ProcessReference { app: app.id.clone(), process: name.clone() }, process));
                    let tasks = releases.filter(|(task, _)| self.artifact(task).as_ref() == Some(&artifact)).map(async |(task, process)| {
                        let inputs = match process.inputs.as_slice() {
                            [] => work.digest().to_string(),
                            inputs => tree.scope(inputs.iter().map(|path| path.to_path_buf()).collect()).await?.tree().to_string(),
                        };
                        Ok::<_, DeploymentError>((Address::from(&task), inputs))
                    });
                    let tasks = join_all(tasks).await.into_iter().collect::<Result<_, _>>()?;
                    Ok::<_, DeploymentError>(Source { tasks, written, work })
                };
                let source = match written.clone() {
                    Ok(written) => read(written).await.map_err(refused),
                    Err(failure) => Err(failure),
                };
                (artifact, source)
            });
            join_all(reading).await
        });
        Ok(join_all(reading).await.into_iter().flatten().chain(unresolved).collect())
    }

    // --- [BUILDING]

    pub(super) async fn build(&self, artifact: &Artifact, source: &Source) -> Result<Prepared, DeploymentError> {
        let Reached { docker, daemon, .. } = self.reached()?;
        let docker = docker.clone().observed(self.run.observer(&artifact.address()));
        let building = self.run.bounded(async || match &source.work {
            Work::Image(image) => self.pull_image(&docker, &daemon.platform, image).await.map(|image| (image, None)),
            Work::Build { development, secrets } => {
                let app = self.document.apps.find(artifact.app.name()).ok_or(DeploymentError::Unresolved("the app of an artifact"))?;
                self.develop_image(&docker, &daemon.platform, app, development, secrets).await.map(|(image, archives)| (image, Some(archives)))
            }
        });
        let (image, archives) = building.await.map_err(|failure| self.located(failure))?;
        Ok(Prepared { image, source: source.digest().clone(), _archives: archives })
    }

    pub(super) async fn discard(&self) -> Result<(), DeploymentError> { discard_builds(&self.reached()?.docker, self.home()).await }
}
