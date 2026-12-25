use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Files, Package, Source};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::{Evaluation, Evaluator};
use zirbana_build::{Application, Artifact, Build, Builder, Capture, Content, Destination, Ecosystem, EcosystemError, WorkingTree};
use zirbana_configuration::{GeneratedFile, ProjectError, SourceTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage, platforms};

use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::development::guest;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, processors};
use crate::ownership::NAMESPACE;
use crate::release::Contents;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Sources {
    host: Host,
    working: WorkingTree,
    evaluator: Evaluator,
    local: OnceCell<(Docker, Daemon)>,
    view: TempDir,
    located: BTreeMap<Name, (Result<GeneratedFile, ProjectError>, OnceCell<(String, String)>)>,
}

impl Sources {
    pub(crate) fn tree(&self) -> impl core::fmt::Display { self.working.tree() }

    pub(crate) async fn open(host: &Host, apps: &[&App], bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let home = EngineHome::User(&host.home);
        let working = WorkingTree::read(&host.root).await?;
        let view = working.checkout(apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect()).await?;
        let [view_root, canonical_root] = &[fs_err::tokio::canonicalize(view.path()).await?, fs_err::tokio::canonicalize(&host.root).await?];
        let packages = apps.iter().filter_map(|app| match app.source.base() {
            Some(Base::Node(package)) => Some(&*package.path),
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
        let (evaluated, served): (Vec<&App>, Vec<&App>) = apps.iter().copied().partition(|app| app.source.base().is_some());
        let evaluated = crate::configuration::source_tree(host, view_root, bound).locate(evaluated).await?;
        let served = crate::configuration::source_tree(host, canonical_root, bound).locate(served).await?;
        let located = evaluated.into_iter().chain(served).map(|(app, file)| (app.id.name().clone(), (file, OnceCell::new()))).collect();
        Ok(Self {
            host: host.clone(),
            working,
            evaluator: Evaluator { cache: Cache::new(home.path(Location::Directory(Directory::Readings)), host.root.clone()), namespace: NAMESPACE },
            local: OnceCell::new(),
            view,
            located,
        })
    }

    async fn generated(&self, app: &App) -> Result<Option<&(String, String)>, DeploymentError> {
        let name = app.id.name();
        let rendering = self.located.get(name).map(|(file, generated)| {
            generated.get_or_try_init(async || {
                let file = file.as_ref().map_err(|error| (name.clone(), error.clone()))?;
                let text = Box::pin(crate::configuration::render(&self.host, self.view.path(), vec![(app, file.clone())], processors())).await?.into_iter().map(|(.., text)| text).collect();
                let path = file.path.to_str().ok_or_else(|| io::Error::new(ErrorKind::InvalidFilename, file.path.display().to_string()))?;
                Ok::<_, DeploymentError>((path.to_owned(), text))
            })
        });
        OptionFuture::from(rendering).await.transpose()
    }

    pub(crate) async fn write(&self, app: &App) -> Result<Vec<PathBuf>, DeploymentError> {
        let files = self.generated(app).await?.map(|(path, text)| (app.id.name(), Path::new(path), text.clone()));
        Ok(SourceTree { root: &self.host.root, .. }.write(files).await?)
    }

    pub(crate) async fn capture(&self, backend: &Name, app: &App, platforms: NEVec<Platform>, engine: Option<(&Docker, &Platform)>) -> Result<Capture, DeploymentError> {
        let content = match &app.source {
            Source::Image(source) => return Err(missing(&source.reference).into()),
            Source::Base(base) => Content::Application(application(backend, base)?),
            Source::Files(Files { folder, from }) => Content::Files { folder: folder.to_path_buf(), from: from.as_ref().map(|base| application(backend, base)).transpose()? },
        };
        let request = zirbana_build::Image { content, platforms, generated: self.generated(app).await?.cloned().into_iter().collect(), .. };
        let evaluate = async |evaluation: Evaluation<'_>| {
            let (docker, platform) = match engine {
                Some(engine) => engine,
                None => self.local().await?,
            };
            self.evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)
        };
        self.working.capture(&request, evaluate).await
    }

    async fn local(&self) -> Result<(&Docker, &Platform), DockerError> {
        let opening = self.local.get_or_try_init(async || {
            let docker = guest::connect(EngineHome::User(&self.host.home)).await?;
            let daemon = docker.daemon().await?;
            Ok::<_, DockerError>((docker, daemon))
        });
        opening.await.map(|(docker, daemon)| (docker, &daemon.platform))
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
    pub sources: Option<Sources>,
    pub planned: BTreeMap<Name, Option<Planned>>,
    pub restored: BTreeMap<Name, (Contents, BTreeMap<Name, PinnedImage>)>,
}

impl Builds<'_> {
    pub(crate) async fn plan(
        &mut self,
        host: &Host,
        apps: Vec<(&App, Option<NEVec<Platform>>, Option<(&Docker, &Platform)>)>,
        (reviewed, saves): (impl Fn(&Name) -> Option<Digest>, bool),
        bound: NonZero<usize>,
    ) -> Vec<(Name, DeploymentError)> {
        let recalled = stream::iter(apps).map(async |(app, platforms, engine)| match self.recalled(reviewed(app.id.name())).await.transpose() {
            Some(found) => Either::Left((app.id.name().clone(), found.map(Some))),
            None => Either::Right((app, platforms, engine)),
        });
        let (recalled, unread): (Vec<_>, Vec<_>) = recalled.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_map(core::convert::identity);
        let built = unread.iter().map(|(app, ..)| *app).collect::<Vec<_>>();
        let opened = OptionFuture::from((!built.is_empty()).then(|| Sources::open(host, &built, bound))).await.transpose();
        let unopened = opened.as_ref().err().map(|error| Report::new(error).to_string());
        self.sources = opened.ok().flatten();
        let builds = &*self;
        let capturing = stream::iter(unread).map(async |(app, platforms, engine)| {
            let captured = match &unopened {
                Some(reason) => Err(DeploymentError::Reported(reason.clone())),
                None => builds.captured(app, platforms, engine, saves).await,
            };
            (app.id.name().clone(), captured)
        });
        let captured = capturing.buffered(bound.get()).collect::<Vec<_>>().await;
        let (planned, failed) = recalled.into_iter().chain(captured).partition_map(|(app, outcome)| match outcome {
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

    async fn captured(&self, app: &App, platforms: Option<NEVec<Platform>>, engine: Option<(&Docker, &Platform)>, saves: bool) -> Result<Option<Planned>, DeploymentError> {
        let sources = self.sources.as_ref().ok_or_else(|| missing(&app.id))?;
        let source = match OptionFuture::from(platforms.map(|platforms| sources.capture(self.backend, app, platforms, engine))).await.transpose() {
            Ok(Some(source)) => source,
            Ok(None) => return sources.generated(app).await.map(|_| None),
            Err(DeploymentError::Foreign(failure)) if failure.downcast_ref().is_some_and(DockerError::is_stopped) => return Ok(None),
            Err(error) => return Err(error),
        };
        let capture = source.definition().digest();
        let Some(repository) = self.repository else { return Ok(Some(Planned { capture, artifact: Artifact::Capture(Box::new(source)) })) };
        let artifact = match self.registry.find(&source.definition().published_in(repository)).await? {
            Some(image) => Artifact::Image(image),
            None => {
                OptionFuture::from(saves.then(|| source.publish(&self.registry, repository))).await.transpose()?;
                Artifact::Capture(Box::new(source))
            }
        };
        Ok(Some(Planned { capture, artifact }))
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let Some(planned) = self.planned.get(app) else { return Ok(vec![Value::Null]) };
        let capture = planned.as_ref().map(|planned| serde_json::to_value(&planned.capture));
        let generated = |sources: &Sources| sources.located.values().filter_map(|(_, generated)| generated.get().cloned()).collect::<Vec<_>>();
        let tree = self.sources.as_ref().map(|sources| serde_json::to_value((sources.tree().to_string(), generated(sources))));
        capture.into_iter().chain(tree).collect()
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
            let places = [Some(held), Some(named(&local(&self.project, app), digest)), self.repository.map(|repository| named(repository, digest))];
            let searching = stream::iter(places.into_iter().flatten().filter_map(|place| Some((place, engine?)))).map(Ok::<_, DeploymentError>);
            let searching =
                searching.try_filter_map(async |(place, (docker, platform))| Ok(docker.image(&place.reference, Some(platform)).await?.filter(|image| image.has_digest(digest)).map(|_| place)));
            let found = pin!(searching).try_next().await?;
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
        let (first, platforms) = (engines.first(), engines.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>());
        let capture = match self.planned.get(app.id.name()).and_then(Option::as_ref).map(|planned| &planned.artifact) {
            Some(Artifact::Image(image)) => return Ok(image.clone()),
            Some(Artifact::Capture(capture)) => capture.on(platforms),
            None => self.sources.as_ref().ok_or_else(|| missing(&app.id))?.capture(self.backend, app, platforms, Some((first.docker, first.platform))).await?,
        };
        let builders = engines.iter().unique_by(|engine| platforms::display(engine.platform).to_string());
        let _building = stream::iter(builders.clone()).then(|engine| engine.builds.acquire()).try_collect::<Vec<_>>().await.map_err(io::Error::other)?;
        match self.repository {
            Some(repository) => {
                let builders = stream::iter(builders).then(|engine| Builder::docker(engine.docker)).try_collect::<Vec<_>>().await?;
                Ok(Box::pin(capture.build(&Build { registry: &self.registry, repository, destination: Destination::Registry(&builders), .. })).await?)
            }
            None => loaded(&capture, &self.registry, (&self.project, app), &engines.nonempty_iter().map(|engine| engine.docker).collect()).await,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Runnable {
    pub reference: PinnedImage,
    pub volumes: BTreeSet<String>,
}

impl From<Image> for Runnable {
    fn from(image: Image) -> Self { Self { reference: image.reference(), volumes: image.config.into_iter().filter_map(|config| config.volumes).flatten().collect() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &impl ToString) -> DockerError { DockerError::Missing { subject: subject.to_string() } }

fn ecosystem(base: &Base) -> Ecosystem {
    match base {
        Base::Node(Package { path, .. }) => Ecosystem::Node { folder: path.to_path_buf() },
        Base::Python(Package { path, .. }) => Ecosystem::Python { folder: path.to_path_buf() },
        Base::Rust(Crate { package: Package { path, .. }, bin }) => Ecosystem::Rust { folder: path.to_path_buf(), binary: bin.as_ref().map(ToString::to_string) },
        Base::Dotnet(Package { path, .. }) => Ecosystem::Dotnet { project: path.to_path_buf() },
    }
}

fn application(backend: &Name, base: &Base) -> Result<Application, EcosystemError> {
    let Package { build, cache, env, .. } = base.package();
    Ok(Application {
        project: backend.to_string(),
        ecosystem: ecosystem(base),
        command: build.clone(),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        arguments: env.iter().map(|(variable, value)| Ok((variable.as_ref().parse()?, value.clone()))).collect::<Result<_, EcosystemError>>()?,
        ..
    })
}

pub(crate) async fn image((docker, daemon): (&Docker, &Daemon), host: &Host, (project, app): (&Project, &App), capture: Option<Capture>, bound: NonZero<usize>) -> Result<Runnable, DeploymentError> {
    let platform = &daemon.platform;
    let image = match (&app.source, capture) {
        (_, Some(capture)) => loaded(&capture, &Client::new(host.registries(None)), (project, app), &nev![docker]).await?,
        (Source::Image(source), None) => {
            let reference = &source.reference.reference;
            resolve_images((docker, platform), [reference], host, bound).await?.remove(reference).ok_or_else(|| missing(reference))??
        }
        (_, None) => return Err(missing(&app.id).into()),
    };
    Ok(docker.acquire(&image, Some(platform)).await?.into())
}

pub(crate) fn built(project: &Project) -> String { format!("{NAMESPACE}/{}/*", project.name) }

fn local(project: &Project, app: &Name) -> Reference { Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), format!("{NAMESPACE}/{}/{app}", project.name), String::new()) }

pub(crate) fn built_app(project: &Project, image: &str) -> Option<Name> {
    let image = image.parse::<Reference>().ok()?;
    image.repository().strip_prefix(&format!("{NAMESPACE}/{}/", project.name))?.parse().ok()
}

fn unkept(app: &Name, machine: &Name, digest: &Digest, reason: &dyn core::fmt::Display) -> DeploymentError {
    DeploymentError::Unsupported { target: app.clone(), reason: format!("{machine} no longer holds the image {digest} of this release: {reason}") }
}

async fn loaded(capture: &Capture, registry: &Client, (project, app): (&Project, &App), engines: &NEVec<&Docker>) -> Result<PinnedImage, DeploymentError> {
    let repository = local(project, app.id.name());
    Ok(Box::pin(capture.build(&Build { registry, repository: &repository, destination: Destination::Engines(engines), .. })).await?)
}
