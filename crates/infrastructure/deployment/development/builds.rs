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
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_build::{Development, Reaction, WorkingTree};
use zirbana_registry::sha256;

use super::cleanup::discard_unneeded;
use super::environment::{Lease, LocalEnvironment, Reached};
use super::revision::Revision;
use crate::DeploymentError;
use crate::application::archives::Archives;
use crate::application::image::{BuildValues, Runnable, Sources, load, pull};
use crate::host::Run;
use crate::host::paths::EngineHome;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Prepared {
    pub images: BTreeMap<Reaction, Runnable>,
    pub source: Digest,
}

pub(super) struct Source {
    pub digest: Digest,
    pub tasks: BTreeMap<Address, String>,
    pub files: Vec<PathBuf>,
    work: Work,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool { (&self.digest, &self.tasks) == (&other.digest, &other.tasks) }
}

enum Work {
    Image(ImageDigest),
    Build { developments: BTreeMap<Reaction, Development>, secrets: BTreeMap<String, SecretSlice<u8>> },
}

impl Work {
    fn digest(&self) -> Digest {
        match self {
            Self::Image(image) => image.digest.clone(),
            Self::Build { developments, .. } => sha256(developments.values().map(Development::digest).join("\n").as_bytes()),
        }
    }

    fn revision(&self, reaction: Reaction) -> Option<&Digest> {
        match self {
            Self::Image(image) => Some(&image.digest),
            Self::Build { developments, .. } => developments.get(&reaction).map(Development::digest),
        }
    }

    const fn developments(&self) -> Option<&BTreeMap<Reaction, Development>> {
        match self {
            Self::Image(_) => None,
            Self::Build { developments, .. } => Some(developments),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn artifacts(app: &App) -> Address { Address::from(&app.id).child(Segment::Artifacts) }

impl LocalEnvironment<'_> {
    pub(super) const fn reaction(&self, process: &Process) -> Reaction {
        match (&process.develop, &self.connections) {
            (Some(_), None) => Reaction::Reload,
            (Some(_), Some(_)) | (None, _) => Reaction::Restart,
        }
    }

    fn reactions(&self, app: &App) -> BTreeMap<Reaction, &ProcessReference> {
        let selected = self.selected.processes.iter().map(|run| &run.process).filter(|selected| selected.app == app.id);
        selected.filter_map(|selected| Some((self.reaction(app.process(&selected.process)?), selected))).collect()
    }

    pub(super) async fn sources(&self, tree: WorkingTree, lease: &Lease, earlier: Option<&Revision>) -> Result<BTreeMap<Address, Result<Source, Arc<DeploymentError>>>, DeploymentError> {
        let (document, Reached { docker, daemon, .. }) = (self.document, &lease.reached);
        let (resolved, refused): (Vec<_>, Vec<_>) = self.apps().partition_map(|app| match BuildValues::resolve(self.values(), app, &self.app_values(app, &self.recorded)) {
            Ok(values) => Either::Left((app, values)),
            Err(failure) => Either::Right((artifacts(app), Err(Arc::new(self.sourced(failure))))),
        });
        let values = resolved.iter().map(|(app, values)| (*app, values)).collect::<Vec<_>>();
        let sources = Sources::open(self.host, document, &values, self.bound, ready(Ok(tree.clone()))).await?;
        let reading = resolved.iter().map(async |(app, values)| {
            let read = async {
                let (work, files) = match &app.source {
                    source::Source::Image(image) => (Work::Image(image.reference.clone()), Vec::new()),
                    source::Source::Base(_) | source::Source::Files(_) | source::Source::Dockerfile(_) => {
                        let writing = self.connections.is_none().then(|| sources.write(&document.apps, app));
                        let files = OptionFuture::from(writing).await.transpose()?.unwrap_or_default();
                        let earlier = earlier.and_then(|earlier| earlier.source(&artifacts(app))?.work.developments());
                        let developments = sources.develop(&document.backend, (app, self.reactions(app)), (docker, &daemon.platform), earlier, values).await?;
                        (Work::Build { developments, secrets: values.secrets.clone() }, files)
                    }
                };
                let releases = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Release));
                let tasks = releases.map(async |(name, process)| {
                    let inputs = match process.inputs.as_slice() {
                        [] => work.revision(self.reaction(process)).map(ToString::to_string),
                        inputs => Some(tree.scope(inputs.iter().map(|path| path.to_path_buf()).collect()).await?.tree().to_string()),
                    };
                    Ok::<_, DeploymentError>(inputs.map(|inputs| (Address::from(&app.id).child(Segment::Process(name.clone())), inputs)))
                });
                let tasks = join_all(tasks).await.into_iter().filter_map(Result::transpose).collect::<Result<_, _>>()?;
                Ok(Source { digest: work.digest(), tasks, files, work })
            };
            (artifacts(app), read.await.map_err(|failure| Arc::new(self.sourced(failure))))
        });
        Ok(join_all(reading).await.into_iter().chain(refused).collect())
    }

    pub(super) async fn build(&self, run: &Run, lease: &Lease, artifact: &Address, Source { digest, work, .. }: &Source) -> Result<Prepared, DeploymentError> {
        let app = self.apps().find(|app| artifacts(app) == *artifact).ok_or(DeploymentError::Unresolved("the app of an artifact"))?;
        let Reached { docker, daemon, .. } = &lease.reached;
        let docker = docker.clone().observed(run.observer(artifact));
        let engine = (&docker, &daemon.platform);
        let archives = Archives { home: EngineHome::User(&self.host.home), project: &self.stack.project };
        let building = run.bounded(async || match work {
            Work::Image(image) => Ok([(Reaction::Restart, pull(engine, self.registries.client(self.document, self.host, None)?, image).await?)].into()),
            Work::Build { developments, secrets } => {
                let registry = self.registries.client(self.document, self.host, Some(&app.source))?;
                load(engine, registry, (archives, app), developments, secrets).await
            }
        });
        Ok(Prepared { images: building.await.map_err(|failure| self.sourced(failure))?, source: digest.clone() })
    }

    pub(super) async fn discard(&self, lease: &Lease, prepared: &BTreeMap<Address, Arc<Prepared>>) -> Result<(), DeploymentError> {
        let needed = prepared.values().flat_map(|prepared| prepared.images.values()).map(|image| image.reference.digest.clone()).collect::<Vec<_>>();
        discard_unneeded(EngineHome::User(&self.host.home), &lease.reached.docker, &self.stack.project, &needed, self.bound).await
    }
}
