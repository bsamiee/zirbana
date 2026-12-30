use core::num::NonZero;
use core::{future::ready, iter, pin::pin};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::sync::Arc;

use bollard::models::ImageConfig;
use futures::future::{OptionFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::SecretSlice;
use serde_json::Value;
use zirbana::app::App;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_build::{Archives, Build, BuildError, Builder, Capture, Destination, Development, LockedRevision, VariableName, WorkingTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::Lock;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::{Client, PinnedImage, platforms};

use super::artifacts::{Artifact, Deferral, Holder, LostImage, LostRelease, Mismatch, Origin, ServingImage, Supply, Unstored};
use super::builders::{BuilderChoice, Builders, MachineEngine};
use super::sources::{BuildValues, Sources, missing};
use crate::DeploymentError;
use crate::containers::resolve_images;
use crate::errors::{both, unsupported_by};
use crate::host::Host;
use crate::host::ownership::NAMESPACE;
use crate::state::release::{BuildInputs, Contents, Release, ReleaseVersion};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Engine<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run Docker,
    pub platform: &'run Platform,
}

// --- [BUILDS]

struct ReleasedImages {
    images: BTreeMap<Name, Supply>,
    inputs: Option<BuildInputs>,
    lost: Option<LostImage>,
}

pub(crate) struct Builds<'definition> {
    pub registry: Arc<Client>,
    pub repository: Option<&'definition Reference>,
    pub document: &'definition Document,
    pub project: Project,
    pub builders: Builders<'definition>,
    pub sources: Option<Sources>,
    pub values: BTreeMap<Name, BuildValues>,
    pub artifacts: BTreeMap<Name, Artifact>,
}

impl Builds<'_> {
    pub(crate) async fn plan<'plan>(
        &mut self,
        host: &Host,
        apps: Vec<(&App, BuildValues, Result<NEVec<Platform>, Deferral>, Option<(&Docker, &Platform)>)>,
        (origin, serving, saves): (impl Fn(&Name) -> Origin<'plan>, impl Fn(&Name) -> Option<ServingImage<'plan>>, bool),
        engine_of: impl Fn(&Name) -> MachineEngine,
        bound: NonZero<usize>,
    ) -> Vec<(Name, DeploymentError)> {
        let recalling = stream::iter(&apps).map(async |(app, values, platforms, _)| self.recalled((*app, values), origin(app.id.name()), platforms.as_ref().ok()).await.transpose());
        let recalled = recalling.buffered(bound.get()).collect::<Vec<_>>().await;
        let built = iter::zip(&apps, &recalled).filter(|(_, found)| found.is_none()).map(|((app, values, ..), _)| (*app, values)).collect::<Vec<_>>();
        let opened = OptionFuture::from((!built.is_empty()).then(|| Sources::open(host, self.document, &built, bound, WorkingTree::read(&host.root, None)))).await.transpose();
        let unopened = opened.map(|sources| self.sources = sources).err().map(Arc::new);
        let builds = &*self;
        let planning = stream::iter(iter::zip(&apps, recalled)).map(async |((app, values, platforms, engine), found)| {
            let lost = if let Origin::Lost(lost) = origin(app.id.name()) { Some(lost) } else { None };
            let serving = lost.map(|lost| ServingImage { inputs: &lost.inputs, images: None }).or_else(|| serving(app.id.name()));
            let planning = async {
                let planned = match (found, &unopened) {
                    (Some(found), _) => found,
                    (None, Some(error)) => Err(Arc::clone(error).into()),
                    (None, None) => builds.captured((*app, values), platforms.clone(), (*engine, serving, lost), saves, &engine_of).await,
                }?;
                let choice = match (&planned, &platforms) {
                    (Artifact::Build { capture, .. }, Ok(platforms)) if builds.builders.are_declared() => builds.builders.choice(capture, platforms, &engine_of).await?,
                    (Artifact::Open { .. }, _) => BuilderChoice { pools: builds.builders.declared_pools().cloned().collect(), ..BuilderChoice::default() },
                    _ => BuilderChoice::default(),
                };
                Ok(planned.completed(choice, lost.cloned()))
            };
            let planned: Result<_, DeploymentError> = planning.await;
            planned.map(|planned| (app.id.name().clone(), planned)).map_err(|error| (app.id.name().clone(), unrepeated(lost, error)))
        });
        let (planned, failed): (Vec<_>, Vec<_>) = planning.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        self.artifacts.extend(planned);
        self.values = apps.into_iter().map(|(app, values, ..)| (app.id.name().clone(), values)).collect();
        failed
    }

    async fn recalled(&self, (app, values): (&App, &BuildValues), origin: Origin<'_>, platforms: Option<&NEVec<Platform>>) -> Result<Option<Artifact>, DeploymentError> {
        let reviewed = match origin {
            Origin::Promoted(release) => return self.promoted(app, release, platforms, values).await.map(Some),
            Origin::Reviewed(inputs) => Some(inputs.clone()),
            Origin::Lost(lost) => Some(lost.inputs.clone()),
            Origin::Release(_) | Origin::Source => None,
        };
        let Some(((repository, BuildInputs { capture, sources }), platforms)) = self.repository.zip(reviewed).zip(platforms) else { return Ok(None) };
        let found = Capture::find(&self.registry, repository, &capture, platforms, Some(&sources)).await?;
        Ok(found.map(|found| match found {
            zirbana_build::Artifact::Capture(capture) => Artifact::build(capture, Some(sources), None),
            zirbana_build::Artifact::Image(image) => Artifact::finished(image, BuildInputs { capture, sources }),
        }))
    }

    async fn inputs(
        &self,
        app: &App,
        capture: &Capture,
        platforms: &NEVec<Platform>,
        engine: Option<&Docker>,
        engine_of: impl Fn(&Name) -> MachineEngine,
    ) -> Result<Option<zirbana_build::Sources>, DeploymentError> {
        if !matches!(app.source, Source::Dockerfile(_)) {
            return Ok(Some(zirbana_build::Sources::default()));
        }
        let declared = self.builders.open(engine_of).await?;
        let own = OptionFuture::from(engine.filter(|_| declared.is_empty()).map(Builder::docker)).await.transpose()?;
        let builders = declared.into_iter().chain(own).collect::<Vec<_>>();
        match capture.sources(platforms, &Build { builders: &builders, registry: &self.registry, .. }).await {
            Ok(sources) => Ok(Some(sources)),
            Err(BuildError::Unresolved { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn captured(
        &self,
        (app, values): (&App, &BuildValues),
        platforms: Result<NEVec<Platform>, Deferral>,
        (engine, serving, lost): (Option<(&Docker, &Platform)>, Option<ServingImage<'_>>, Option<&LostRelease>),
        saves: bool,
        engine_of: impl Fn(&Name) -> MachineEngine,
    ) -> Result<Artifact, DeploymentError> {
        let sources = self.sources.as_ref().ok_or_else(|| missing(&app.id))?;
        let platforms = match platforms {
            Ok(platforms) => platforms,
            Err(waits_for) => return sources.generated(app).await.map(|_| Artifact::open(waits_for)),
        };
        let source = match sources.capture(&self.document.backend, app, engine, values).await {
            Ok(source) => source,
            Err(DeploymentError::Foreign(failure)) if failure.downcast_ref().is_some_and(DockerError::is_stopped) => return Ok(Artifact::open(Deferral::Docker)),
            Err(error) => return Err(error),
        };
        let capture = source.digest();
        lost.map_or(Ok(()), |lost| lost.require(&capture))?;
        let former = serving.map(|serving| serving.inputs.sources.clone());
        let unchanged = serving.filter(|serving| serving.inputs.capture == capture);
        let recorded = unchanged.map(|serving| serving.inputs.sources.clone());
        let finding = self.repository.map(async |repository| match self.registry.find(&source.reference(repository, &platforms, recorded.as_ref())).await? {
            None if recorded.is_some() => self.registry.find(&source.reference(repository, &platforms, None)).await,
            found => Ok(found),
        });
        let published = OptionFuture::from(finding).await.transpose()?.flatten();
        let publishing = self.repository.filter(|_| saves && published.is_none()).map(|repository| source.publish(&self.registry, repository));
        OptionFuture::from(publishing).await.transpose()?;
        Ok(match (published, recorded) {
            (None, Some(sources)) if let Some(images) = unchanged.and_then(|serving| serving.images) => Artifact::Transfer { images: images.clone(), inputs: Some(BuildInputs { capture, sources }) },
            (Some(image), _) => {
                let sources = zirbana_build::Sources::recorded(&self.registry, &image).await?;
                Artifact::finished(image, BuildInputs { capture, sources })
            }
            (None, Some(recorded)) => Artifact::build(Box::new(source), Some(recorded), former),
            (None, None) => {
                let sources = self.inputs(app, &source, &platforms, engine.map(|(docker, _)| docker), engine_of).await?;
                Artifact::build(Box::new(source), sources, former)
            }
        })
    }

    async fn promoted(&self, app: &App, Release { contents, running }: &Release, platforms: Option<&NEVec<Platform>>, values: &BuildValues) -> Result<Artifact, DeploymentError> {
        let name = app.id.name();
        let arguments = values.arguments.values().flatten().map(|(argument, value)| (argument, value.as_str())).collect::<BTreeSet<_>>();
        self.repository.ok_or_else(|| unregistered(name))?;
        let unsaved = || unsupported_by(name, "cannot be promoted, as no registry holds one image of that release with the files it was built from");
        let ((repository, inputs), digest) = contents.repository.as_deref().zip(running.inputs.as_ref()).zip(running.images.values().unique().exactly_one().ok()).ok_or_else(unsaved)?;
        let from = PinnedImage::new(&repository.as_ref().clone_with_digest(digest.to_string()), digest.clone());
        let (tested, capture) = tokio::join!(self.registry.resolve(&from.reference), Capture::fetch(&self.registry, &from));
        let (tested, capture) = both(tested.map_err(DeploymentError::from), capture.map_err(DeploymentError::from))?;
        let lacking = platforms.into_iter().flatten().filter(|platform| !tested.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
        let lacking = lacking.map(|platform| platforms::display(platform).to_string()).unique().collect::<Vec<_>>();
        let capture = capture.ok_or_else(unsaved)?;
        let differing = (&capture.arguments() ^ &arguments).into_iter().map(|(argument, _)| argument).collect::<BTreeSet<_>>();
        match (lacking.is_empty(), differing.is_empty()) {
            (true, true) => Ok(Artifact::Copy { from, inputs: inputs.clone() }),
            (true, false) => Err(unsupported_by(
                name,
                format!("was built with other values of {} than this environment gives. Read them as settings while the app runs, or build it here", differing.iter().format(", ")),
            )),
            (false, _) => Err(unsupported_by(name, format!("has no image for {} in that release", lacking.join(", ")))),
        }
    }

    pub(crate) fn awaited_pools(&self, graph: &Graph<Infrastructure>) -> BTreeMap<&Id<{ Kind::MachinePool }>, BTreeSet<Address>> {
        let is_changing = graph.iter().any(|change| change.action.is_change());
        let is_built = |app: &Address| is_changing && graph.iter().any(|change| change.action != Action::Keep && change.address == app.clone().child(Segment::Artifacts));
        let awaiting = self.artifacts.iter().map(|(app, artifact)| (Address::from(Segment::App(app.clone())), artifact)).filter(|(app, _)| is_built(app));
        grouped(awaiting.flat_map(|(app, artifact)| artifact.pools().map(move |pool| (pool, [app.clone()]))))
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let Some(artifact) = self.artifacts.get(app) else { return Ok(vec![Value::Null]) };
        let capture = artifact.capture().map(serde_json::to_value);
        let tree = self.sources.as_ref().map(|sources| sources.identity(app));
        capture.into_iter().chain(tree).collect()
    }

    // --- [RELEASED_IMAGES]

    pub(crate) async fn restore<'held>(
        &mut self,
        apps: impl IntoIterator<Item = (&'held Name, &'held Release, Vec<&'held Name>)>,
        engine: impl Fn(&Name) -> Option<(&'held Docker, &'held Platform)>,
        offered: impl Fn(&Name) -> Option<Platform>,
        bound: NonZero<usize>,
    ) -> (BTreeMap<Name, LostRelease>, Vec<(Name, DeploymentError)>) {
        let (outcomes, refused): (Vec<_>, Vec<_>) = self.supplies(apps, engine, offered, bound).await.into_iter().partition_map(|(app, outcome)| match outcome {
            Ok(released) => Either::Left((app, released)),
            Err(error) => Either::Right((app, error)),
        });
        let (lost, artifacts): (BTreeMap<_, _>, Vec<_>) = outcomes.into_iter().partition_map(|(app, ReleasedImages { images, inputs, lost })| match (lost, inputs) {
            (Some(image), Some(inputs)) => Either::Left((app, LostRelease { held: images, inputs, image })),
            (_, inputs) => Either::Right((app, Artifact::Transfer { images, inputs })),
        });
        self.artifacts.extend(artifacts);
        (lost, refused)
    }

    pub(crate) async fn serving<'held>(
        &self,
        apps: impl IntoIterator<Item = (&'held Name, &'held Release, Vec<&'held Name>)>,
        engine: impl Fn(&Name) -> Option<(&'held Docker, &'held Platform)>,
        offered: impl Fn(&Name) -> Option<Platform>,
        bound: NonZero<usize>,
    ) -> BTreeMap<Name, BTreeMap<Name, Supply>> {
        let supplied = self.supplies(apps.into_iter().filter(|_| self.repository.is_none()), engine, offered, bound).await;
        let whole = supplied.into_iter().filter_map(|(app, outcome)| if let Ok(ReleasedImages { images, inputs: Some(_), lost: None }) = outcome { Some((app, images)) } else { None });
        whole.filter(|(_, images)| !images.is_empty()).collect()
    }

    async fn supplies<'held>(
        &self,
        apps: impl IntoIterator<Item = (&'held Name, &'held Release, Vec<&'held Name>)>,
        engine: impl Fn(&Name) -> Option<(&'held Docker, &'held Platform)>,
        offered: impl Fn(&Name) -> Option<Platform>,
        bound: NonZero<usize>,
    ) -> Vec<(Name, Result<ReleasedImages, DeploymentError>)> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let (registry, project) = (&self.registry, &self.project);
        let references = apps.iter().flat_map(|(_, release, _)| release.published());
        let published = references.unique().map(|reference| (reference.clone(), async move { registry.resolve(&reference).await.map_err(Arc::new) }.shared())).collect::<HashMap<_, _>>();
        let targets = apps.iter().flat_map(|(app, release, machines)| machines.iter().map(move |machine| (*app, *release, *machine)));
        let restoring = stream::iter(targets).map(async |(app, Release { contents, running }, machine)| {
            let settle = async {
                let at = |error: DeploymentError| error.at(Segment::Machine(machine.clone()));
                let digests = running.image(machine).into_iter().chain(running.images.values()).unique().collect::<Vec<_>>();
                let own = engine(machine);
                let looking = own.map(async |(docker, platform)| found(docker, Some(platform), &digests).await);
                if let Some((digest, _)) = OptionFuture::from(looking).await.transpose().map_err(|error| at(error.into()))?.flatten() {
                    return Ok(Ok(Supply { image: pinned(project, contents, digest), holder: None }));
                }
                let known = own.map(|(_, platform)| platform.clone()).or_else(|| offered(machine));
                let platform = known.ok_or_else(|| at(unsupported_by(app, "comes back once this machine answers, as its platform is unknown until then")))?;
                let runs = |variant: &Platform| platforms::runs(&platform, variant);
                let manifests = contents.registry_images(digests.iter().copied()).filter_map(|reference| published.get(&reference).cloned());
                let (stored, failed): (Vec<_>, Vec<_>) = join_all(manifests).await.into_iter().partition_result();
                if let Some(stored) = stored.iter().find(|stored| stored.variants.iter().any(|variant| runs(&variant.platform))) {
                    return Ok(Ok(Supply { image: stored.image.clone(), holder: None }));
                }
                let holders =
                    running.images.keys().filter_map(ComputeTarget::try_as_machine_ref).map(Id::name).filter(|holder| *holder != machine).filter_map(|holder| Some((holder, engine(holder)?.0)));
                let looking = stream::iter(holders)
                    .then(async |(machine, holder)| Ok::<_, DockerError>(found(holder, Some(&platform), &digests).await?.map(|(digest, image)| ((machine, holder), digest, image))));
                let held = pin!(looking.try_filter_map(|held| ready(Ok(held)))).try_next().await;
                match (held, failed.into_iter().find(|error| error.kind() != ErrorKind::NotFound)) {
                    (Ok(Some(((from, holder), digest, image))), _) => {
                        let name = image.names.into_iter().next().unwrap_or_else(|| digest.to_string());
                        Ok(Ok(Supply { image: pinned(project, contents, digest), holder: Some(Holder { machine: from.clone(), docker: holder.clone(), name }) }))
                    }
                    (Ok(None), Some(unread)) => Err(at(unread.into())),
                    (Err(unread), _) => Err(at(unread.into())),
                    (Ok(None), None) => {
                        let platforms = stored.iter().flat_map(|stored| &stored.variants).map(|variant| platforms::display(&variant.platform).to_string()).collect::<BTreeSet<_>>();
                        Ok(Err(match contents.repository.as_deref().cloned() {
                            None => Unstored::WithoutRegistry,
                            Some(repository) if platforms.is_empty() => Unstored::Absent(repository),
                            Some(repository) => Unstored::OtherPlatforms { repository, platforms },
                        }))
                    }
                }
            };
            (app, settle.await.map(|supply| (machine.clone(), supply)))
        });
        let mut settled = restoring.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().into_group_map();
        let outcomes = apps.into_iter().map(|(app, Release { running, .. }, _)| {
            let (settled, failed): (Vec<_>, Vec<_>) = settled.remove(app).into_iter().flatten().partition_result();
            let (images, unstored): (BTreeMap<_, _>, Vec<_>) = settled.into_iter().partition_map(|(machine, supply)| match supply {
                Ok(supply) => Either::Left((machine, supply)),
                Err(unstored) => Either::Right(unstored),
            });
            let image = unstored.into_iter().next().map(|registry| LostImage { machines: running.images.keys().cloned().collect(), registry, mismatch: Mismatch::Unrecorded });
            let refusal = image.clone().filter(|_| running.inputs.is_none()).map_or(Ok(()), |image| Err(image.into()));
            (app.clone(), DeploymentError::all(failed).and(refusal).map(|()| ReleasedImages { images, inputs: running.inputs.clone(), lost: image }))
        });
        outcomes.collect()
    }

    // --- [IMAGES]

    pub(crate) async fn acquire(&self, app: &App, image: &PinnedImage, Engine { docker, platform, .. }: Engine<'_>) -> Result<Image, DockerError> {
        let own = local_repository(&self.project, app.id.name());
        let is_local = (image.reference.registry(), image.reference.repository()) == (own.registry(), own.repository());
        if is_local { built(docker, image, platform).await } else { docker.acquire(image, Some(platform)).await }
    }

    pub(crate) async fn image(&self, app: &App, engines: &NEVec<Engine<'_>>, engine_of: impl Fn(&Name) -> MachineEngine) -> Result<(PinnedImage, Option<BuildInputs>), DeploymentError> {
        let (first, name) = (engines.first(), app.id.name());
        let artifact = self.artifacts.get(name).ok_or_else(|| missing(&app.id))?;
        if let Some(supply) = artifact.supply(first.machine.name()) {
            return Ok((supply.provide(first.docker, first.platform).await?, artifact.inputs()));
        }
        let values = || self.values.get(name).ok_or_else(|| missing(&app.id));
        let (capture, sources, values) = match artifact {
            Artifact::Image { image, inputs, .. } => return Ok((image.clone(), Some(inputs.clone()))),
            Artifact::Transfer { .. } => return Err(missing(&app.id).into()),
            Artifact::Copy { from, inputs } => {
                let repository = self.repository.ok_or_else(|| unregistered(name))?;
                return Ok((Box::pin(Capture::promote(&self.registry, from, repository)).await?, Some(inputs.clone())));
            }
            Artifact::Build { capture, sources, .. } => (Cow::Borrowed(&**capture), sources.clone(), values()?),
            Artifact::Open { lost, .. } => {
                let (sources, values) = (self.sources.as_ref().ok_or_else(|| missing(&app.id))?, values()?);
                let engine = (!self.builders.are_declared()).then_some((first.docker, first.platform));
                let capture = sources.capture(&self.document.backend, app, engine, values).await?;
                lost.as_ref().map_or(Ok(()), |lost| lost.require(&capture.digest()))?;
                let sources = lost.as_ref().map(|lost| lost.inputs.sources.clone());
                (Cow::Owned(capture), sources, values)
            }
        };
        let platforms = engines.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>();
        let builders = if self.builders.are_declared() {
            let selected = self.builders.select(&capture, &platforms, engine_of).await?;
            selected.map_err(|reference| self.builders.awaiting(reference))?
        } else {
            let own = engines.iter().unique_by(|engine| platforms::display(engine.platform).to_string());
            join_all(own.map(|engine| self.builders.on(engine.machine.name(), engine.docker))).await.into_iter().collect::<Result<Vec<_>, _>>()?
        };
        let (engines, local) = (engines.nonempty_iter().map(|engine| (engine.docker, engine.platform)).collect(), local_repository(&self.project, app.id.name()));
        let destination = self.repository.map_or(Destination::Engines(&local, &engines), |repository| Destination::Registry(repository, &platforms));
        let build = Build { builders: &builders, registry: &self.registry, secrets: &values.secrets, cache: self.builders.cache(app), observer: first.docker.observer(), .. };
        let sources = match sources {
            Some(sources) => sources,
            None => capture.sources(&platforms, &build).await?,
        };
        let image = Box::pin(capture.build(destination, &Build { sources: Some(&sources).filter(|sources| !sources.is_empty()), ..build })).await?;
        Ok((image, Some(BuildInputs { capture: capture.digest(), sources })))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Runnable {
    pub reference: PinnedImage,
    pub inputs: Option<BuildInputs>,
    pub config: ImageConfig,
    pub revision: Option<Arc<LockedRevision>>,
}

impl Runnable {
    pub(crate) fn new(reference: PinnedImage, image: Image) -> Self { Self { reference, inputs: None, config: image.config.unwrap_or_default(), revision: None } }

    pub(crate) async fn released(
        (docker, platform): (&Docker, &Platform),
        project: &Project,
        ReleaseVersion { contents, images, .. }: &ReleaseVersion<'_>,
        on: &ComputeTarget,
    ) -> Result<Option<Self>, DockerError> {
        let digests = images.get(on).into_iter().chain(images.values()).unique().collect::<Vec<_>>();
        Ok(found(docker, Some(platform), &digests).await?.map(|(digest, image)| Self::new(pinned(project, contents, digest), image)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unregistered(app: &Name) -> DeploymentError { unsupported_by(app, "needs a `registry` in this environment, into which the tested image is copied") }

// --- [RELEASED_IMAGES]

async fn found<'digests>(docker: &Docker, platform: Option<&Platform>, digests: &[&'digests Digest]) -> Result<Option<(&'digests Digest, Image)>, DockerError> {
    let looking = stream::iter(digests.iter().copied()).then(async |digest| Ok::<_, DockerError>(docker.image(digest.as_ref(), platform).await?.map(|image| (digest, image))));
    pin!(looking.try_filter_map(|found| ready(Ok(found)))).try_next().await
}

fn pinned(project: &Project, contents: &Contents, digest: &Digest) -> PinnedImage {
    let reference = contents.registry_images([digest]).next().unwrap_or_else(|| local_repository(project, contents.app.id.name()).clone_with_digest(digest.to_string()));
    PinnedImage::new(&reference, digest.clone())
}

fn unrepeated(lost: Option<&LostRelease>, error: DeploymentError) -> DeploymentError {
    match (lost, error.find::<LostImage>()) {
        (Some(_), None) => error.during("build the image of its release again, as nobody holds it any more"),
        _ => error,
    }
}

// --- [IMAGES]

pub(crate) async fn pull((docker, platform): (&Docker, &Platform), registry: &Client, ImageDigest { reference, .. }: &ImageDigest) -> Result<Runnable, DeploymentError> {
    let image = resolve_images((docker, platform), [reference], registry, NonZero::<usize>::MIN).await?.remove(reference).ok_or_else(|| missing(reference))??;
    let acquired = docker.acquire(&image, Some(platform)).await?;
    Ok(Runnable::new(image, acquired))
}

pub(crate) fn image_volumes(image: Image) -> BTreeSet<String> { image.config.into_iter().filter_map(|config| config.volumes).flatten().collect() }

pub(crate) async fn load(
    (docker, platform): (&Docker, &Platform),
    registry: &Client,
    (project, app): (&Project, &App),
    (development, archives): (&Development, &Archives),
    secrets: &BTreeMap<VariableName, SecretSlice<u8>>,
) -> Result<(Runnable, Lock), DeploymentError> {
    let (repository, engines) = (local_repository(project, app.id.name()), nev![(docker, platform)]);
    let name = development.image().reference(&repository, &nev![platform.clone()], None);
    let builders = [Builder::docker(docker).await?];
    let build = &Build { builders: &builders, registry, secrets, observer: docker.observer(), .. };
    let building = archives.hold_image(&name, async || {
        let image = Box::pin(development.image().build(Destination::Engines(&repository, &engines), build)).await?;
        let built = built(docker, &image, platform).await?;
        Ok::<_, DeploymentError>(Runnable::new(image, built))
    });
    let (built, revision) = tokio::join!(building, development.revision(archives, build));
    let (runnable, held) = built?;
    Ok((Runnable { revision: Some(Arc::new(revision?)), ..runnable }, held))
}

async fn built(docker: &Docker, image: &PinnedImage, platform: &Platform) -> Result<Image, DockerError> { docker.image(image.digest.as_ref(), Some(platform)).await?.ok_or_else(|| missing(image)) }

pub(crate) async fn discard_unneeded(docker: &Docker, project: &Project, known: &[Digest], needed: &[Digest], is_whole: bool, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let is_one_of = |held: &Image, among: &[Digest]| among.iter().any(|digest| held.has_digest(digest));
    let folder = format!("{NAMESPACE}/{}/", project.name);
    let is_ours = |held: &Image, image: &str| match image.parse::<Reference>() {
        Ok(name) if name.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()) => is_whole || is_one_of(held, known),
        name => (image == held.id.as_ref() || name.is_ok_and(|name| name.digest().is_some())) && is_one_of(held, known),
    };
    let pruned = docker.prune_images(|held, image| !is_ours(held, image) || is_one_of(held, needed), bound).await?;
    tracing::info!(project = project.name, images = pruned.len(), "removed what no release or session needs");
    Ok(())
}

fn local_repository(project: &Project, app: &Name) -> Reference { Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), format!("{NAMESPACE}/{}/{app}", project.name), String::new()) }
