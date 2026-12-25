use core::cmp::Ordering;
use core::convert::identity;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::SecretString;
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Files, NodePackage, Package, Source};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_build::ecosystems::evaluation::{Evaluation, Evaluator};
use zirbana_build::{Application, Artifact, Build, Builder, Capture, Content, Destination, Ecosystem, EcosystemError, WorkingTree};
use zirbana_configuration::{GeneratedFile, ProjectError};
use zirbana_docker::images::Image;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage, platforms};

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::containers::resolve_images;
use crate::development::guest;
use crate::errors::both;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::NAMESPACE;
use crate::release::{Contents, Running};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Sources {
    host: Host,
    bound: NonZero<usize>,
    working: WorkingTree,
    evaluator: Evaluator,
    local: OnceCell<(Docker, Daemon)>,
    view: TempDir,
    located: BTreeMap<Name, (Result<GeneratedFile, ProjectError>, OnceCell<(String, String)>)>,
}

impl Sources {
    pub(crate) fn tree(&self) -> impl core::fmt::Display { self.working.tree() }

    pub(crate) async fn open(host: &Host, declared: &[App], apps: &[&App], bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let readings = EngineHome::User(&host.home).path(Location::Directory(Directory::Readings));
        let evaluator = Evaluator { cache: Cache::new(readings, host.root.clone()), namespace: NAMESPACE, .. };
        let working = WorkingTree::read(&host.root).await?;
        let view = working.checkout(apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect()).await?;
        let [view_root, canonical_root] = &[fs_err::tokio::canonicalize(view.path()).await?, fs_err::tokio::canonicalize(&host.root).await?];
        let packages = apps.iter().filter_map(|app| match app.source.base() {
            Some(Base::Node(node)) => Some(&*node.package.path),
            _ => None,
        });
        let linking = packages.flat_map(Path::ancestors).unique().map(async |directory| {
            let (folder, installed) = (view_root.join(directory), canonical_root.join(directory).join("node_modules"));
            let is_installed =
                fs_err::tokio::canonicalize(&folder).await.is_ok_and(|target| target.starts_with(view_root)) && fs_err::tokio::metadata(&installed).await.is_ok_and(|held| held.is_dir());
            match OptionFuture::from(is_installed.then(|| fs_err::tokio::symlink(&installed, folder.join("node_modules")))).await.transpose() {
                Err(present) if present.kind() == ErrorKind::AlreadyExists => Ok(()),
                linked => linked.map(drop),
            }
        });
        let (evaluated, served): (Vec<&App>, Vec<&App>) = apps.iter().copied().partition(|app| app.source.base().is_some());
        let locating = async {
            join_all(linking).await.into_iter().collect::<io::Result<()>>()?;
            Ok::<_, DeploymentError>(crate::configuration::source_tree(host, view_root, bound).locate(evaluated).await?)
        };
        let finding = async { Ok::<_, DeploymentError>(crate::configuration::source_tree(host, canonical_root, bound).locate(served).await?) };
        let applications = declared.iter().filter_map(|app| app.source.base()).map(|base| Application { project: String::new(), ecosystem: ecosystem(base), .. });
        let retaining = async { Ok::<_, DeploymentError>(evaluator.retain(&working, applications).await?) };
        let (located, found, retained) = tokio::join!(locating, finding, retaining);
        let (located, (found, ())) = both(located, both(found, retained))?;
        let located = located.into_iter().chain(found).map(|(app, file)| (app.id.name().clone(), (file, OnceCell::new()))).collect();
        Ok(Self { host: host.clone(), bound, working, evaluator, local: OnceCell::new(), view, located })
    }

    async fn generated(&self, app: &App) -> Result<Option<&(String, String)>, DeploymentError> {
        let name = app.id.name();
        let rendering = self.located.get(name).map(|(file, generated)| {
            generated.get_or_try_init(async || {
                let file = file.as_ref().map_err(|error| (name.clone(), error.clone()))?;
                let text = Box::pin(crate::configuration::render(&self.host, self.view.path(), vec![(app, file.clone())], self.bound)).await?.into_iter().map(|(.., text)| text).collect();
                let path = file.path.to_str().ok_or_else(|| io::Error::new(ErrorKind::InvalidFilename, file.path.display().to_string()))?;
                Ok::<_, DeploymentError>((path.to_owned(), text))
            })
        });
        OptionFuture::from(rendering).await.transpose()
    }

    pub(crate) async fn write(&self, declared: &[App], app: &App) -> Result<Vec<PathBuf>, DeploymentError> {
        let files = self.generated(app).await?.map(|(path, text)| (app, PathBuf::from(path), text.clone()));
        Ok(crate::configuration::place(&self.host, declared, files).await?.files)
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
    pub document: &'definition Document,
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
        let recalling = stream::iter(&apps).map(async |(app, ..)| self.recalled(reviewed(app.id.name())).await.transpose());
        let recalled = recalling.buffered(bound.get()).collect::<Vec<_>>().await;
        let built = iter::zip(&apps, &recalled).filter(|(_, found)| found.is_none()).map(|((app, ..), _)| *app).collect::<Vec<_>>();
        let opened = OptionFuture::from((!built.is_empty()).then(|| Sources::open(host, &self.document.apps, &built, bound))).await.transpose();
        let unopened = opened.map(|sources| self.sources = sources).err().map(Arc::new);
        let builds = &*self;
        let planning = stream::iter(iter::zip(apps, recalled)).map(async |((app, platforms, engine), found)| {
            let planned = match (found, &unopened) {
                (Some(found), _) => found.map(Some),
                (None, Some(error)) => Err(Arc::clone(error).into()),
                (None, None) => builds.captured(app, platforms, engine, saves).await,
            };
            named(app.id.name(), planned)
        });
        let (planned, failed) = planning.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_map(identity);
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
        let source = match OptionFuture::from(platforms.map(|platforms| sources.capture(&self.document.backend, app, platforms, engine))).await.transpose() {
            Ok(Some(source)) => source,
            Ok(None) => return sources.generated(app).await.map(|_| None),
            Err(DeploymentError::Foreign(failure)) if failure.downcast_ref().is_some_and(DockerError::is_stopped) => return Ok(None),
            Err(error) => return Err(error),
        };
        let capture = source.definition().digest();
        let finding = self.repository.map(async |repository| self.registry.find(&source.definition().published_in(repository)).await);
        let published = OptionFuture::from(finding).await.transpose()?.flatten();
        if saves
            && published.is_none()
            && let Some(repository) = self.repository
        {
            source.publish(&self.registry, repository).await?;
        }
        Ok(Some(Planned { capture, artifact: published.map_or_else(|| Artifact::Capture(Box::new(source)), Artifact::Image) }))
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let Some(planned) = self.planned.get(app) else { return Ok(vec![Value::Null]) };
        let capture = planned.as_ref().map(|planned| serde_json::to_value(&planned.capture));
        let tree = self.sources.as_ref().map(|sources| serde_json::to_value((sources.tree().to_string(), sources.located.get(app).and_then(|(_, generated)| generated.get()))));
        capture.into_iter().chain(tree).collect()
    }

    pub(crate) async fn restore<'held, E>(
        &mut self,
        apps: impl IntoIterator<Item = (&'held Name, &'held (Contents, Running), E)>,
        offered: impl Fn(&Name) -> Option<Platform>,
    ) -> Vec<(Name, DeploymentError)>
    where
        E: IntoIterator<Item = (&'held Name, Option<(&'held Docker, &'held Platform)>)>,
    {
        let restoring = apps.into_iter().map(async |(app, (contents, running), engines)| {
            let searching = engines.into_iter().map(async |(machine, engine)| {
                let digests = running.images.get(machine).into_iter().chain(running.images.values()).unique().collect::<Vec<_>>();
                let looking = engine.map(|(docker, platform)| join_all(digests.iter().map(|digest| docker.image(digest.as_ref(), Some(platform)))));
                let found = OptionFuture::from(looking).await.map(|answers| answers.into_iter().collect::<Result<Vec<_>, _>>()).transpose();
                let held = found.map(|found| found.into_iter().flatten().flatten().next().map(|image| image.reference()));
                (machine, engine.map(|(_, platform)| platform.clone()).or_else(|| offered(machine)), digests, held)
            });
            let searched = join_all(searching).await;
            let unheld = running.images.values().unique().filter(|_| searched.iter().any(|(.., held)| matches!(held, Ok(None))));
            let resolving = unheld.filter_map(|digest| Some((digest, self.repository?.clone_with_digest(digest.to_string()))));
            let resolving = resolving.map(async |(digest, reference)| (digest, self.registry.resolve(&reference).await.map_err(Arc::new)));
            let published = join_all(resolving).await.into_iter().collect::<HashMap<_, _>>();
            let settled = searched.into_iter().map(|(machine, platform, digests, held)| {
                let at = |error: DeploymentError| error.at(Segment::Machine(machine.clone()));
                let (kept, failed): (Vec<_>, Vec<_>) = digests.iter().filter_map(|digest| published.get(digest)).map(Result::as_ref).partition_result();
                let runs = |variant: &Platform| platform.as_ref().is_none_or(|own| platforms::compare(own, variant).is_some_and(Ordering::is_ge));
                let pulled = kept.iter().find(|(_, variants)| variants.iter().any(runs)).map(|(image, _)| image.clone());
                match (held.map_err(|error| at(error.into()))?.or(pulled), failed.into_iter().find(|error| error.status() != Some(StatusCode::NOT_FOUND))) {
                    (Some(image), _) => Ok((machine.clone(), image)),
                    (None, Some(unread)) => Err(at(Arc::clone(unread).into())),
                    (None, None) => {
                        let variants = kept.iter().flat_map(|(_, variants)| variants).map(|variant| platforms::display(variant).to_string()).unique().join(", ");
                        let reason = match self.repository {
                            None => "the definition names no `registry`, which keeps every image".to_owned(),
                            Some(repository) if variants.is_empty() => format!("`{}/{}` does not hold it either", repository.registry(), repository.repository()),
                            Some(repository) => format!("`{}/{}` holds it for {variants} alone", repository.registry(), repository.repository()),
                        };
                        Err(DeploymentError::Unsupported { target: machine.clone(), reason: format!("holds no image {} of this release, and {reason}", digests.iter().format(" or ")) })
                    }
                }
            });
            let (images, failed): (BTreeMap<_, _>, Vec<_>) = settled.partition_result();
            named(app, DeploymentError::all(failed).map(|()| (contents.clone(), images)))
        });
        let (restored, failed) = join_all(restoring).await.into_iter().partition_map(identity);
        self.restored = restored;
        failed
    }

    pub(crate) async fn image(&self, app: &App, engines: &NEVec<Engine<'_>>, held: &BTreeMap<String, SecretString>) -> Result<PinnedImage, DeploymentError> {
        if let Some(image) = self.restored.get(app.id.name()).and_then(|(_, images)| images.get(engines.first().machine.name())) {
            return Ok(image.clone());
        }
        let (first, platforms) = (engines.first(), engines.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>());
        let capture = match self.planned.get(app.id.name()).and_then(Option::as_ref).map(|planned| &planned.artifact) {
            Some(Artifact::Image(image)) => return Ok(image.clone()),
            Some(Artifact::Capture(capture)) => capture.on(platforms),
            None => self.sources.as_ref().ok_or_else(|| missing(&app.id))?.capture(&self.document.backend, app, platforms, Some((first.docker, first.platform))).await?,
        };
        let builders = engines.iter().unique_by(|engine| platforms::display(engine.platform).to_string());
        let _building = stream::iter(builders.clone()).then(|engine| engine.builds.acquire()).try_collect::<Vec<_>>().await.map_err(io::Error::other)?;
        match self.repository {
            Some(repository) => {
                let builders = join_all(builders.map(|engine| Builder::docker(engine.docker))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
                Ok(Box::pin(capture.build(&Build { registry: &self.registry, repository, destination: Destination::Registry(&builders), secrets: held, .. })).await?)
            }
            None => loaded(&capture, &self.registry, (&self.project, app), &engines.nonempty_iter().map(|engine| engine.docker).collect(), held).await,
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
        Base::Node(NodePackage { package: Package { path, .. }, include_workspace_root }) => Ecosystem::Node { folder: path.to_path_buf(), include_workspace_root: *include_workspace_root },
        Base::Python(Package { path, .. }) => Ecosystem::Python { folder: path.to_path_buf() },
        Base::Rust(Crate { package: Package { path, .. }, bin }) => Ecosystem::Rust { folder: path.to_path_buf(), binary: bin.as_ref().map(ToString::to_string) },
        Base::Dotnet(Package { path, .. }) => Ecosystem::Dotnet { project: path.to_path_buf() },
    }
}

fn application(backend: &Name, base: &Base) -> Result<Application, EcosystemError> {
    let Package { build, cache, env, secrets, .. } = base.package();
    Ok(Application {
        project: backend.to_string(),
        ecosystem: ecosystem(base),
        command: build.clone(),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        arguments: env.iter().map(|(variable, value)| Ok((variable.as_ref().parse()?, value.clone()))).collect::<Result<_, EcosystemError>>()?,
        secrets: secrets.iter().map(|variable| variable.as_ref().parse()).collect::<Result<_, EcosystemError>>()?,
        ..
    })
}

pub(crate) async fn image((docker, platform): (&Docker, &Platform), registry: &Client, (project, app): (&Project, &App), capture: Option<Capture>) -> Result<Runnable, DeploymentError> {
    let image = match (&app.source, capture) {
        (_, Some(capture)) => loaded(&capture, registry, (project, app), &nev![docker], &Secrets::inherited().names).await?,
        (Source::Image(source), None) => {
            let reference = &source.reference.reference;
            resolve_images((docker, platform), [reference], registry, NonZero::<usize>::MIN).await?.remove(reference).ok_or_else(|| missing(reference))??
        }
        (_, None) => return Err(missing(&app.id).into()),
    };
    Ok(docker.acquire(&image, Some(platform)).await?.into())
}

pub(crate) async fn discard_unneeded(docker: &Docker, project: &Project, known: &[Digest], needed: &[Digest], is_whole: bool, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let is_one_of = |held: &Image, among: &[Digest]| among.iter().any(|digest| held.has_digest(digest));
    let folder = format!("{NAMESPACE}/{}/", project.name);
    let is_ours = |held: &Image, image: &str| match image.parse::<Reference>() {
        Ok(name) if name.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()) => is_whole || is_one_of(held, known),
        name => (image == held.id.as_ref() || name.is_ok_and(|name| name.digest().is_some())) && is_one_of(held, known),
    };
    let pruned = docker.prune_images(None, |held, image| !is_ours(held, image) || is_one_of(held, needed), bound).await?;
    tracing::info!(project = project.name, images = pruned.len(), "removed what no release or session needs");
    Ok(())
}

async fn loaded(capture: &Capture, registry: &Client, (project, app): (&Project, &App), engines: &NEVec<&Docker>, held: &BTreeMap<String, SecretString>) -> Result<PinnedImage, DeploymentError> {
    let folder = format!("{NAMESPACE}/{}/{}", project.name, app.id.name());
    let repository = &Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), folder, String::new());
    Ok(Box::pin(capture.build(&Build { registry, repository, destination: Destination::Engines(engines), secrets: held, .. })).await?)
}

fn named<T>(app: &Name, outcome: Result<T, DeploymentError>) -> Either<(Name, T), (Name, DeploymentError)> {
    match outcome {
        Ok(held) => Either::Left((app.clone(), held)),
        Err(error) => Either::Right((app.clone(), error)),
    }
}
