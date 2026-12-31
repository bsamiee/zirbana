use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::Arc;

use bollard::models::ImageConfig;
use futures::future::{OptionFuture, join_all};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Os, Platform};
use secrecy::SecretSlice;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::secrets;
use zirbana_build::{Archives, Build, BuildError, Builder, Capture, Destination, Development, LockedRevision, VariableName, WorkingTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Docker, DockerError, Project, ProjectClient};
use zirbana_filesystem::locks::Lock;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{Client, PinnedImage, RegistryError, ResolvedImage, platforms};

use super::artifacts::{Artifact, Deferral, Holder, ImagePlan, ImageRequest, LostImage, Origin, Supply, Unstored};
use super::builders::{Builders, Engines};
use super::sources::{BuildValues, Sources, missing};
use crate::DeploymentError;
use crate::accounts::requirements::build_registry;
use crate::definition::values::Suppliers;
use crate::errors::{both, unsupported_by};
use crate::host::ownership::NAMESPACE;
use crate::host::paths::Location;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::release::{BuildInputs, Contents, Release, ReleaseVersion};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Engine<'run> {
    pub machine: &'run Id<{ Kind::Machine }>,
    pub docker: &'run Docker,
    pub platform: &'run Platform,
}

// --- [RELEASED_IMAGES]

pub(crate) struct ReleasedImage<'run> {
    registry: &'run Client,
    project: &'run Project,
    contents: &'run Contents,
    images: &'run BTreeMap<ComputeTarget, Digest>,
    published: OnceCell<(Vec<ResolvedImage>, Option<Arc<RegistryError>>)> = OnceCell::const_new(),
}

impl<'run> ReleasedImage<'run> {
    pub(crate) const fn new(registry: &'run Client, project: &'run Project, contents: &'run Contents, images: &'run BTreeMap<ComputeTarget, Digest>) -> Self {
        Self { registry, project, contents, images, .. }
    }

    pub(crate) fn holders(&self, machine: &Name) -> impl Iterator<Item = &'run Id<{ Kind::Machine }>> {
        self.images.keys().filter_map(ComputeTarget::try_as_machine_ref).filter(move |other| other.name() != machine)
    }

    async fn published(&self) -> &(Vec<ResolvedImage>, Option<Arc<RegistryError>>) {
        let resolving = self.published.get_or_init(async || {
            let images = self.images.values().unique().filter_map(|digest| Some(PinnedImage::new(&self.contents.registry_images([digest]).next()?, digest.clone())));
            let resolved = join_all(images.map(async |image| self.registry.resolve(&image.reference).await)).await;
            let (stored, failed): (Vec<_>, Vec<_>) = resolved.into_iter().partition_result();
            (stored, failed.into_iter().find(|failure| failure.kind() != ErrorKind::NotFound).map(Arc::new))
        });
        resolving.await
    }

    pub(crate) async fn supply(
        &self,
        machine: &Name,
        engine: Option<&Docker>,
        platform: &Platform,
        holders: impl Stream<Item = Result<(Name, Docker), DeploymentError>>,
    ) -> Result<Result<Supply, Unstored>, DeploymentError> {
        let own = self.images.iter().find(|(on, _)| on.try_as_machine_ref().is_some_and(|on| on.name() == machine)).map(|(_, digest)| digest);
        let digests = own.into_iter().chain(self.images.values()).unique().collect::<Vec<_>>();
        if let Some(docker) = engine
            && let Some((digest, _)) = found(docker, Some(platform), &digests).await?
        {
            return Ok(Ok(Supply { image: pinned(self.project, self.contents, digest), holder: None }));
        }
        let (stored, unread) = self.published().await;
        let runs = |stored: &&ResolvedImage| stored.variants.iter().any(|variant| platforms::runs(platform, &variant.platform));
        let published = match (stored.iter().filter(runs).min_by_key(|stored| own != Some(&stored.image.digest)), unread) {
            (Some(stored), _) => Ok(Some(Supply { image: stored.image.clone(), holder: None })),
            (None, Some(unread)) => Err(DeploymentError::from(Arc::clone(unread))),
            (None, None) => Ok(None),
        };
        let sending = holders.then(async |holder| {
            let (machine, docker) = holder?;
            let held = found(&docker, Some(platform), &digests).await?;
            Ok(held.map(|(digest, image)| {
                let name = image.names.into_iter().next().unwrap_or_else(|| digest.to_string());
                Supply { image: pinned(self.project, self.contents, digest), holder: Some(Holder { machine, docker, name }) }
            }))
        });
        let supply = first(stream::iter([published]).chain(sending)).await?;
        Ok(supply.ok_or_else(|| {
            let platforms = stored.iter().flat_map(|stored| &stored.variants).map(|variant| platforms::display(&variant.platform).to_string()).collect::<BTreeSet<_>>();
            match self.contents.registry_images(self.images.values()).next() {
                None => Unstored::WithoutRegistry,
                Some(repository) if platforms.is_empty() => Unstored::Absent(repository),
                Some(repository) => Unstored::OtherPlatforms { repository, platforms },
            }
        }))
    }
}

// --- [BUILDS]

pub(crate) struct Builds<'definition> {
    pub builders: Builders<'definition>,
    pub registry: Arc<Client>,
    pub sources: Option<Sources>,
    pub artifacts: BTreeMap<Name, Artifact>,
}

impl Builds<'_> {
    fn repository(&self) -> Option<&Reference> { self.builders.repository().map(AsRef::as_ref) }

    pub(crate) async fn settle<S: Suppliers>(
        &mut self,
        requests: &[ImageRequest<'_>],
        state: Option<&Snapshot>,
        suppliers: impl Fn(&App) -> S,
        engines: &Engines<'_>,
        saves: bool,
    ) -> Vec<DeploymentError> {
        let bound = self.builders.run.parallel.get();
        let located = |app: &App, error: DeploymentError| error.at(Segment::App(app.id.name().clone()));
        let builds = &*self;
        let finding = stream::iter(requests).map(async |request| {
            let known = builds.known(request, &suppliers, engines).await;
            known.map(|artifact| (request, artifact)).map_err(|error| located(request.app, error))
        });
        let (known, refused): (Vec<_>, Vec<_>) = finding.buffered(bound).collect::<Vec<_>>().await.into_iter().partition_result();
        let (open, settled): (Vec<_>, Vec<_>) = known.into_iter().partition(|(_, artifact)| matches!(artifact.image, ImagePlan::Open { .. }));
        let values = open.iter().map(|(request, artifact)| (request.app, &artifact.values)).collect::<Vec<_>>();
        let opening = (!values.is_empty()).then(|| Sources::open(&self.builders, &values, WorkingTree::read(&self.builders.host.root, None)));
        let opened = OptionFuture::from(opening).await.transpose();
        let unopened = opened.map(|sources| self.sources = sources).err().map(Arc::new);
        let builds = &*self;
        let capturing = stream::iter(open).map(async |(request, artifact)| {
            let is_lost = artifact.lost().is_some();
            let captured = match &unopened {
                Some(error) => Err(Arc::clone(error).into()),
                None => builds.captured(request, artifact, state, engines, saves).await,
            };
            captured.map(|artifact| (request, artifact)).map_err(|error| located(request.app, unrepeated(is_lost, error)))
        });
        let (captured, failed): (Vec<_>, Vec<_>) = capturing.buffered(bound).collect::<Vec<_>>().await.into_iter().partition_result();
        self.artifacts = settled.into_iter().chain(captured).map(|(request, artifact)| (request.app.id.name().clone(), artifact)).collect();
        refused.into_iter().chain(failed).collect()
    }

    // --- [KNOWN_IMAGES]

    async fn known<S: Suppliers>(&self, request: &ImageRequest<'_>, suppliers: impl Fn(&App) -> S, engines: &Engines<'_>) -> Result<Artifact, DeploymentError> {
        let ImageRequest { app, origin, machines, platforms } = request;
        let (resolved, platforms) = (|| BuildValues::resolve(self.builders.values(), app, &suppliers), platforms.as_ref());
        let (supplies, lost, recorded) = match origin {
            Origin::Promoted(release) => {
                let values = resolved()?;
                let image = self.promoted(app, release, platforms.ok(), &values).await?;
                return Ok(Artifact { supplies: BTreeMap::new(), values, image });
            }
            Origin::Release(release) => match self.supplies(release, machines, engines).await? {
                (supplies, None) => return Ok(Artifact { supplies, values: BuildValues::default(), image: ImagePlan::Supplied(release.running.inputs.clone()) }),
                (_, Some(lost)) if lost.inputs.is_none() => return Err(lost.into()),
                (supplies, lost) => (supplies, lost, release.running.inputs.as_ref()),
            },
            Origin::Reviewed(inputs) => (BTreeMap::new(), None, Some(*inputs)),
            Origin::Source | Origin::Unreviewed => (BTreeMap::new(), None, None),
        };
        let values = resolved()?;
        let recalling = recorded.zip(self.repository()).zip(platforms.ok()).map(async |((inputs, repository), platforms)| {
            Ok::<_, DeploymentError>(match Capture::find(&self.registry, repository, &inputs.capture, platforms, Some(&inputs.sources)).await? {
                None => None,
                Some(zirbana_build::Artifact::Image(image)) => Some(ImagePlan::Finished(image, inputs.clone())),
                Some(zirbana_build::Artifact::Capture(capture)) => {
                    let choice = self.builders.choice(&capture, platforms, engines).await?;
                    Some(ImagePlan::Build { capture, sources: Ok(inputs.sources.clone()), former: None, choice })
                }
            })
        });
        let recalled = OptionFuture::from(recalling).await.transpose().map_err(|error| unrepeated(lost.is_some(), error))?;
        let image = recalled.flatten().unwrap_or_else(|| ImagePlan::Open { waits_for: platforms.err().cloned().unwrap_or(Deferral::Files), lost });
        Ok(Artifact { supplies, values, image })
    }

    async fn promoted(&self, app: &App, Release { contents, running }: &Release, platforms: Option<&NEVec<Platform>>, values: &BuildValues) -> Result<ImagePlan, DeploymentError> {
        let name = app.id.name();
        let arguments = values.arguments.values().flatten().map(|(argument, value)| (argument, value.as_str())).collect::<BTreeSet<_>>();
        self.repository().ok_or_else(|| unregistered(name))?;
        let unsaved = || unsupported_by(name, "cannot be promoted, as no registry holds one image of that release with the files it was built from");
        let digest = running.images.values().unique().exactly_one().ok();
        let ((repository, digest), inputs) = contents.repository.as_deref().zip(digest).zip(running.inputs.clone()).ok_or_else(unsaved)?;
        let from = PinnedImage::new(&repository.as_ref().clone_with_digest(digest.to_string()), digest.clone());
        let (tested, capture) = tokio::join!(self.registry.resolve(&from.reference), Capture::fetch(&self.registry, &from));
        let (tested, capture) = both(tested.map_err(DeploymentError::from), capture.map_err(DeploymentError::from))?;
        let lacking = platforms.into_iter().flatten().filter(|platform| !tested.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
        let lacking = lacking.map(|platform| platforms::display(platform).to_string()).unique().collect::<Vec<_>>();
        let capture = capture.ok_or_else(unsaved)?;
        let differing = (&capture.arguments() ^ &arguments).into_iter().map(|(argument, _)| argument).collect::<BTreeSet<_>>();
        match (lacking.is_empty(), differing.is_empty()) {
            (true, true) => Ok(ImagePlan::Copy(from, inputs)),
            (true, false) => Err(unsupported_by(
                name,
                format!("was built with other values of {} than this environment gives. Read them as settings while the app runs, or build it here", differing.iter().format(", ")),
            )),
            (false, _) => Err(unsupported_by(name, format!("has no image for {} in that release", lacking.join(", ")))),
        }
    }

    async fn supplies(&self, Release { contents, running }: &Release, machines: &[&Name], engines: &Engines<'_>) -> Result<(BTreeMap<Name, Supply>, Option<LostImage>), DeploymentError> {
        let released = ReleasedImage::new(&self.registry, &self.builders.project, contents, &running.images);
        let settling = stream::iter(machines).map(async |&machine| {
            let supplying = async {
                let unread = || unsupported_by(contents.app.id.name(), "comes back once this machine answers, as its platform is unknown until then");
                let platform = engines.platform(machine).ok_or_else(unread)?;
                let holders = released.holders(machine).filter_map(|other| Some(Ok((other.name().clone(), engines.docker(other.name())?.clone()))));
                released.supply(machine, engines.docker(machine), platform, stream::iter(holders)).await
            };
            supplying.await.map(|supply| (machine.clone(), supply)).map_err(|error| error.at(Segment::Machine(machine.clone())))
        });
        let settled = settling.buffered(self.builders.run.parallel.get()).collect::<Vec<_>>().await;
        let (supplies, unstored): (BTreeMap<_, _>, Vec<_>) = DeploymentError::collected(settled)?.into_iter().partition_map(|(machine, supply)| match supply {
            Ok(supply) => Either::Left((machine, supply)),
            Err(unstored) => Either::Right(unstored),
        });
        let lost = unstored.into_iter().next().map(|registry| LostImage { machines: running.images.keys().cloned().collect(), registry, inputs: running.inputs.clone() });
        Ok((supplies, lost))
    }

    // --- [CAPTURES]

    async fn captured(&self, request: &ImageRequest<'_>, artifact: Artifact, state: Option<&Snapshot>, engines: &Engines<'_>, saves: bool) -> Result<Artifact, DeploymentError> {
        let (app, sources) = (request.app, self.sources.as_ref().ok_or_else(|| missing(&request.app.id))?);
        let Ok(platforms) = &request.platforms else {
            sources.generated(app).await?;
            return Ok(artifact);
        };
        let (is_apart, named, lost) = (self.builders.are_declared(), self.builders.environment, artifact.lost().cloned());
        let building = named.machines.iter().filter(|machine| !is_apart || named.builds.reserves(machine)).map(|machine| machine.id.name());
        let engine = request.machines.iter().copied().filter(|_| !is_apart).chain(building).find_map(|machine| engines.answering(machine));
        let capture = match sources.capture(app, engine, &artifact.values).await {
            Err(DeploymentError::Foreign(failure)) if failure.downcast_ref().is_some_and(DockerError::is_stopped) =>
                return Ok(Artifact { image: ImagePlan::Open { waits_for: Deferral::Docker, lost }, ..artifact }),
            captured => captured?,
        };
        let (digest, repository) = (capture.digest(), self.repository());
        lost.iter().try_for_each(|lost| lost.require(&digest))?;
        let current = state.filter(|_| lost.is_none()).and_then(|state| Release::read(state.record(&Address::from(&app.id).child(Segment::Release))?.current.as_ref()?));
        let former = lost.as_ref().and_then(|lost| lost.inputs.as_ref()).or_else(|| current.as_ref()?.running.inputs.as_ref());
        let recorded = former.filter(|former| former.capture == digest).map(|former| &former.sources);
        let names = repository.map_or_default(|repository| recorded.map(Some).into_iter().chain([None]).map(|sources| capture.reference(repository, platforms, sources)).collect::<Vec<_>>());
        if let Some(image) = first(stream::iter(names).then(async |name| self.registry.find(&name).await)).await? {
            let sources = zirbana_build::Sources::recorded(&self.registry, &image).await?;
            return Ok(Artifact { image: ImagePlan::Finished(image, BuildInputs { capture: digest, sources }), ..artifact });
        }
        OptionFuture::from(repository.filter(|_| saves).map(|repository| capture.publish(&self.registry, repository))).await.transpose()?;
        if let (None, Some(sources), Some(release)) = (repository, recorded, &current)
            && let Ok((supplies, None)) = self.supplies(release, &request.machines, engines).await
            && !supplies.is_empty()
        {
            return Ok(Artifact { supplies, image: ImagePlan::Supplied(Some(BuildInputs { capture: digest, sources: sources.clone() })), ..artifact });
        }
        let sources = match recorded {
            Some(sources) => Ok(sources.clone()),
            None => self.base_images(app, &capture, platforms, engine.map(|(docker, _)| docker), engines).await?,
        };
        let (choice, former) = (self.builders.choice(&capture, platforms, engines).await?, former.map(|former| former.sources.clone()));
        Ok(Artifact { image: ImagePlan::Build { capture: Box::new(capture), sources, former, choice }, ..artifact })
    }

    async fn base_images(
        &self,
        app: &App,
        capture: &Capture,
        platforms: &NEVec<Platform>,
        engine: Option<&Docker>,
        engines: &Engines<'_>,
    ) -> Result<Result<zirbana_build::Sources, Deferral>, DeploymentError> {
        if !matches!(app.source, Source::Dockerfile(_)) {
            return Ok(Ok(zirbana_build::Sources::default()));
        }
        let declared = self.builders.open(engines).await?;
        let own = OptionFuture::from(engine.filter(|_| declared.is_empty()).map(Builder::docker)).await.transpose()?;
        let builders = declared.into_iter().chain(own).collect::<Vec<_>>();
        match capture.sources(platforms, &Build { builders: &builders, registry: &self.registry, .. }).await {
            Ok(sources) => Ok(Ok(sources)),
            Err(BuildError::Unresolved { input }) => Ok(Err(Deferral::Input(input))),
            Err(error) => Err(error.into()),
        }
    }

    // --- [QUESTIONS]

    pub(crate) fn awaited_pools(&self, graph: &Graph<Infrastructure>) -> BTreeMap<&Id<{ Kind::MachinePool }>, BTreeSet<Address>> {
        let is_changing = graph.iter().any(|change| change.action.is_change());
        let is_built = |app: &Address| is_changing && graph.iter().any(|change| change.action != Action::Keep && change.address == app.clone().child(Segment::Artifacts));
        let awaiting = self.artifacts.iter().map(|(app, artifact)| (Address::from(Segment::App(app.clone())), artifact)).filter(|(app, _)| is_built(app));
        let pools = awaiting.flat_map(|(app, artifact)| {
            let pools = match &artifact.image {
                ImagePlan::Build { choice, .. } => choice.pools.iter().collect(),
                ImagePlan::Open { .. } => self.builders.declared_pools().collect(),
                ImagePlan::Copy(..) | ImagePlan::Finished(..) | ImagePlan::Supplied(_) => Vec::new(),
            };
            pools.into_iter().map(move |pool| (pool, [app.clone()]))
        });
        grouped(pools)
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let Some(artifact) = self.artifacts.get(app) else { return Ok(vec![Value::Null]) };
        let capture = artifact.capture().map(serde_json::to_value);
        let tree = self.sources.as_ref().map(|sources| sources.identity(app));
        capture.into_iter().chain(tree).collect()
    }

    // --- [IMAGES]

    pub(crate) async fn acquire(&self, app: &App, declared: Option<&PinnedImage>, receivers: Vec<Engine<'_>>, engines: &Engines<'_>) -> Vec<Result<(ComputeTarget, Runnable), DeploymentError>> {
        let (supplies, local) = (self.artifacts.get(app.id.name()).map(|artifact| &artifact.supplies), local_repository(&self.builders.project, app.id.name()));
        let groups = receivers.into_iter().into_group_map_by(|engine| match supplies.and_then(|supplies| supplies.get(engine.machine.name())) {
            Some(_) => Some(engine.machine.to_string()),
            None => (declared.is_none() && self.repository().is_none()).then(|| platforms::display(engine.platform).to_string()),
        });
        let acquiring = groups.into_values().filter_map(NEVec::try_from_vec).map(async |group| {
            let (image, inputs) = match declared {
                Some(image) => (image.clone(), None),
                None => Box::pin(self.image(app, &group, engines)).await?,
            };
            let is_local = (image.reference.registry(), image.reference.repository()) == (local.registry(), local.repository());
            let acquiring = stream::iter(&group).map(async |&Engine { machine, docker, platform }| {
                let acquired = if is_local { built(docker, &image, platform).await } else { docker.acquire(&image, Some(platform)).await };
                let acquired = acquired.map_err(|error| DeploymentError::from(error).at(Address::from(machine)))?;
                Ok::<_, DeploymentError>((ComputeTarget::from(machine.clone()), Runnable { inputs: inputs.clone(), ..Runnable::new(image.clone(), acquired) }))
            });
            Ok::<_, DeploymentError>(acquiring.buffered(self.builders.run.parallel.get()).collect::<Vec<_>>().await)
        });
        join_all(acquiring).await.into_iter().flat_map(|group| group.unwrap_or_else(|error| vec![Err(error)])).collect()
    }

    pub(crate) async fn image(&self, app: &App, receivers: &NEVec<Engine<'_>>, engines: &Engines<'_>) -> Result<(PinnedImage, Option<BuildInputs>), DeploymentError> {
        let (first, name) = (receivers.first(), app.id.name());
        let artifact = self.artifacts.get(name).ok_or_else(|| missing(&app.id))?;
        let values = &artifact.values;
        let (capture, sources) = match (&artifact.image, artifact.supplies.get(first.machine.name())) {
            (_, Some(supply)) => return Ok((supply.provide(first.docker, first.platform).await?, artifact.inputs())),
            (ImagePlan::Supplied(_), None) => return Err(missing(&app.id).into()),
            (ImagePlan::Finished(image, inputs), None) => return Ok((image.clone(), Some(inputs.clone()))),
            (ImagePlan::Copy(from, inputs), None) => {
                let repository = self.repository().ok_or_else(|| unregistered(name))?;
                return Ok((Box::pin(Capture::promote(&self.registry, from, repository)).await?, Some(inputs.clone())));
            }
            (ImagePlan::Build { capture, sources, .. }, None) => (Cow::Borrowed(&**capture), sources.as_ref().ok().cloned()),
            (ImagePlan::Open { lost, .. }, None) => {
                let engine = (!self.builders.are_declared()).then_some((first.docker, first.platform));
                let capture = self.sources.as_ref().ok_or_else(|| missing(&app.id))?.capture(app, engine, values).await?;
                lost.iter().try_for_each(|lost| lost.require(&capture.digest()))?;
                (Cow::Owned(capture), lost.as_ref().and_then(|lost| Some(lost.inputs.as_ref()?.sources.clone())))
            }
        };
        let platforms = receivers.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>();
        let builders = if self.builders.are_declared() {
            self.builders.reach_registries().await?;
            self.builders.select(&capture, &platforms, engines).await?
        } else {
            let own = receivers.iter().unique_by(|engine| platforms::display(engine.platform).to_string());
            join_all(own.map(|engine| self.builders.on(engine.machine.name(), engine.docker))).await.into_iter().collect::<Result<Vec<_>, _>>()?
        };
        let (receivers, local) = (receivers.nonempty_iter().map(|engine| engine.docker).collect(), local_repository(&self.builders.project, name));
        let destination = self.repository().map_or(Destination::Engines(&local, &receivers), |repository| Destination::Registry(repository, &platforms));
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

    pub(crate) async fn published(registry: &Client, reference: &Reference) -> Result<Self, DeploymentError> {
        #[derive(Deserialize)]
        struct Published {
            config: Option<ImageConfig>,
        }
        let ResolvedImage { image, variants, .. } = registry.resolve(reference).await?;
        let linux = variants.iter().find(|variant| *variant.platform.os() == Os::Linux).map_or(&image.digest, |variant| &variant.manifest);
        let Published { config } = registry.configuration(&image.with_digest(linux.clone())).await?;
        Ok(Self { reference: image, inputs: None, config: config.unwrap_or_default(), revision: None })
    }

    pub(crate) async fn released((docker, platform): (&Docker, &Platform), project: &Project, release: &ReleaseVersion<'_>, on: &ComputeTarget) -> Result<Option<Self>, DockerError> {
        let digests = release.images.get(on).into_iter().chain(release.images.values()).unique().collect::<Vec<_>>();
        Ok(found(docker, Some(platform), &digests).await?.map(|(digest, image)| Self::new(pinned(project, release.contents, digest), image)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReleaseVersion<'_> {
    pub(crate) fn published(&self, on: &ComputeTarget) -> Option<PinnedImage> {
        let digest = self.images.get(on).or_else(|| self.images.values().next())?;
        self.contents.registry_images([digest]).next().map(|reference| PinnedImage::new(&reference, digest.clone()))
    }
}

fn unregistered(app: &Name) -> DeploymentError { unsupported_by(app, "needs a `registry` in this environment, into which the tested image is copied") }

// --- [RELEASED_IMAGES]

async fn first<T, E>(sources: impl Stream<Item = Result<Option<T>, E>>) -> Result<Option<T>, E> {
    let searched = sources.map(Ok).try_fold(None, async |unread, answer| match answer {
        Ok(Some(found)) => Err(found),
        Ok(None) => Ok(unread),
        Err(failure) => Ok(unread.or(Some(failure))),
    });
    match searched.await {
        Err(found) => Ok(Some(found)),
        Ok(None) => Ok(None),
        Ok(Some(unread)) => Err(unread),
    }
}

async fn found<'digests>(docker: &Docker, platform: Option<&Platform>, digests: &[&'digests Digest]) -> Result<Option<(&'digests Digest, Image)>, DockerError> {
    first(stream::iter(digests.iter().copied()).then(async |digest| Ok(docker.image(digest.as_ref(), platform).await?.map(|image| (digest, image))))).await
}

fn pinned(project: &Project, contents: &Contents, digest: &Digest) -> PinnedImage {
    let reference = contents.registry_images([digest]).next().unwrap_or_else(|| local_repository(project, contents.app.id.name()).clone_with_digest(digest.to_string()));
    PinnedImage::new(&reference, digest.clone())
}

fn unrepeated(is_lost: bool, error: DeploymentError) -> DeploymentError {
    if is_lost && error.find::<LostImage>().is_none() { error.during("build the image of its release again, as nobody holds it any more") } else { error }
}

// --- [IMAGES]

impl Context<'_> {
    pub(crate) async fn pull_image(&self, docker: &Docker, platform: &Platform, ImageDigest { reference, .. }: &ImageDigest) -> Result<Runnable, DeploymentError> {
        let image = docker.resolve(reference, platform, &*self.registry()?).await?;
        let acquired = docker.acquire(&image, Some(platform)).await?;
        Ok(Runnable::new(image, acquired))
    }

    pub(crate) fn development_registry(&self, app: &App) -> Result<Arc<Client>, InvalidHost> {
        let needs_login = matches!(self.secret_sources().suppliers, secrets::Source::Environment {}) || build_registry(&app.source, false);
        if needs_login { self.registry() } else { self.public_registry() }
    }

    pub(crate) async fn develop_image(
        &self,
        docker: &Docker,
        platform: &Platform,
        app: &App,
        development: &Development,
        secrets: &BTreeMap<VariableName, SecretSlice<u8>>,
    ) -> Result<(Runnable, Lock), DeploymentError> {
        let registry = self.development_registry(app)?;
        let archives = Archives::new(self.home().path(Location::Revisions { project: &self.project.name }));
        let (repository, engines) = (local_repository(&self.project, app.id.name()), nev![docker]);
        let name = development.image().reference(&repository, &nev![platform.clone()], None);
        let builders = [Builder::docker(docker).await?];
        let build = &Build { builders: &builders, registry: &registry, secrets, observer: docker.observer(), .. };
        let building = archives.hold_image(&name, async || {
            let image = Box::pin(development.image().build(Destination::Engines(&repository, &engines), build)).await?;
            let built = built(docker, &image, platform).await?;
            Ok::<_, DeploymentError>(Runnable::new(image, built))
        });
        let (built, revision) = tokio::join!(building, development.revision(&archives, build));
        let (runnable, held) = built?;
        Ok((Runnable { revision: Some(Arc::new(revision?)), ..runnable }, held))
    }
}

async fn built(docker: &Docker, image: &PinnedImage, platform: &Platform) -> Result<Image, DockerError> { docker.image(image.digest.as_ref(), Some(platform)).await?.ok_or_else(|| missing(image)) }

pub(crate) async fn discard_unneeded(docker: &ProjectClient, known: &[Digest], needed: &[Digest], is_whole: bool) -> Result<(), DeploymentError> {
    let project = &docker.project;
    let is_one_of = |held: &Image, among: &[Digest]| among.iter().any(|digest| held.has_digest(digest));
    let folder = format!("{NAMESPACE}/{}/", project.name);
    let is_ours = |held: &Image, image: &str| match image.parse::<Reference>() {
        Ok(name) if name.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()) => is_whole || is_one_of(held, known),
        name => (image == held.id.as_ref() || name.is_ok_and(|name| name.digest().is_some())) && is_one_of(held, known),
    };
    let pruned = docker.prune_images(|held, image| !is_ours(held, image) || is_one_of(held, needed), docker.concurrency).await?;
    tracing::info!(project = project.name, images = pruned.len(), "removed what no release or session needs");
    Ok(())
}

fn local_repository(project: &Project, app: &Name) -> Reference { Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), format!("{NAMESPACE}/{}/{app}", project.name), String::new()) }
