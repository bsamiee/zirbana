use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use tokio::sync::OnceCell;
use zirbana_docker::container::ImageSelector;
use zirbana_docker::endpoint::{Daemon, Docker, Reach};
use zirbana_docker::project::{Label, labelled};
use zirbana_document::application::App;
use zirbana_document::application::source::Source;
use zirbana_document::application::source::{Base, Crate, Dotnet, Files, Package};
use zirbana_document::names::{Key, Name};
use zirbana_image::acquisition::{Image, Observation, observe_image};
use zirbana_image::closure::{evaluate, read_closure};
use zirbana_image::error::ImageError;
use zirbana_image::recipe::{Build, Dockerfile};
use zirbana_image::repository::serve_repository;
use zirbana_image::snapshot::WorkingTree;
use zirbana_image::solve::build;
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};

use crate::error::DeploymentError;
use crate::bindings::generated;
use crate::host::Host;
use crate::plan::pulls;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct BuildInput {
    folder: PathBuf,
    working: WorkingTree,
    files: OnceCell<BTreeMap<String, Vec<u8>>>,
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
    let working = WorkingTree::capture(&kept(EngineHome::User(home), Own::In(Subfolder::Snapshots)), &folder).await?;
    Ok(BuildInput { folder, working, files: OnceCell::new() })
}

pub(crate) fn selected(held: Observation) -> Runnable {
    let volumes = held.config.into_iter().filter_map(|config| config.volumes).flatten().collect();
    Runnable { selector: ImageSelector { name: held.id.to_string(), digest: held.id }, volumes }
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
        Source::Image(image) => {
            let reference = image.reference();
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
    let BuildInput { folder, working, files } = input.ok_or_else(|| ImageError::Unanswered { subject: app.id.to_string() })?;
    let platform = &daemon.platform;
    let closure = match base {
        Some(base) => {
            let cache = kept(EngineHome::User(&host.home), Own::In(Subfolder::Readings));
            let files = files.get_or_try_init(|| working.closure_files()).await?;
            Some(read_closure(base, files, async |evaluation| evaluate(docker, &cache, platform, evaluation).await.map_err(DeploymentError::from)).await?)
        }
        None => None,
    };
    let generated = base.map(|_| generated(app, folder)).transpose()?.flatten();
    let file = generated
        .as_ref()
        .map(|(path, text)| {
            let relative = match path.is_absolute() {
                true => path.strip_prefix(folder).map_err(|_| ImageError::Escapes { path: path.clone() })?,
                false => path.as_path(),
            };
            Ok::<_, ImageError>((relative.components().filter(|&part| part != std::path::Component::CurDir).collect::<PathBuf>().display().to_string(), text.as_str()))
        })
        .transpose()?;
    let recipe = match (base.zip(closure.as_ref()), served) {
        (Some((base, closure)), served) => Build::Base { base, closure, file: file.as_ref().map(|(path, text)| (path.as_str(), *text)), served },
        (None, Some(folder)) => Build::Files { folder },
        (None, None) => return Err(ImageError::Unanswered { subject: app.id.to_string() }.into()),
    };
    let env = base
        .into_iter()
        .flat_map(|base| match base {
            Base::Node(Package { env, .. }) | Base::Python(Package { env, .. }) | Base::Rust(Crate { env, .. }) | Base::Dotnet(Dotnet { env, .. }) => env,
        })
        .map(|(variable, key)| {
            plain
                .get(key)
                .map(|value| (variable.to_string(), (*value).to_owned()))
                .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let snapshot = working.scoped(recipe.inputs()).await?;
    let dockerfile = Dockerfile::from(&recipe);
    let identity = dockerfile.identity(&env, &snapshot, platform, platform);
    let rebuild = identity.digest();
    let tag = format!("zirbana/{backend}/{}:{rebuild}", app.id.name());
    let observe = async || {
        let held = observe_image(docker, &tag, Some(platform)).await?;
        Ok::<_, ImageError>(held.filter(|held| labelled(held.config.as_ref().and_then(|config| config.labels.as_ref()), Label::Build) == Some(rebuild)).map(selected))
    };
    if let Some(held) = observe().await? {
        return Ok(held);
    }
    if let Reach::Machine(machine) = docker.reach() {
        zirbana_machine::baseline::install_git(machine).await?;
    }
    let solved = {
        let served = serve_repository(&snapshot).await?;
        build(docker, &zirbana_image::solve::App { dockerfile: &dockerfile, builder: platform, platform, snapshot: &snapshot, served: &served, env: &env, name: &tag }).await
    };
    match observe().await {
        Ok(Some(held)) => Ok(held),
        observed => {
            solved?;
            Ok(observed?.ok_or_else(|| ImageError::Unanswered { subject: tag })?)
        }
    }
}
