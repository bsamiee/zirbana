use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use zirbana::application::App;
use zirbana::application::source::{Base, Files, Source};
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::names::{Key, Name};
use zirbana_build::ImageError;
use zirbana_build::acquisition::{Image, Observation, observe_image};
use zirbana_build::closure::{self, Evaluator};
use zirbana_build::recipe::{Build, Dockerfile};
use zirbana_build::snapshot::WorkingTree;
use zirbana_build::solve::build;
use zirbana_docker::container::ImageSelector;
use zirbana_docker::endpoint::{Daemon, Docker, Reach};
use zirbana_docker::project::{Label, labelled};

use crate::bindings::workspace;
use crate::host::Host;
use crate::plan::pulls;
use crate::{DeploymentError, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct BuildInput {
    folder: PathBuf,
    working: WorkingTree,
    evaluator: Evaluator,
}

impl BuildInput {
    pub(crate) fn identity(&self) -> (String, &Path) {
        let (tree, prefix) = self.working.identity();
        (tree.to_string(), prefix)
    }
}

#[derive(Clone)]
pub(crate) struct Runnable {
    pub selector: ImageSelector,
    pub volumes: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn input(home: &Path, folder: &Path) -> Result<BuildInput, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(folder).await?;
    let working = WorkingTree::capture(&EngineHome::User(home).path(Location::Directory(Directory::Snapshots)), &folder).await?;
    let evaluator = Evaluator::new(EngineHome::User(home).path(Location::Directory(Directory::Readings)));
    Ok(BuildInput { folder, working, evaluator })
}

pub(crate) fn selected(held: Observation) -> Runnable {
    let selector = held.selector();
    let volumes = held.config.into_iter().filter_map(|config| config.volumes).flatten().collect();
    Runnable { selector, volumes }
}

pub(crate) async fn resident(docker: &Docker, digest: &Digest, platform: &Platform) -> Result<Option<Runnable>, ImageError> {
    let name = digest.as_ref();
    let held = observe_image(docker, name, Some(platform)).await?.map(selected);
    match held {
        Some(image) if &image.selector.digest != digest => Err(ImageError::Moved { image: name.to_owned(), digest: digest.clone() }),
        image => Ok(image),
    }
}

pub(crate) async fn image(
    (docker, daemon): (&Docker, &Daemon),
    host: &Host,
    backend: &Name,
    app: &App,
    input: Option<&BuildInput>,
    plain: &BTreeMap<&Key, &str>,
    (planned, bound): (Option<&HashMap<Reference, Image>>, NonZero<usize>),
) -> Result<Runnable, DeploymentError> {
    let (base, served) = match &app.source {
        Source::Image(source) => {
            let reference = source.reference();
            let image = match planned {
                Some(images) => images.get(reference).cloned(),
                None => pulls([reference], host.auth_config.as_ref(), bound).await?.remove(reference),
            }
            .ok_or_else(|| ImageError::Unanswered { subject: reference.to_string() })?;
            return Ok(selected(image.acquire_for(docker, &daemon.platform).await?));
        }
        Source::Base(base) => (Some(base), None),
        Source::Files(Files { folder, from }) => (from.as_ref(), Some(folder.as_path())),
    };
    let BuildInput { folder, working, evaluator } = input.ok_or_else(|| ImageError::Unanswered { subject: app.id.to_string() })?;
    let env = base
        .into_iter()
        .flat_map(Base::environment)
        .map(|(variable, key)| {
            plain
                .get(key)
                .map(|value| (variable.to_string(), (*value).to_owned()))
                .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let platform = &daemon.platform;
    let closure = match base {
        Some(base) => {
            let files = working.closure_files().await?;
            Some(closure::read(base, files, async |evaluation| evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await?)
        }
        None => None,
    };
    let generated = workspace(folder, host).generate(app).await.map_err(|error| DeploymentError::Resources(nonempty_collections::NEVec::new((app.id.name().clone(), error))))?;
    let file = generated
        .as_ref()
        .map(|artifact| {
            let path = artifact.path.to_str().ok_or_else(|| ImageError::NonUtf8Path { path: artifact.path.clone() })?;
            Ok::<_, ImageError>((path, artifact.source.as_str()))
        })
        .transpose()?;
    let recipe = match (base.zip(closure.as_ref()), served) {
        (Some((base, closure)), served) => Build::Base { base, closure, file, served },
        (None, Some(directory)) => Build::Files { folder: directory, file },
        (None, None) => return Err(ImageError::Unanswered { subject: app.id.to_string() }.into()),
    };
    let snapshot = working.scoped(recipe.inputs()).await?;
    let dockerfile = Dockerfile::try_from(&recipe)?;
    let identity = dockerfile.identity(&env, &snapshot, platform, platform);
    let rebuild = identity.digest();
    let tag = format!("zirbana/{backend}/{}:{rebuild}", app.id.name());
    let observe = async |reference: &str| {
        let held = observe_image(docker, reference, Some(platform)).await?;
        Ok::<_, ImageError>(held.filter(|held| labelled(held.config.as_ref().and_then(|config| config.labels.as_ref()), Label::Build) == Some(rebuild)))
    };
    if let Some(held) = observe(&tag).await? {
        return Ok(selected(held));
    }
    if let Reach::Machine(machine) = docker.reach() {
        zirbana_machine::access::ensure_program(machine, "git", "git").await.map_err(DriverError::from)?;
    }
    let solved = match build(docker, &zirbana_build::solve::App { dockerfile: &dockerfile, builder: platform, platform, snapshot: &snapshot, env: &env, name: &tag }).await {
        Err(error @ ImageError::BuildCleanup { .. }) => return Err(error.into()),
        solved => solved,
    };
    match (solved, observe(&tag).await) {
        (Ok(digest), Ok(Some(held))) if held.manifest.is_some() && !held.carries(&digest) => Err(ImageError::Moved { image: tag, digest }.into()),
        (_, Ok(Some(held))) => Ok(selected(held)),
        (Ok(digest), Ok(None)) => Ok(selected(observe(digest.as_ref()).await?.ok_or_else(|| ImageError::Unanswered { subject: tag })?)),
        (Ok(_), Err(error)) | (Err(error), Ok(None) | Err(_)) => Err(error.into()),
    }
}
