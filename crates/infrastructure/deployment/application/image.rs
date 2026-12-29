use core::cmp::Ordering;
use core::num::NonZero;
use core::{future::ready, iter, pin::pin};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Files, NodePackage, Package, Source};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_build::ecosystems::evaluation::{Evaluation, Evaluator};
use zirbana_build::{Application, Artifact, BaseImages, Build, Builder, Capture, Content, Destination, Ecosystem, EcosystemError, SystemPackages, WorkingTree};
use zirbana_configuration::{GeneratedFile, ProjectError, SourceTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage, platforms};

use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::development::guest;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Sql};
use crate::ownership::NAMESPACE;
use crate::release::{Contents, Running};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Sources {
    host: Host,
    bound: NonZero<usize>,
    working: WorkingTree,
    evaluator: Evaluator,
    local: OnceCell<(Docker, Daemon)>,
    located: BTreeMap<Name, (Result<GeneratedFile, ProjectError>, OnceCell<(String, String)>)>,
}

impl Sources {
    pub(crate) fn tree(&self) -> impl core::fmt::Display { self.working.tree() }

    pub(crate) async fn open(host: &Host, declared: &[App], apps: &[&App], bound: NonZero<usize>, held: &BTreeMap<String, SecretString>) -> Result<Self, DeploymentError> {
        let readings = EngineHome::User(&host.home).path(Location::Directory(Directory::Readings));
        let evaluator = Evaluator { cache: Cache::new(readings, host.root.clone()), namespace: NAMESPACE, .. };
        let queries = host.sql.is_none().then(|| Sql::capture(host, apps.iter().copied(), |database| database.queries.is_some()));
        let (working, queries) = tokio::join!(WorkingTree::read(&host.root), OptionFuture::from(queries));
        let mut working = working?;
        let view = working.checkout(apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect()).await?;
        let view_root = fs_err::tokio::canonicalize(view.path()).await?;
        let secret = |name: &zirbana::names::VariableName| held.get(name.as_ref()).map(ExposeSecret::expose_secret);
        let locating = async {
            link_node_modules(host, &view_root, apps, bound).await;
            let tree = SourceTree { build_root: Some(&view_root), ..crate::configuration::source_tree(host, bound) };
            tree.locate(apps.iter().copied(), secret).await
        };
        let applications = declared.iter().filter_map(|app| app.source.base()).filter(|base| matches!(base, Base::Dotnet(_) | Base::Rust(_))).filter_map(|base| application(String::new(), base).ok());
        let retaining = evaluator.retain(&working, applications);
        let (located, retained) = tokio::join!(locating, retaining);
        drop(retained.inspect_err(|error| tracing::warn!(%error, "could not retain build readings")));
        let located = located?.into_iter().map(|(app, file)| (app.id.name().clone(), (file, OnceCell::new()))).collect();
        let host = Host { sql: queries.map(Arc::new).or_else(|| host.sql.clone()), ..host.clone() };
        Ok(Self { host, bound, working, evaluator, local: OnceCell::new(), located })
    }

    async fn generated(&self, app: &App) -> Result<Option<&(String, String)>, DeploymentError> {
        let name = app.id.name();
        let rendering = self.located.get(name).map(|(file, generated)| {
            generated.get_or_try_init(async || {
                let file = file.as_ref().map_err(|error| (name.clone(), error.clone()))?;
                let path = file.path.to_str().ok_or_else(|| io::Error::new(ErrorKind::InvalidFilename, file.path.display().to_string()))?;
                let render = Box::pin(crate::configuration::renderer(&self.host, [app], self.bound)).await?;
                Ok::<_, DeploymentError>((path.to_owned(), render(app, file.target)?))
            })
        });
        OptionFuture::from(rendering).await.transpose()
    }

    pub(crate) async fn write(&self, declared: &[App], app: &App) -> Result<Vec<PathBuf>, DeploymentError> {
        let files = self.generated(app).await?.map(|(path, text)| (app, Path::new(path), text.clone()));
        Ok(crate::configuration::place(&self.host, declared, files).await?.files)
    }

    pub(crate) async fn capture(
        &self,
        backend: &Name,
        app: &App,
        platforms: NEVec<Platform>,
        engine: Option<(&Docker, &Platform)>,
        held: &BTreeMap<String, SecretString>,
    ) -> Result<Capture, DeploymentError> {
        let content = match &app.source {
            Source::Image(source) => return Err(missing(&source.reference).into()),
            Source::Base(base) => Content::Application(application(backend.to_string(), base)?),
            Source::Files(Files { folder, from }) => Content::Files { folder: folder.to_path_buf(), from: from.as_ref().map(|base| application(backend.to_string(), base)).transpose()? },
            Source::Dockerfile(source) => Content::Dockerfile(zirbana_build::Dockerfile {
                path: source.path.to_path_buf(),
                context: source.context.as_ref().map(|context| context.to_path_buf()),
                target: source.target.clone(),
                arguments: build_arguments(&source.env)?,
                secrets: build_secrets(&source.secrets)?,
            }),
        };
        let request = zirbana_build::Image { content, platforms, generated: self.generated(app).await?.cloned().into_iter().collect(), .. };
        let evaluate = async |evaluation: Evaluation<'_>| {
            let (docker, platform) = match engine {
                Some(engine) => engine,
                None => self.local().await?,
            };
            self.evaluator.run(docker, platform, evaluation, held).await.map_err(DeploymentError::from)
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
        held: &BTreeMap<String, SecretString>,
    ) -> Vec<(Name, DeploymentError)> {
        let recalling = stream::iter(&apps).map(async |(app, ..)| self.recalled(reviewed(app.id.name())).await.transpose());
        let recalled = recalling.buffered(bound.get()).collect::<Vec<_>>().await;
        let built = iter::zip(&apps, &recalled).filter(|(_, found)| found.is_none()).map(|((app, ..), _)| *app).collect::<Vec<_>>();
        let opened = OptionFuture::from((!built.is_empty()).then(|| Sources::open(host, &self.document.apps, &built, bound, held))).await.transpose();
        let unopened = opened.map(|sources| self.sources = sources).err().map(Arc::new);
        let builds = &*self;
        let planning = stream::iter(iter::zip(apps, recalled)).map(async |((app, platforms, engine), found)| {
            let planned = match (found, &unopened) {
                (Some(found), _) => found.map(Some),
                (None, Some(error)) => Err(Arc::clone(error).into()),
                (None, None) => builds.captured(app, platforms, engine, saves, held).await,
            };
            planned.map(|planned| (app.id.name().clone(), planned)).map_err(|error| (app.id.name().clone(), error))
        });
        let (planned, failed) = planning.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        self.planned = planned;
        failed
    }

    async fn recalled(&self, reviewed: Option<Digest>) -> Result<Option<Planned>, DeploymentError> {
        let Some((repository, capture)) = self.repository.zip(reviewed) else { return Ok(None) };
        let found = Capture::find(&self.registry, repository, &capture).await?;
        Ok(found.map(|artifact| Planned { capture, artifact }))
    }

    async fn captured(
        &self,
        app: &App,
        platforms: Option<NEVec<Platform>>,
        engine: Option<(&Docker, &Platform)>,
        saves: bool,
        held: &BTreeMap<String, SecretString>,
    ) -> Result<Option<Planned>, DeploymentError> {
        let sources = self.sources.as_ref().ok_or_else(|| missing(&app.id))?;
        let source = match OptionFuture::from(platforms.map(|platforms| sources.capture(&self.document.backend, app, platforms, engine, held))).await.transpose() {
            Ok(Some(source)) => source,
            Ok(None) => return sources.generated(app).await.map(|_| None),
            Err(DeploymentError::Foreign(failure)) if failure.downcast_ref().is_some_and(DockerError::is_stopped) => return Ok(None),
            Err(error) => return Err(error),
        };
        let capture = source.definition().digest();
        let finding = self.repository.map(async |repository| self.registry.find(&source.definition().published_in(repository)).await);
        let published = OptionFuture::from(finding).await.transpose()?.flatten();
        let publishing = self.repository.filter(|_| saves && published.is_none()).map(|repository| source.publish(&self.registry, repository));
        OptionFuture::from(publishing).await.transpose()?;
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
        bound: NonZero<usize>,
    ) -> Vec<(Name, DeploymentError)>
    where
        E: IntoIterator<Item = (&'held Name, Option<(&'held Docker, &'held Platform)>)>,
    {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let registry = &self.registry;
        let references = apps.iter().flat_map(|(_, (contents, running), _)| contents.registry_images(running.images.values()));
        let published = references.unique().map(|reference| (reference.clone(), async move { registry.resolve(&reference).await.map_err(Arc::new) }.shared())).collect::<HashMap<_, _>>();
        let releases = apps.iter().map(|(app, (contents, _), _)| (*app, contents)).collect::<Vec<_>>();
        let targets = apps.into_iter().flat_map(|(app, (contents, running), engines)| engines.into_iter().map(move |(machine, engine)| (app, contents, running, machine, engine)));
        let restoring = stream::iter(targets).map(async |(app, contents, running, machine, engine)| {
            let settle = async {
                let at = |error: DeploymentError| error.at(Segment::Machine(machine.clone()));
                let digests = running.images.get(machine).into_iter().chain(running.images.values()).unique().collect::<Vec<_>>();
                let looking = engine.map(async |(docker, platform)| {
                    let candidates = stream::iter(digests.iter().copied())
                        .then(async |digest| docker.image(digest.as_ref(), Some(platform)).await.map(|image| image.map(|image| (digest, image))))
                        .try_filter_map(|found| ready(Ok(found)));
                    pin!(candidates).try_next().await
                });
                if let Some((digest, image)) = OptionFuture::from(looking).await.transpose().map_err(|error| at(error.into()))?.flatten() {
                    let local = contents.registry_images([digest]).next().map_or_else(|| image.reference(), |reference| PinnedImage::new(&reference, digest.clone(), None));
                    return Ok((machine.clone(), local));
                }
                let platform = engine.map(|(_, platform)| platform.clone()).or_else(|| offered(machine));
                let runs = |variant: &Platform| platform.as_ref().is_none_or(|own| platforms::compare(own, variant).is_some_and(Ordering::is_ge));
                let manifests = contents.registry_images(digests.iter().copied()).filter_map(|reference| published.get(&reference).cloned());
                let (kept, failed): (Vec<_>, Vec<_>) = join_all(manifests).await.into_iter().partition_result();
                match (kept.iter().find(|(_, variants)| variants.iter().any(runs)), failed.into_iter().find(|error| !error.is_missing_manifest())) {
                    (Some((image, _)), _) => Ok((machine.clone(), image.clone())),
                    (None, Some(unread)) => Err(at(unread.into())),
                    (None, None) => {
                        let variants = kept.iter().flat_map(|(_, variants)| variants).map(|variant| platforms::display(variant).to_string()).unique().join(", ");
                        let reason = match &contents.repository {
                            None => "the release used no registry".to_owned(),
                            Some(repository) if variants.is_empty() => format!("`{repository}` does not hold it either"),
                            Some(repository) => format!("`{repository}` holds it for {variants} alone"),
                        };
                        Err(DeploymentError::Unsupported { target: machine.clone(), reason: format!("holds no image {} of this release, and {reason}", digests.iter().format(" or ")) })
                    }
                }
            };
            (app, settle.await)
        });
        let mut restored = restoring.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().into_group_map();
        let (restored, failed) = releases.into_iter().partition_map(|(app, contents)| {
            let (images, failed): (BTreeMap<_, _>, Vec<_>) = restored.remove(app).into_iter().flatten().partition_result();
            match DeploymentError::all(failed) {
                Ok(()) => Either::Left((app.clone(), (contents.clone(), images))),
                Err(error) => Either::Right((app.clone(), error)),
            }
        });
        self.restored = restored;
        failed
    }

    pub(crate) async fn image(&self, app: &App, engines: &NEVec<Engine<'_>>, held: &BTreeMap<String, SecretString>) -> Result<PinnedImage, DeploymentError> {
        let first = engines.first();
        let restored = self.restored.get(app.id.name()).and_then(|(_, images)| images.get(first.machine.name()));
        let planned = self.planned.get(app.id.name()).and_then(Option::as_ref).map(|planned| &planned.artifact);
        let platforms = || engines.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>();
        let capture = match (restored, planned) {
            (Some(image), _) | (None, Some(Artifact::Image(image))) => return Ok(image.clone()),
            (None, Some(Artifact::Capture(capture))) => capture.on(platforms()),
            (None, None) => self.sources.as_ref().ok_or_else(|| missing(&app.id))?.capture(&self.document.backend, app, platforms(), Some((first.docker, first.platform)), held).await?,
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
    pub published: Option<PinnedImage>,
    pub volumes: BTreeSet<String>,
}

impl From<Image> for Runnable {
    fn from(image: Image) -> Self { Self { reference: image.reference(), published: None, volumes: image.config.into_iter().filter_map(|config| config.volumes).flatten().collect() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &impl ToString) -> DockerError { DockerError::Missing { subject: subject.to_string() } }

// --- [BUILD_INPUTS]

async fn link_node_modules(host: &Host, view: &Path, apps: &[&App], bound: NonZero<usize>) {
    let packages = apps.iter().filter_map(|app| match app.source.base() {
        Some(Base::Node(node)) => Some(&*node.package.path),
        _ => None,
    });
    let workspace = host.workspace();
    let link = async |directory: &Path| {
        let (folder, original) = (view.join(directory), workspace.join(directory));
        let installed = original.join("node_modules");
        let same_package = async {
            let manifest = |root: &Path| fs_err::tokio::read(root.join("package.json"));
            matches!(tokio::join!(manifest(&folder), manifest(&original)), (Ok(captured), Ok(current)) if captured == current)
        };
        let available = fs_err::tokio::metadata(&installed).await.is_ok_and(|entry| entry.is_dir())
            && fs_err::tokio::canonicalize(&folder).await.is_ok_and(|target| target.starts_with(view))
            && (workspace == host.root || same_package.await);
        let linking = async { fs_err::tokio::symlink(std::path::absolute(&installed)?, folder.join("node_modules")).await };
        match OptionFuture::from(available.then_some(linking)).await {
            Some(Err(error)) if error.kind() != ErrorKind::AlreadyExists => tracing::warn!(path = %folder.display(), %error, "could not link node_modules for configuration discovery"),
            _ => (),
        }
    };
    stream::iter(packages.flat_map(Path::ancestors).unique()).for_each_concurrent(bound.get(), link).await;
}

fn ecosystem(base: &Base) -> Ecosystem {
    match base {
        Base::Node(NodePackage { package: Package { path, .. }, include_workspace_root }) => Ecosystem::Node { folder: path.to_path_buf(), include_workspace_root: *include_workspace_root },
        Base::Python(Package { path, .. }) => Ecosystem::Python { folder: path.to_path_buf() },
        Base::Rust(Crate { package: Package { path, .. }, bin }) => Ecosystem::Rust { folder: path.to_path_buf(), binary: bin.as_ref().map(ToString::to_string) },
        Base::Dotnet(Package { path, .. }) => Ecosystem::Dotnet { project: path.to_path_buf() },
    }
}

fn application(project: String, base: &Base) -> Result<Application, EcosystemError> {
    let Package { build, cache, env, secrets, images, packages, .. } = base.package();
    let pinned = |image: &zirbana::app::source::ImageDigest| PinnedImage::new(&image.reference, image.digest.clone(), None);
    Ok(Application {
        project,
        ecosystem: ecosystem(base),
        command: build.clone(),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        arguments: build_arguments(env)?,
        secrets: build_secrets(secrets)?,
        images: images.as_ref().map(|images| BaseImages { builder: pinned(&images.builder), runtime: pinned(&images.runtime) }),
        packages: packages.as_ref().map_or_default(|packages| SystemPackages { builder: packages.builder.iter().cloned().collect(), runtime: packages.runtime.iter().cloned().collect() }),
    })
}

fn build_arguments(env: &BTreeMap<zirbana::names::VariableName, String>) -> Result<BTreeMap<zirbana_build::VariableName, String>, EcosystemError> {
    env.iter().map(|(name, value)| Ok((name.as_ref().parse()?, value.clone()))).collect()
}

fn build_secrets(secrets: &[zirbana::names::VariableName]) -> Result<BTreeSet<zirbana_build::VariableName>, EcosystemError> { secrets.iter().map(|name| name.as_ref().parse()).collect() }

// --- [IMAGES]

pub(crate) async fn image<'registry>(
    (docker, platform): (&Docker, &Platform),
    registry: (&Client, impl Future<Output = Result<&'registry Client, DeploymentError>>),
    (project, app): (&Project, &App),
    capture: Option<Capture>,
    held: &BTreeMap<String, SecretString>,
) -> Result<Runnable, DeploymentError> {
    let image = match (&app.source, capture) {
        (_, Some(capture)) => {
            let (first, supplied) = registry;
            let required = crate::accounts::requirements::build_registry(&app.source, false);
            let client = OptionFuture::from(required.then_some(supplied)).await.transpose()?.unwrap_or(first);
            loaded(&capture, client, (project, app), &nev![docker], held).await?
        }
        (Source::Image(source), None) => {
            let reference = &source.reference.reference;
            resolve_images((docker, platform), [reference], registry, NonZero::<usize>::MIN).await?.remove(reference).ok_or_else(|| missing(reference))??
        }
        (_, None) => return Err(missing(&app.id).into()),
    };
    let acquired = docker.acquire(&image, Some(platform)).await?;
    Ok(Runnable { published: Some(image), ..Runnable::from(acquired) })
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
