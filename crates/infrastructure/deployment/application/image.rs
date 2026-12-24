use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEMap, NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Files, Package, Source};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Artifact, Build, Builder, Capture, Content, Destination, Ecosystem, WorkingTree};
use zirbana_configuration::{GeneratedFile, ProjectError, SourceTree};
use zirbana_docker::images::{Image, ImageReference};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms};

use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::{NAMESPACE, WorkloadLabel};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Tree {
    working: WorkingTree,
    evaluator: Evaluator,
}

impl Tree {
    pub(crate) async fn capture(&self, project: &Project, app: &App, generated: Option<(String, String)>, engines: &NEVec<(&Docker, &Platform)>) -> Result<Capture, DeploymentError> {
        let content = match &app.source {
            Source::Image(source) => return Err(missing(source.reference()).into()),
            Source::Base(base) => Content::Application(application(project, base)),
            Source::Files(Files { folder, from }) => Content::Files { folder: folder.to_path_buf(), from: from.as_ref().map(|base| application(project, base)) },
        };
        let request = zirbana_build::Image {
            content,
            platforms: distinct(engines),
            generated: generated.into_iter().collect(),
            labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), app.id.name().to_string())]),
        };
        let (docker, platform) = engines.first();
        self.working.capture(&request, async |evaluation| self.evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await
    }
}

pub(crate) struct Sources<'host> {
    pub tree: Tree,
    host: &'host Host,
    view: TempDir,
    located: BTreeMap<Name, GeneratedFile>,
    failed: Mutex<BTreeMap<Name, ProjectError>>,
}

impl<'host> Sources<'host> {
    pub(crate) async fn open(host: &'host Host, apps: &[&App], bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let home = EngineHome::User(&host.home);
        let working = WorkingTree::read(&home.path(Location::Directory(Directory::Snapshots)), &host.root).await?;
        let view = working.checkout(apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect()).await?;
        let [view_root, canonical_root] = &[fs_err::tokio::canonicalize(view.path()).await?, fs_err::tokio::canonicalize(&host.root).await?];
        let packages = apps.iter().filter_map(|app| match app.source.base() {
            Some(Base::Node(package)) => Some(package.path.as_path()),
            _ => None,
        });
        for directory in packages.flat_map(Path::ancestors).unique() {
            let folder = view_root.join(directory);
            let modules = directory.join("node_modules");
            let installed = canonical_root.join(&modules);
            let destination = view_root.join(&modules);
            if fs_err::tokio::canonicalize(&folder).await.is_ok_and(|target| target.starts_with(view_root))
                && fs_err::tokio::metadata(&installed).await.is_ok_and(|held| held.is_dir())
                && matches!(fs_err::tokio::symlink_metadata(&destination).await, Err(absent) if absent.kind() == ErrorKind::NotFound)
            {
                fs_err::tokio::symlink(&installed, &destination).await?;
            }
        }
        let locating = crate::configuration::source_tree(host, view_root, bound);
        let (located, failed) = match locating.locate_all(apps.iter().copied()).await {
            Ok(located) => (located, BTreeMap::new()),
            Err(errors) => {
                let failed = errors.into_iter().collect::<BTreeMap<_, _>>();
                (locating.locate_all(apps.iter().copied().filter(|app| !failed.contains_key(app.id.name()))).await?, failed)
            }
        };
        let located = located.into_iter().map(|(app, file)| (app.id.name().clone(), file)).collect();
        let failed = failed.into_iter().map(|(name, error)| (name, rewrite_error(error, view_root, canonical_root))).collect();
        let tree = Tree { working, evaluator: evaluator(home, host.registries(None)) };
        Ok(Self { tree, host, view, located, failed: Mutex::new(failed) })
    }

    pub(crate) async fn generated(&self, app: &App) -> Result<Option<(String, String)>, DeploymentError> {
        let name = app.id.name();
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner).remove(name);
        failed.map_or(Ok(()), |error| Err(DeploymentError::from((name.clone(), error))))?;
        let Some(file) = self.located.get(name) else { return Ok(None) };
        let rendered = Box::pin(crate::configuration::render(self.host, self.view.path(), vec![(app, file.clone())])).await?;
        let named =
            rendered.into_iter().map(|(_, path, text)| Ok((path.into_os_string().into_string().map_err(|value| io::Error::new(ErrorKind::InvalidFilename, value.display().to_string()))?, text)));
        Ok(named.collect::<io::Result<Vec<_>>>()?.pop())
    }

    pub(crate) async fn write(&self, app: &App, (path, text): &(String, String)) -> io::Result<Vec<PathBuf>> {
        SourceTree { root: &self.host.root, .. }.write([(app.id.name(), Path::new(path), text.clone())]).await
    }
}

pub(crate) struct BuildInput {
    tree: Tree,
    generated: BTreeMap<Id<{ Kind::App }>, (String, String)>,
}

impl BuildInput {
    async fn capture(&self, project: &Project, app: &App, engines: &NEVec<(&Docker, &Platform)>) -> Result<Capture, DeploymentError> {
        self.tree.capture(project, app, self.generated.get(&app.id).cloned(), engines).await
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

    pub(crate) fn identities(&self) -> Result<NEVec<Value>, serde_json::Error> {
        let identity = |built| serde_json::to_value((self.repository.map(ToString::to_string), built));
        let tree = self.input.as_ref().map(|input| serde_json::to_value((input.tree.working.tree().to_string(), &input.generated)).and_then(identity)).transpose()?;
        let captures = self.planned.iter().map(|(app, planned)| Some((app, &planned.as_ref()?.capture))).collect::<Option<BTreeMap<_, _>>>();
        Ok(match (captures, tree) {
            (None, Some(tree)) => NEVec::new(tree),
            (captures, tree) => NEVec::from((identity(serde_json::to_value(captures)?)?, Vec::from_iter(tree))),
        })
    }

    pub(crate) fn still_holds(&self, app: &Name, released: &Digest) -> bool {
        let planned = self.planned.get(app).and_then(Option::as_ref).filter(|_| self.repository.is_some());
        planned.is_none_or(|planned| planned.image().is_some_and(|image| image.digest == *released))
    }

    pub(crate) async fn image(&self, app: &App, engines: &NEVec<Engine<'_>>) -> Result<PinnedImage, DeploymentError> {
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
    let sources = Sources::open(host, &apps, bound).await?;
    let failed = core::mem::take(&mut *sources.failed.lock().unwrap_or_else(PoisonError::into_inner));
    DeploymentError::all(failed.into_iter().map(DeploymentError::from))?;
    let mut generated = BTreeMap::new();
    for app in apps {
        generated.extend(sources.generated(app).await?.map(|file| (app.id.clone(), file)));
    }
    Ok(BuildInput { tree: sources.tree, generated })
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

pub(crate) async fn image((docker, daemon): (&Docker, &Daemon), host: &Host, (backend, app): (&Name, &App), capture: Option<Capture>, bound: NonZero<usize>) -> Result<Runnable, DeploymentError> {
    let platform = &daemon.platform;
    let image = match (&app.source, capture) {
        (_, Some(capture)) => loaded(&capture, &Client::new(host.registries(None)), (backend, app), &nev![docker]).await?,
        (Source::Image(source), None) => {
            let reference = source.reference();
            resolve_images((docker, platform), [reference], host, bound).await?.remove(reference).ok_or_else(|| missing(reference))??
        }
        (_, None) => return Err(missing(&app.id).into()),
    };
    Ok(docker.acquire(&image, Some(platform)).await?.into())
}

async fn loaded(capture: &Capture, registry: &Client, (backend, app): (&Name, &App), engines: &NEVec<&Docker>) -> Result<PinnedImage, DeploymentError> {
    let repository = Reference::with_tag("docker.io".to_owned(), format!("{NAMESPACE}/{backend}/{}", app.id.name()), String::new());
    Ok(Box::pin(capture.build(&Build { registry, repository: &repository, destination: Destination::Engines(engines), .. })).await?)
}
