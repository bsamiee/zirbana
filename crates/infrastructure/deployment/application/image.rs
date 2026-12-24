use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEMap, NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde_json::Value;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Files, Package, Source};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Artifact, Build, Builder, Capture, Content, Destination, Ecosystem, WorkingTree};
use zirbana_configuration::{ProjectError, SourceTree};
use zirbana_docker::images::{Image, ImageReference};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms};

use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::{NAMESPACE, WorkloadLabel};
use crate::release::Contents;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct BuildInput {
    working: WorkingTree,
    generated: BTreeMap<Id<{ Kind::App }>, (String, String)>,
    evaluator: Evaluator,
}

impl BuildInput {
    pub(crate) fn tree(&self) -> impl core::fmt::Display { self.working.tree() }

    pub(crate) async fn write(&self, host: &Host, apps: &[App]) -> io::Result<Vec<PathBuf>> {
        let files = apps.iter().filter_map(|app| {
            let (path, text) = self.generated.get(&app.id)?;
            Some((app.id.name(), Path::new(path), text.clone()))
        });
        SourceTree { root: &host.root, .. }.write(files).await
    }

    async fn capture(&self, project: &Project, app: &App, engines: &NEVec<(&Docker, &Platform)>) -> Result<Capture, DeploymentError> {
        let content = match &app.source {
            Source::Image(source) => return Err(missing(source.reference()).into()),
            Source::Base(base) => Content::Application(application(project, base)),
            Source::Files(Files { folder, from }) => Content::Files { folder: folder.to_path_buf(), from: from.as_ref().map(|base| application(project, base)) },
        };
        let request = zirbana_build::Image {
            content,
            platforms: distinct(engines),
            generated: self.generated.get(&app.id).cloned().into_iter().collect(),
            labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), app.id.name().to_string())]),
        };
        let (docker, platform) = engines.first();
        self.working.capture(&request, async |evaluation| self.evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Engine<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run Docker,
    pub platform: &'run Platform,
    pub builds: &'run Semaphore,
}

pub(crate) struct Planned {
    pub capture: Digest,
    artifact: Artifact,
}

impl Planned {
    pub(crate) const fn image(&self) -> Option<&PinnedImage> {
        match &self.artifact {
            Artifact::Image(image) => Some(image),
            Artifact::Capture(_) => None,
        }
    }
}

pub(crate) struct Builds<'definition> {
    pub registry: Client,
    pub repository: Option<&'definition Reference>,
    pub backend: &'definition Name,
    pub project: Project,
    pub input: Option<BuildInput>,
    pub planned: BTreeMap<Name, Option<Planned>>,
    pub restored: BTreeMap<Name, (Contents, BTreeMap<Name, PinnedImage>)>,
}

impl Builds<'_> {
    pub(crate) async fn plan(
        &mut self,
        host: &Host,
        apps: Vec<(&App, Option<NEVec<(&Docker, &Platform)>>)>,
        (reviewed, saves): (impl Fn(&Name) -> Option<Digest>, bool),
        bound: NonZero<usize>,
    ) -> Vec<(Name, DeploymentError)> {
        let recalled = stream::iter(apps).map(async |(app, engines)| match self.recalled(reviewed(app.id.name())).await.transpose() {
            Some(found) => Either::Left((app.id.name().clone(), found.map(Some))),
            None => Either::Right((app, engines)),
        });
        let (mut settled, unread): (Vec<_>, Vec<_>) = recalled.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_map(core::convert::identity);
        let read = OptionFuture::from((!unread.is_empty()).then(|| capture(host, unread.iter().map(|(app, _)| *app), bound))).await.transpose();
        match read {
            Err(error) => {
                let reason = Report::new(error).to_string();
                settled.extend(unread.into_iter().map(|(app, _)| (app.id.name().clone(), Err(DeploymentError::Reported(reason.clone())))));
            }
            Ok(input) => {
                self.input = input;
                let builds = &*self;
                let captured = stream::iter(unread).map(async |(app, engines)| {
                    let captured = OptionFuture::from(engines.map(async |ready| builds.captured(app, ready, saves).await)).await.transpose();
                    (app.id.name().clone(), captured)
                });
                settled.extend(captured.buffered(bound.get()).collect::<Vec<_>>().await);
            }
        }
        let (planned, failed) = settled.into_iter().partition_map(|(app, outcome)| match outcome {
            Ok(planned) => Either::Left((app, planned)),
            Err(error) => Either::Right((app, error)),
        });
        self.planned = planned;
        failed
    }

    async fn recalled(&self, reviewed: Option<Digest>) -> Result<Option<Planned>, DeploymentError> {
        let Some((repository, capture)) = self.repository.zip(reviewed) else { return Ok(None) };
        let found = Capture::find(&self.registry, repository, &capture).await?;
        Ok(found.map(|artifact| Planned { capture, artifact }))
    }

    async fn captured(&self, app: &App, engines: NEVec<(&Docker, &Platform)>, saves: bool) -> Result<Planned, DeploymentError> {
        let source = self.input.as_ref().ok_or_else(|| missing(&app.id))?.capture(&self.project, app, &engines).await?;
        let capture = source.definition().digest();
        let Some(repository) = self.repository else { return Ok(Planned { capture, artifact: Artifact::Capture(source) }) };
        let artifact = match self.registry.find(&source.definition().published_in(repository)).await? {
            Some(found) => Artifact::Image(found.image),
            None => {
                OptionFuture::from(saves.then(|| source.publish(&self.registry, repository))).await.transpose()?;
                Artifact::Capture(source)
            }
        };
        Ok(Planned { capture, artifact })
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let capture = self.planned.get(app).and_then(Option::as_ref).map(|planned| serde_json::to_value(&planned.capture)).transpose()?;
        let tree = self.input.as_ref().map(|input| serde_json::to_value((input.working.tree().to_string(), input.generated.values().collect::<Vec<_>>()))).transpose()?;
        let known = capture.into_iter().chain(tree).collect::<Vec<_>>();
        Ok(if known.is_empty() { vec![Value::Null] } else { known })
    }

    pub(crate) async fn restore(
        &mut self,
        contents: &Contents,
        engines: impl IntoIterator<Item = (&Name, Option<(&Docker, &Platform)>)>,
        app: &Name,
        images: &BTreeMap<Name, Digest>,
    ) -> Result<(), DeploymentError> {
        let named = |repository: &Reference, digest: &Digest| {
            let reference = Reference::with_digest(repository.registry().to_owned(), repository.repository().to_owned(), digest.to_string());
            PinnedImage::new(&reference, digest.clone(), None)
        };
        let mut restored = BTreeMap::new();
        for (machine, engine) in engines {
            let digest = images.get(machine).or_else(|| images.values().next()).ok_or_else(|| missing(app))?;
            let held = PinnedImage { reference: digest.to_string(), digest: digest.clone(), credential: None };
            let places = [Some(held), Some(named(&local(self.backend, app), digest)), self.repository.map(|repository| named(repository, digest))];
            let mut found = None;
            for (place, (docker, platform)) in places.iter().flatten().filter_map(|place| Some((place, engine?))) {
                found = found.or(docker.image(&place.reference, Some(platform)).await?.filter(|image| image.has_digest(digest)).map(|_| place.clone()));
            }
            let image = match (found, self.repository) {
                (Some(image), _) => image,
                (None, Some(repository)) => self.registry.resolve(&repository.clone_with_digest(digest.to_string())).await.map_err(|error| unkept(app, machine, digest, &Report::new(error)))?.0,
                (None, None) => return Err(unkept(app, machine, digest, &"the definition names no `registry`, which keeps every image")),
            };
            restored.insert(machine.clone(), image);
        }
        self.restored.insert(app.clone(), (contents.clone(), restored));
        Ok(())
    }

    pub(crate) async fn image(&self, app: &App, engines: &NEVec<Engine<'_>>) -> Result<PinnedImage, DeploymentError> {
        if let Some(image) = self.restored.get(app.id.name()).and_then(|(_, images)| images.get(engines.first().machine.name())) {
            return Ok(image.clone());
        }
        let offered = engines.nonempty_iter().map(|engine| (engine.docker, engine.platform)).collect::<NEVec<_>>();
        let capture = match self.planned.get(app.id.name()).and_then(Option::as_ref).map(|planned| &planned.artifact) {
            Some(Artifact::Image(image)) => return Ok(image.clone()),
            Some(Artifact::Capture(capture)) => capture.on(distinct(&offered)),
            None => self.input.as_ref().ok_or_else(|| missing(&app.id))?.capture(&self.project, app, &offered).await?,
        };
        let builders = engines.iter().unique_by(|engine| platforms::display(engine.platform).to_string());
        let _building = stream::iter(builders.clone()).then(|engine| engine.builds.acquire()).try_collect::<Vec<_>>().await.map_err(io::Error::other)?;
        match self.repository {
            Some(repository) => {
                let builders = stream::iter(builders).then(|engine| Builder::docker(engine.docker)).try_collect::<Vec<_>>().await?;
                Ok(Box::pin(capture.build(&Build { registry: &self.registry, repository, destination: Destination::Registry(&builders), .. })).await?)
            }
            None => loaded(&capture, &self.registry, (self.backend, app), &engines.nonempty_iter().map(|engine| engine.docker).collect()).await,
        }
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
        Some(Base::Node(package)) => Some(package.path.as_path()),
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
        .map_err(|errors| errors.into_nonempty_iter().map(|(name, error)| (name, rewrite_error(error, &view_root, &canonical_root))).collect::<NEVec<_>>())?;
    let rendered = Box::pin(crate::configuration::render(host, &view_root, located)).await?;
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

fn missing(subject: &impl ToString) -> DockerError { DockerError::Missing { subject: subject.to_string() } }

fn distinct(engines: &NEVec<(&Docker, &Platform)>) -> NEVec<Platform> {
    let named = engines.nonempty_iter().map(|(_, platform)| (platforms::display(platform).to_string(), (*platform).clone())).collect::<NEMap<_, _>>();
    named.into_nonempty_iter().map(|(_, platform)| platform).collect()
}

fn ecosystem(base: &Base) -> Ecosystem {
    match base {
        Base::Node(Package { path, .. }) => Ecosystem::Node { folder: path.to_path_buf() },
        Base::Python(Package { path, .. }) => Ecosystem::Python { folder: path.to_path_buf() },
        Base::Rust(Crate { package: Package { path, .. }, bin }) => Ecosystem::Rust { folder: path.to_path_buf(), binary: bin.clone() },
        Base::Dotnet(Package { path, .. }) => Ecosystem::Dotnet { project: path.to_path_buf() },
    }
}

fn application(project: &Project, base: &Base) -> Application {
    let Package { build, cache, env, .. } = base.package();
    Application {
        project: project.name.clone(),
        ecosystem: ecosystem(base),
        command: build.clone(),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        arguments: env.iter().map(|(variable, value)| (variable.to_string(), value.clone())).collect(),
        ..
    }
}

pub(crate) async fn image(
    (docker, daemon): (&Docker, &Daemon),
    host: &Host,
    (backend, project): (&Name, &Project),
    app: &App,
    input: Option<&BuildInput>,
    bound: NonZero<usize>,
) -> Result<Runnable, DeploymentError> {
    let platform = &daemon.platform;
    let image = match (&app.source, input) {
        (Source::Image(source), _) => {
            let reference = source.reference();
            resolve_images((docker, platform), [reference], host, bound).await?.remove(reference).ok_or_else(|| missing(reference))?
        }
        (_, Some(input)) => {
            let capture = input.capture(project, app, &nev![(docker, platform)]).await?;
            loaded(&capture, &Client::new(host.registries(None)), (backend, app), &nev![docker]).await?
        }
        (_, None) => return Err(missing(&app.id).into()),
    };
    Ok(docker.acquire(&image, Some(platform)).await?.into())
}

fn local(backend: &Name, app: &Name) -> Reference { Reference::with_tag("docker.io".to_owned(), format!("{NAMESPACE}/{backend}/{app}"), String::new()) }

fn unkept(app: &Name, machine: &Name, digest: &Digest, reason: &dyn core::fmt::Display) -> DeploymentError {
    DeploymentError::Unsupported { target: app.clone(), reason: format!("{machine} no longer holds the image {digest} of this release: {reason}") }
}

async fn loaded(capture: &Capture, registry: &Client, (backend, app): (&Name, &App), engines: &NEVec<&Docker>) -> Result<PinnedImage, DeploymentError> {
    let repository = local(backend, app.id.name());
    Ok(Box::pin(capture.build(&Build { registry, repository: &repository, destination: Destination::Engines(engines), .. })).await?)
}
