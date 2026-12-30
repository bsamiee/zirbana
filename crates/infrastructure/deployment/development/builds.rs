use core::future::ready;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::{self, ImageDigest};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_build::{Archives, Development, Reaction, VariableName, WorkingTree};
use zirbana_filesystem::locks::Lock;

use super::cleanup::discard_builds;
use super::environment::{Lease, LocalEnvironment, Reached};
use super::revision::Revision;
use crate::DeploymentError;
use crate::application::image::{Runnable, load, pull};
use crate::application::sources::{BuildValues, Sources};
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub(super) fn address(&self) -> Address { Address::from(&self.app).child(Segment::Artifacts) }
}

pub(crate) struct Prepared {
    pub image: Runnable,
    pub source: Digest,
    _held: Option<Lock>,
}

pub(super) struct Source {
    pub tasks: BTreeMap<Address, String>,
    pub files: Arc<[PathBuf]>,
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

impl LocalEnvironment<'_> {
    pub(super) fn artifact(&self, app: &App, process: &Process) -> Artifact { Artifact::new(app, process, self.connections.is_none()) }

    fn artifacts(&self, app: &App) -> BTreeMap<Artifact, &ProcessReference> {
        let selected = self.selected.processes.iter().map(|run| &run.process).filter(|selected| selected.app == app.id);
        selected.filter_map(|selected| Some((self.artifact(app, app.process(&selected.process)?), selected))).collect()
    }

    pub(super) async fn sources(&self, tree: WorkingTree, lease: &Lease, earlier: Option<&Revision>) -> Result<BTreeMap<Artifact, Result<Source, Arc<DeploymentError>>>, DeploymentError> {
        let (document, Reached { docker, daemon, .. }) = (self.document, &lease.reached);
        let (resolved, refused): (Vec<_>, Vec<_>) = self.apps().partition_map(|app| match BuildValues::resolve(self.values(), app, |app| self.app_values(app, &self.recorded)) {
            Ok(values) => Either::Left((app, values)),
            Err(failure) => Either::Right((app, Arc::new(self.sourced(failure)))),
        });
        let refused = refused.into_iter().flat_map(|(app, failure)| self.artifacts(app).into_keys().map(move |artifact| (artifact, Err(Arc::clone(&failure)))));
        let values = resolved.iter().map(|(app, values)| (*app, values)).collect::<Vec<_>>();
        let sources = Sources::open(self.host, document, &values, self.bound, ready(Ok(tree.clone()))).await?;
        let reading = resolved.iter().map(async |(app, values)| {
            let writing = (self.connections.is_none() && !matches!(app.source, source::Source::Image(_))).then(|| sources.write(&document.apps, app));
            let written = OptionFuture::from(writing).await.transpose().map_err(|failure| Arc::new(self.sourced(failure)));
            let written = written.map(|files| Arc::<[PathBuf]>::from(files.unwrap_or_default()));
            let reading = self.artifacts(app).into_iter().map(async |(artifact, process)| {
                let read = async |files| {
                    let work = match &app.source {
                        source::Source::Image(image) => Work::Image(image.reference.clone()),
                        source::Source::Base(_) | source::Source::Files(_) | source::Source::Dockerfile(_) => {
                            let earlier = earlier.and_then(|earlier| earlier.source(&artifact)?.work.development());
                            let development = sources.develop(&document.backend, (app, artifact.reaction, process), (docker, &daemon.platform), earlier, values).await?;
                            Work::Build { development: Box::new(development), secrets: values.secrets.clone() }
                        }
                    };
                    let releases = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Release) && self.artifact(app, process) == artifact);
                    let tasks = releases.map(async |(name, process)| {
                        let inputs = match process.inputs.as_slice() {
                            [] => work.digest().to_string(),
                            inputs => tree.scope(inputs.iter().map(|path| path.to_path_buf()).collect()).await?.tree().to_string(),
                        };
                        Ok::<_, DeploymentError>((Address::from(&app.id).child(Segment::Process(name.clone())), inputs))
                    });
                    let tasks = join_all(tasks).await.into_iter().collect::<Result<_, _>>()?;
                    Ok::<_, DeploymentError>(Source { tasks, files, work })
                };
                let source = match written.clone() {
                    Ok(files) => read(files).await.map_err(|failure| Arc::new(self.sourced(failure))),
                    Err(failure) => Err(failure),
                };
                (artifact, source)
            });
            join_all(reading).await
        });
        Ok(join_all(reading).await.into_iter().flatten().chain(refused).collect())
    }

    pub(super) async fn build(&self, run: &Run, lease: &Lease, artifact: &Artifact, source: &Source) -> Result<Prepared, DeploymentError> {
        let app = self.document.app(artifact.app.name()).ok_or(DeploymentError::Unresolved("the app of an artifact"))?;
        let Reached { docker, daemon, .. } = &lease.reached;
        let docker = docker.clone().observed(run.observer(&artifact.address()));
        let engine = (&docker, &daemon.platform);
        let project = &self.stack.project;
        let archives = Archives::new(EngineHome::User(&self.host.home).path(Location::Revisions { project: &project.name }));
        let building = run.bounded(async || match &source.work {
            Work::Image(image) => pull(engine, self.registries.client(self.document, self.host, None)?, image).await.map(|image| (image, None)),
            Work::Build { development, secrets } => {
                let registry = self.registries.client(self.document, self.host, Some(&app.source))?;
                load(engine, registry, (project, app), (development, &archives), secrets).await.map(|(image, held)| (image, Some(held)))
            }
        });
        let (image, held) = building.await.map_err(|failure| self.sourced(failure))?;
        Ok(Prepared { image, source: source.digest().clone(), _held: held })
    }

    pub(super) async fn discard(&self, lease: &Lease) -> Result<(), DeploymentError> { discard_builds(&lease.reached.docker, EngineHome::User(&self.host.home), &self.stack.project, self.bound).await }
}
