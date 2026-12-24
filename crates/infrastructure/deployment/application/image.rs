use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Dotnet, Files, Package, Source};
use zirbana::names::{Key, Name};
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Ecosystem, ImageBuild, ImageContent, ImageDefinition, WorkingTree, build};
use zirbana_configuration::{ProjectError, SourceTree};
use zirbana_docker::images::{Image, ImageReference};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_registry::{Client, PinnedImage};

use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct BuildInput {
    working: WorkingTree,
    generated: BTreeMap<Id<{ Kind::App }>, (String, String)>,
    evaluator: Evaluator,
}

impl BuildInput {
    pub(crate) async fn write(&self, host: &Host, apps: &[App]) -> io::Result<Vec<PathBuf>> {
        let files = apps.iter().filter_map(|app| {
            let (path, text) = self.generated.get(&app.id)?;
            Some((app.id.name(), Path::new(path), text.clone()))
        });
        SourceTree::new(&host.root).write_rendered(files).await
    }

    pub(crate) fn identity(&self) -> (String, &Path, &BTreeMap<Id<{ Kind::App }>, (String, String)>) {
        let (tree, prefix) = self.working.identity();
        (tree.to_string(), prefix, &self.generated)
    }
}

#[derive(Clone)]
pub(crate) struct Runnable {
    pub reference: ImageReference,
    pub volumes: BTreeSet<String>,
}

impl From<Image> for Runnable {
    fn from(image: Image) -> Self { Self { reference: image.reference(), volumes: image.config.into_iter().filter_map(|config| config.volumes).flatten().collect() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn registry_client(config: Option<&SecretString>) -> Result<Client, DeploymentError> { Ok(Client::new(config.map(ExposeSecret::expose_secret))?) }

pub(crate) fn evaluator(home: EngineHome<'_>) -> Evaluator { Evaluator::new(home.path(Location::Directory(Directory::Readings)), NAMESPACE) }

pub(crate) async fn capture<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>, bound: NonZero<usize>) -> Result<BuildInput, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let home = EngineHome::User(&host.home);
    let snapshots = home.path(Location::Directory(Directory::Snapshots));
    let working = WorkingTree::capture(&snapshots, &host.root).await?;
    let projects = apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect();
    let view = working.checkout(projects).await?;
    let view_root = fs_err::tokio::canonicalize(view.path()).await?;
    let canonical_root = fs_err::tokio::canonicalize(&host.root).await?;
    let packages = apps.iter().filter_map(|app| match app.source.base() {
        Some(Base::Node(package)) => Some(package.folder.as_path()),
        _ => None,
    });
    for directory in packages.flat_map(Path::ancestors).unique() {
        let folder = view_root.join(directory);
        let modules = directory.join("node_modules");
        let installed = canonical_root.join(&modules);
        let destination = view_root.join(&modules);
        if fs_err::tokio::canonicalize(&folder).await.is_ok_and(|target| target.starts_with(&view_root))
            && fs_err::tokio::metadata(&installed).await.is_ok_and(|held| held.is_dir())
            && matches!(fs_err::tokio::symlink_metadata(&destination).await, Err(absent) if absent.kind() == ErrorKind::NotFound)
        {
            fs_err::tokio::symlink(&installed, &destination).await?;
        }
    }
    let located = crate::configuration::source_tree(host, &view_root, bound)
        .locate_all(apps)
        .await
        .map_err(|errors| DeploymentError::Resources(errors.into_nonempty_iter().map(|(name, error)| (name, rewrite_error(error, &view_root, &canonical_root))).collect()))?;
    let rendered = Box::pin(crate::configuration::render(host, &view_root, located, bound)).await?;
    drop(view);
    let generated = rendered.into_iter().map(|(app, file, text)| {
        let path = file.into_os_string().into_string().map_err(|value| io::Error::new(ErrorKind::InvalidFilename, value.display().to_string()))?;
        Ok((app.id.clone(), (path, text)))
    });
    Ok(BuildInput { working, generated: generated.collect::<io::Result<_>>()?, evaluator: evaluator(home) })
}

fn rewrite_path(path: PathBuf, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(rest) => to.join(rest),
        Err(_) => path,
    }
}

fn rewrite_text(text: String, from: &Path, to: &Path) -> String {
    match (from.to_str(), to.to_str()) {
        (Some(from), Some(to)) => text.replace(from, to),
        _ => text,
    }
}

fn rewrite_error(error: ProjectError, from: &Path, to: &Path) -> ProjectError {
    match error {
        ProjectError::Refused { project, reason } => ProjectError::Refused { project: rewrite_path(project, from, to), reason: rewrite_text(reason, from, to) },
        ProjectError::Unavailable { tool, project, reason } => ProjectError::Unavailable { tool, project: rewrite_path(project, from, to), reason: rewrite_text(reason, from, to) },
        ProjectError::Taken { target, holder } => ProjectError::Taken { target: rewrite_path(target, from, to), holder: rewrite_text(holder, from, to) },
        ProjectError::Unread { project, source } => ProjectError::Unread { project: rewrite_path(project, from, to), source },
    }
}

pub(crate) async fn resident(docker: &Docker, digest: &Digest, platform: &Platform) -> Result<Option<Runnable>, DockerError> {
    match docker.image(digest.as_ref(), Some(platform)).await?.map(Runnable::from) {
        Some(image) if &image.reference.digest != digest => Err(DockerError::ImageChanged { image: digest.to_string(), digest: digest.clone() }),
        image => Ok(image),
    }
}

fn ecosystem(base: &Base) -> Ecosystem {
    match base {
        Base::Node(Package { folder, .. }) => Ecosystem::Node { folder: folder.to_path_buf() },
        Base::Python(Package { folder, .. }) => Ecosystem::Python { folder: folder.to_path_buf() },
        Base::Rust(Crate { folder, bin, .. }) => Ecosystem::Rust { folder: folder.to_path_buf(), binary: bin.clone() },
        Base::Dotnet(Dotnet { project, .. }) => Ecosystem::Dotnet { project: project.to_path_buf() },
    }
}

fn application(project: &Project, base: &Base, arguments: BTreeMap<String, String>) -> Application {
    let ecosystem = ecosystem(base);
    let (command, cache) = match base {
        Base::Node(Package { build, cache, .. }) | Base::Python(Package { build, cache, .. }) | Base::Rust(Crate { build, cache, .. }) | Base::Dotnet(Dotnet { build, cache, .. }) => (build, cache),
    };
    Application { command: command.clone(), cache: cache.iter().map(|folder| folder.to_path_buf()).collect(), arguments, project: project.name.clone(), ecosystem }
}

pub(crate) async fn image(
    (docker, daemon): (&Docker, &Daemon),
    host: &Host,
    (backend, project): (&Name, &Project),
    app: &App,
    input: Option<&BuildInput>,
    plain: &BTreeMap<&Key, &str>,
    (planned, bound): (Option<&HashMap<Reference, PinnedImage>>, NonZero<usize>),
) -> Result<Runnable, DeploymentError> {
    let platform = &daemon.platform;
    let missing = |subject: String| DockerError::Missing { subject };
    let (base, served) = match &app.source {
        Source::Image(source) => {
            let reference = source.reference();
            let image = match planned {
                Some(images) => images.get(reference).cloned(),
                None => resolve_images((docker, platform), [reference], host.auth_config.as_ref(), bound).await?.remove(reference),
            };
            return Ok(docker.acquire(&image.ok_or_else(|| missing(reference.to_string()))?, Some(platform)).await?.into());
        }
        Source::Base(base) => (Some(base), None),
        Source::Files(Files { folder, from }) => (from.as_ref(), Some(folder.as_path())),
    };
    let BuildInput { working, generated, evaluator } = input.ok_or_else(|| missing(app.id.to_string()))?;
    let arguments = base
        .into_iter()
        .flat_map(Base::environment)
        .map(|(variable, key)| {
            plain
                .get(key)
                .map(|value| (variable.to_string(), (*value).to_owned()))
                .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let generated = generated.get(&app.id).map(|(path, text)| (path.as_str(), text.as_str()));
    let application = base.map(|base| application(project, base, arguments));
    let inputs = match &application {
        Some(application) => Some(application.inputs(working.manifests().await?, async |evaluation| evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await?),
        None => None,
    };
    let content = match (application.as_ref().zip(inputs.as_ref()), served) {
        (Some((application, inputs)), served) => ImageContent::Application { application, inputs, generated, served },
        (None, Some(folder)) => ImageContent::Files { folder, generated },
        (None, None) => return Err(missing(app.id.to_string()).into()),
    };
    let source = working.scope(content.paths()).await?;
    let definition = ImageDefinition::try_from(&content)?;
    let identity = definition.identity(&source, platform, platform);
    let name = format!("{NAMESPACE}/{backend}/{}:{}", app.id.name(), identity.digest());
    let labels = BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), identity.digest().to_owned()), (NAMESPACE.key(WorkloadLabel::Tree), source.tree().to_string())]);
    let observe = async |reference: &str| {
        let held = docker.image(reference, Some(platform)).await?;
        Ok::<_, DockerError>(held.filter(|held| labelled(held.config.as_ref().and_then(|config| config.labels.as_ref()), WorkloadLabel::Build) == Some(identity.digest())))
    };
    if let Some(held) = observe(&name).await? {
        return Ok(held.into());
    }
    let built = build(docker, &ImageBuild { name: &name, definition: &definition, source: &source, builder: platform, platform, labels: &labels }).await;
    match (built, observe(&name).await) {
        (Ok(digest), Ok(Some(held))) if held.manifest.is_some() && !held.has_digest(&digest) => Err(DockerError::ImageChanged { image: name, digest }.into()),
        (_, Ok(Some(held))) => Ok(held.into()),
        (Ok(digest), Ok(None)) => Ok(observe(digest.as_ref()).await?.ok_or_else(|| missing(name))?.into()),
        (Ok(_), Err(error)) => Err(error.into()),
        (Err(error), Ok(None) | Err(_)) => Err(error.into()),
    }
}
