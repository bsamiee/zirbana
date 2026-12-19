use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::ImageInspect;
use bollard::query_parameters::InspectImageOptions;
use tokio::sync::OnceCell;
use zirbana_docker::{Daemon, Docker, ImageSelector, Label, Reach, gone, labelled};
use zirbana_document::{App, Base, Crate, Dotnet, Files, Key, Name, Package, Source};
use zirbana_image::{Build, Dockerfile, ImageError, RepositoryServer, WorkingTree, acquire, build, evaluate, hash_build, read_closure};
use zirbana_plan::EngineHome;

use crate::DeploymentError;
use crate::app_file::generated;
use crate::host::Host;
use crate::plan::pulls;

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct BuildInput {
    folder: PathBuf,
    working: WorkingTree,
    files: OnceCell<BTreeMap<String, Vec<u8>>>,
    served: OnceCell<RepositoryServer>,
}

pub(super) struct Runnable {
    pub selector: ImageSelector,
    pub volumes: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn input(home: &Path, folder: &Path) -> Result<BuildInput, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(folder).await?;
    let working = WorkingTree::capture(home, &folder).await?;
    Ok(BuildInput { folder, working, files: OnceCell::new(), served: OnceCell::new() })
}

pub(super) async fn image(
    (docker, daemon): (&Docker, &Daemon),
    host: &Host,
    backend: &Name,
    app: &App,
    input: Option<&BuildInput>,
    plain: &BTreeMap<&Key, &str>,
    bound: NonZero<usize>,
) -> Result<Runnable, DeploymentError> {
    async fn inspected(docker: &Docker, name: &str) -> Result<Option<ImageInspect>, ImageError> { Ok(gone(docker.inspect_image(name, None::<InspectImageOptions>).await)?) }

    fn selected(name: String, inspected: Option<ImageInspect>) -> Result<Runnable, ImageError> {
        let held = inspected.ok_or_else(|| ImageError::Unanswered { subject: name.clone() })?;
        let id = held.id.ok_or_else(|| ImageError::Unanswered { subject: name.clone() })?;
        let digest = id.parse().map_err(|source: oci_spec::OciSpecError| ImageError::Undigested { image: name, found: id.clone(), source: source.into() })?;
        let volumes = held.config.into_iter().filter_map(|config| config.volumes).flatten().collect();
        Ok(Runnable { selector: ImageSelector { name: id, digest }, volumes })
    }

    match &app.source {
        Source::Image(image) => {
            let mut answered = pulls([&image.reference], host.auth_config.as_ref(), bound).await?;
            let found = answered.remove(&image.reference).ok_or_else(|| ImageError::Unanswered { subject: image.reference.to_string() })?;
            acquire(docker, &found).await?;
            Ok(selected(found.name.clone(), inspected(docker, &found.name).await?)?)
        }
        Source::Base(_) | Source::Files(_) => {
            let BuildInput { folder, working, files, served: repository } = input.ok_or_else(|| ImageError::Unanswered { subject: app.id.to_string() })?;
            let (dockerfile, env, inputs) = match &app.source {
                Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => {
                    let root = EngineHome::User(&host.home);
                    let closure_files = files.get_or_try_init(|| working.closure_files()).await?;
                    let closure = read_closure(base, closure_files, async |evaluation| evaluate(docker, root, evaluation).await.map_err(DeploymentError::from)).await?;
                    let generated = generated(app)?;
                    let compiled = generated
                        .as_ref()
                        .map(|(path, text)| {
                            let relative = if path.is_absolute() { path.strip_prefix(folder).map_err(|_| ImageError::Escapes { path: path.clone() })? } else { path.as_path() };
                            let normalized = relative.components().filter(|&part| part != std::path::Component::CurDir).collect::<PathBuf>();
                            Ok::<_, ImageError>((normalized.display().to_string(), text.as_str()))
                        })
                        .transpose()?;
                    let file = compiled.as_ref().map(|(path, text)| (path.as_str(), *text));
                    let served = match &app.source {
                        Source::Files(site) => Some(site.folder.as_path()),
                        Source::Base(_) | Source::Image(_) => None,
                    };
                    let env = match base {
                        Base::Node(Package { env, .. }) | Base::Python(Package { env, .. }) | Base::Rust(Crate { env, .. }) | Base::Dotnet(Dotnet { env, .. }) => env,
                    };
                    let env = env
                        .iter()
                        .map(|(variable, key)| {
                            plain
                                .get(key)
                                .map(|value| (variable.to_string(), (*value).to_owned()))
                                .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") })
                        })
                        .collect::<Result<BTreeMap<_, _>, _>>()?;
                    let recipe = Build::Base { base, closure: &closure, file, served };
                    (Dockerfile::from(&recipe), env, recipe.inputs())
                }
                Source::Files(Files { folder: source, from: None }) => {
                    let recipe = Build::Files { folder: source.as_path() };
                    (Dockerfile::from(&recipe), BTreeMap::new(), recipe.inputs())
                }
                Source::Image(_) => return Err(ImageError::Unanswered { subject: app.id.to_string() }.into()),
            };
            let snapshot = working.scoped(inputs).await?;
            let trees = BTreeMap::from([(serde_json::to_string(&daemon.platform)?, snapshot.tree.to_string())]);
            let rebuild = hash_build(&dockerfile.text, &env, &trees);
            let tag = format!("zirbana/{backend}/{}:{rebuild}", app.id.name());
            let held = inspected(docker, &tag).await?.filter(|held| labelled(held.config.as_ref().and_then(|config| config.labels.as_ref()), Label::Build) == Some(rebuild.as_str()));
            let held = match held {
                Some(image) => Some(image),
                None => {
                    let served = repository
                        .get_or_try_init(async || {
                            if let Reach::Machine(machine) = docker.reach() {
                                zirbana_machine::install_git(machine).await?;
                            }
                            zirbana_image::serve_repository(&snapshot).await
                        })
                        .await?;
                    let artifact =
                        zirbana_image::App { dockerfile: &dockerfile, builder: &daemon.platform, platform: &daemon.platform, snapshot: &snapshot, served, env: &env, rebuild: &rebuild, name: &tag };
                    build(docker, &artifact).await?;
                    inspected(docker, &tag).await?
                }
            };
            Ok(selected(tag, held)?)
        }
    }
}
