use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Dotnet, Files, Package, Source};
use zirbana::names::{Key, Name};
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Build, Content, Destination, Ecosystem, WorkingTree};
use zirbana_configuration::{ProjectError, SourceTree};
use zirbana_docker::images::{Image, ImageReference};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_registry::{AuthConfig, Client, PinnedImage};

use crate::DeploymentError;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::{NAMESPACE, WorkloadLabel};
use crate::plan::resolve_images;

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

    pub(crate) fn identity(&self) -> (String, &BTreeMap<Id<{ Kind::App }>, (String, String)>) { (self.working.tree().to_string(), &self.generated) }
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

pub(crate) fn evaluator(home: EngineHome<'_>, credentials: AuthConfig) -> Evaluator { Evaluator::new(home.path(Location::Directory(Directory::Readings)), NAMESPACE, credentials) }

pub(crate) async fn capture<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>, bound: NonZero<usize>) -> Result<BuildInput, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let home = EngineHome::User(&host.home);
    let snapshots = home.path(Location::Directory(Directory::Snapshots));
    let working = WorkingTree::read(&snapshots, &host.root).await?;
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
    Ok(BuildInput { working, generated: generated.collect::<io::Result<_>>()?, evaluator: evaluator(home, host.registries(None)) })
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

fn application(project: &Project, app: &App, base: &Base, plain: &BTreeMap<&Key, &str>) -> Result<Application, DeploymentError> {
    let (command, cache) = match base {
        Base::Node(Package { build, cache, .. }) | Base::Python(Package { build, cache, .. }) | Base::Rust(Crate { build, cache, .. }) | Base::Dotnet(Dotnet { build, cache, .. }) => (build, cache),
    };
    let arguments = base.environment().iter().map(|(variable, key)| {
        let unstated = || DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") };
        plain.get(key).map(|value| (variable.to_string(), (*value).to_owned())).ok_or_else(unstated)
    });
    Ok(Application {
        project: project.name.clone(),
        ecosystem: ecosystem(base),
        command: command.clone(),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        arguments: arguments.collect::<Result<_, _>>()?,
        ..
    })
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
    let content = match &app.source {
        Source::Image(source) => {
            let reference = source.reference();
            let image = match planned {
                Some(images) => images.get(reference).cloned(),
                None => resolve_images((docker, platform), [reference], host, bound).await?.remove(reference),
            };
            return Ok(docker.acquire(&image.ok_or_else(|| missing(reference.to_string()))?, Some(platform)).await?.into());
        }
        Source::Base(base) => Content::Application(application(project, app, base, plain)?),
        Source::Files(Files { folder, from }) => Content::Files { folder: folder.to_path_buf(), from: from.as_ref().map(|base| application(project, app, base, plain)).transpose()? },
    };
    let BuildInput { working, generated, evaluator } = input.ok_or_else(|| missing(app.id.to_string()))?;
    let request = zirbana_build::Image {
        content,
        platforms: NEVec::new(platform.clone()),
        generated: generated.get(&app.id).cloned().into_iter().collect(),
        labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), app.id.name().to_string())]),
    };
    let capture = working.capture(&request, async |evaluation| evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await?;
    let repository = Reference::with_tag("docker.io".to_owned(), format!("{NAMESPACE}/{backend}/{}", app.id.name()), String::new());
    let registry = Client::new(host.registries(None))?;
    let built = Box::pin(capture.build(&Build { registry: &registry, repository: &repository, destination: Destination::Engine(docker), .. })).await?;
    Ok(docker.acquire(&built, Some(platform)).await?.into())
}
