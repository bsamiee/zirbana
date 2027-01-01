use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::Arc;

use bollard::models::{ImageConfig, ImageSummary};
use futures::future::{OptionFuture, join_all};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Os, Platform};
use secrecy::SecretSlice;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::errors::grouped;
use zirbana::machine::MachineReference;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::registry::ImageRepository;
use zirbana::secrets;
use zirbana_build::{Archives, Build, BuildError, BuildInputs, Builder, Capture, Destination, Development, LockedRevision, Pin, VariableName, WorkingTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Docker, DockerError, Project, ProjectClient};
use zirbana_filesystem::locks::Lock;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{Client, PinnedImage, RegistryError, ResolvedImage, platforms};

use super::builders::{Builders, Candidate, Engine, Engines};
use super::sources::{BuildValues, Sources};
use crate::DeploymentError;
use crate::definition::values::Suppliers;
use crate::errors::both;
use crate::host::each;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::Location;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::release::{Contents, Release, ReleaseVersion};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum ImageOrigin<'plan> {
    Promoted(&'plan Release),
    Release(&'plan Release),
    Reviewed(Option<&'plan BuildInputs>),
    Source,
}

pub(crate) struct ImageRequest<'plan> {
    pub app: &'plan App,
    pub origin: ImageOrigin<'plan>,
    pub machines: Vec<&'plan Name>,
}

impl ImageRequest<'_> {
    fn rebuilding(&self, error: DeploymentError) -> DeploymentError {
        match self.origin {
            ImageOrigin::Release(_) => error.during("build the image of its release again, as nobody holds it any more"),
            ImageOrigin::Promoted(_) | ImageOrigin::Reviewed(_) | ImageOrigin::Source => error,
        }
    }
}

// --- [RELEASED_IMAGES]

#[derive(Debug, Clone)]
pub(crate) struct Supply {
    pub image: PinnedImage,
    pub holder: Option<Holder>,
}

impl Supply {
    pub(crate) async fn provide(&self, docker: &Docker, platform: &Platform) -> Result<PinnedImage, DockerError> {
        if let Some(holder) = &self.holder {
            docker.import_image(&holder.docker.export_image(&holder.name, &nev![platform.clone()]).await?, platform).await?;
        }
        Ok(self.image.clone())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Holder {
    pub machine: Name,
    pub docker: Docker,
    pub name: String,
}

pub(crate) struct LostImage {
    inputs: BuildInputs,
    refusal: DeploymentError,
}

impl LostImage {
    fn require(&self, capture: &Digest) -> Result<&BuildInputs, DeploymentError> { (self.inputs.capture == *capture).then_some(&self.inputs).ok_or_else(|| self.refusal.clone()) }
}

pub(crate) struct ReleasedImage<'run> {
    pub project: &'run Project,
    pub contents: &'run Contents,
    pub images: &'run BTreeMap<ComputeTarget, Digest>,
    pub published: OnceCell<Vec<Result<ResolvedImage, Arc<RegistryError>>>> = OnceCell::const_new(),
}

impl ReleasedImage<'_> {
    pub(crate) fn unstored(&self) -> String {
        let variants = self.published.get().into_iter().flatten().flatten().flat_map(|stored| &stored.variants);
        let platforms = variants.map(|variant| platforms::display(&variant.platform).to_string()).collect::<BTreeSet<_>>();
        match self.contents.registry_images(self.images.values()).next().map(|image| format!("`{}/{}`", image.registry(), image.repository())) {
            None => "the release used no registry".to_owned(),
            Some(repository) if platforms.is_empty() => format!("{repository} does not hold it either"),
            Some(repository) => format!("{repository} holds it for {} alone", platforms.iter().format(", ")),
        }
    }

    pub(crate) async fn supply(
        &self,
        registry: &Client,
        (machine, platform): (&Name, &Platform),
        engine: Option<&Docker>,
        others: impl AsyncFn(&Id<{ Kind::Machine }>) -> Result<Option<Docker>, DeploymentError>,
    ) -> Result<Option<Supply>, DeploymentError> {
        let on = ComputeTarget::Machine(machine.clone().into());
        let own = stream::iter(engine).then(async |docker| Ok::<_, DeploymentError>(self.held(docker, platform, &on).await?.map(|(image, _)| Supply { image, holder: None })));
        let published = stream::once(async {
            let images = self.images.values().unique().filter_map(|digest| self.contents.pinned(digest));
            let resolving = || join_all(images.map(async |image| registry.resolve(&image.reference).await.map_err(Arc::new)));
            let resolved = self.published.get_or_init(resolving).await;
            let fitting = resolved.iter().flatten().filter(|stored| stored.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
            match fitting.min_by_key(|stored| self.images.get(&on) != Some(&stored.image.digest)) {
                Some(stored) => Ok(Some(Supply { image: stored.image.clone(), holder: None })),
                None => resolved.iter().filter_map(|stored| stored.as_ref().err()).find(|failure| failure.kind() != ErrorKind::NotFound).map_or(Ok(None), |unread| Err(Arc::clone(unread).into())),
            }
        });
        let holders = self.images.keys().filter_map(ComputeTarget::try_as_machine_ref).filter(|other| other.name() != machine);
        let sent = stream::iter(holders).then(async |holder| {
            let Some(docker) = others(holder).await? else { return Ok(None) };
            let held = self.held(&docker, platform, &on).await?;
            Ok(held.map(|(image, stored)| {
                let name = stored.names.into_iter().next().unwrap_or_else(|| image.digest.to_string());
                Supply { image, holder: Some(Holder { machine: holder.name().clone(), docker, name }) }
            }))
        });
        first(own.chain(published).chain(sent)).await
    }

    pub(super) async fn held(&self, docker: &Docker, platform: &Platform, on: &ComputeTarget) -> Result<Option<(PinnedImage, Image)>, DockerError> {
        let local = local_repository(self.project, self.contents.app.id.name());
        let named = |digest: &Digest| self.contents.pinned(digest).unwrap_or_else(|| PinnedImage::new(&local.clone_with_digest(digest.to_string()), digest.clone()));
        let digests = self.images.get(on).into_iter().chain(self.images.values()).unique();
        first(stream::iter(digests).then(async |digest| Ok(docker.image(digest.as_ref(), Some(platform)).await?.map(|image| (named(digest), image))))).await
    }
}

// --- [PLANS]

pub(crate) struct Artifact<'definition> {
    pub supplies: BTreeMap<Name, Supply>,
    pub values: BuildValues,
    pub image: ImagePlan<'definition>,
}

impl Artifact<'_> {
    pub(crate) fn inputs(&self) -> Option<BuildInputs> {
        match &self.image {
            ImagePlan::Build { capture, sources, .. } => Some(BuildInputs { capture: capture.digest(), sources: sources.as_ref().ok()?.clone() }),
            ImagePlan::Copy { inputs, .. } | ImagePlan::Finished(_, inputs) => Some(inputs.clone()),
            ImagePlan::Open { .. } => None,
            ImagePlan::Supplied(inputs) => inputs.clone(),
        }
    }

    pub(crate) fn capture(&self) -> Option<Digest> { if let ImagePlan::Build { capture, .. } = &self.image { Some(capture.digest()) } else { Some(self.inputs()?.capture) } }
}

pub(crate) enum ImagePlan<'definition> {
    Build { capture: Box<Capture>, sources: Result<BTreeMap<String, Pin>, Cow<'static, str>>, former: Option<BTreeMap<String, Pin>>, builders: BTreeMap<String, Candidate<'definition>> },
    Copy { from: PinnedImage, into: &'definition Reference, inputs: BuildInputs },
    Finished(PinnedImage, BuildInputs),
    Open { platforms: Result<NEVec<Platform>, Cow<'static, str>>, lost: Option<LostImage> },
    Supplied(Option<BuildInputs>),
}

// --- [BUILDS]

pub(crate) struct Builds<'definition> {
    pub builders: Builders<'definition>,
    pub registry: Arc<Client>,
    pub sources: Option<Result<Sources, DeploymentError>>,
    pub artifacts: BTreeMap<Name, Artifact<'definition>>,
}

impl<'definition> Builds<'definition> {
    pub(crate) fn opened(&self) -> Option<&Sources> { self.sources.as_ref()?.as_ref().ok() }

    pub(crate) fn awaited_pools(&self, graph: &Graph<Infrastructure>) -> BTreeMap<&Id<{ Kind::MachinePool }>, BTreeSet<Address>> {
        let is_built = |app: &Address| graph.find(&app.child(Segment::Artifacts)).is_some_and(|change| change.action != Action::Keep);
        let changing = self.artifacts.iter().filter(|_| graph.changes().next().is_some()).map(|(app, artifact)| (Address::from(Segment::App(app.clone())), artifact));
        let pools = changing.filter(|(app, _)| is_built(app)).flat_map(|(app, artifact)| {
            let pools = match &artifact.image {
                ImagePlan::Build { builders, .. } => builders.values().filter_map(|builder| if let Some(MachineReference::Pool(pool)) = builder.reference { Some(pool) } else { None }).collect(),
                ImagePlan::Open { .. } => self.builders.declared_pools().collect(),
                ImagePlan::Copy { .. } | ImagePlan::Finished(..) | ImagePlan::Supplied(_) => Vec::new(),
            };
            pools.into_iter().map(move |pool| (pool, [app.clone()]))
        });
        grouped(pools)
    }

    pub(crate) fn identities(&self, app: &Name) -> Result<Vec<Value>, serde_json::Error> {
        let Some(artifact) = self.artifacts.get(app) else { return Ok(vec![Value::Null]) };
        let capture = artifact.capture().map(serde_json::to_value);
        let tree = self.opened().map(|sources| sources.identity(app));
        capture.into_iter().chain(tree).collect()
    }

    pub(crate) async fn settle(
        &mut self,
        requests: &[ImageRequest<'_>],
        state: Option<&Snapshot>,
        suppliers: impl Suppliers + Copy,
        engines: &Engines<'_>,
        saving: Option<&ImageRepository>,
    ) -> Vec<DeploymentError> {
        let bound = self.builders.run.parallel;
        let finding = each(requests, bound, async |request| {
            let known = self.known(request, suppliers, engines).await;
            known.map(|artifact| (request, artifact)).map_err(|error| error.at(&request.app.id))
        });
        let known = finding.await;
        let open = known.iter().flatten().filter(|(_, artifact)| matches!(artifact.image, ImagePlan::Open { .. })).map(|(request, artifact)| (request.app, &artifact.values)).collect::<Vec<_>>();
        let opening = (!open.is_empty()).then(|| Sources::open(&self.builders, &open, WorkingTree::read(&self.builders.host.root, None)));
        self.sources = OptionFuture::from(opening).await;
        let capturing = each(known, bound, async |known| {
            let (request, artifact) = known?;
            let captured = self.captured(request, artifact, state, engines, saving).await;
            captured.map(|artifact| (request.app.id.name().clone(), artifact)).map_err(|error| request.rebuilding(error).at(&request.app.id))
        });
        let (artifacts, failed): (BTreeMap<_, _>, Vec<_>) = capturing.await.into_iter().partition_result();
        self.artifacts = artifacts;
        failed
    }

    pub(crate) async fn acquire(&self, app: &App, declared: Option<&PinnedImage>, receivers: Vec<Engine<'_>>, engines: &Engines<'_>) -> Result<BTreeMap<ComputeTarget, Runnable>, DeploymentError> {
        let supplies = self.artifacts.get(app.id.name()).map(|artifact| &artifact.supplies);
        let groups = receivers.into_iter().into_group_map_by(|engine| match supplies.and_then(|supplies| supplies.get(engine.machine)) {
            Some(_) => Some(engine.machine.to_string()),
            None => (declared.is_none() && self.repository().is_none()).then(|| platforms::display(engine.platform).to_string()),
        });
        let acquiring = groups.into_values().filter_map(NEVec::try_from_vec).map(async |group| {
            let (image, inputs) = match declared {
                Some(image) => (image.clone(), None),
                None => Box::pin(self.image(app, &group, engines)).await?,
            };
            let acquiring = each(&group, self.builders.run.parallel, async |&Engine { machine, docker, platform }| {
                let acquired = docker.acquire(&image, Some(platform)).await.map_err(|error| DeploymentError::from(error).at(Segment::Machine(machine.clone())))?;
                Ok::<_, DeploymentError>((ComputeTarget::Machine(machine.clone().into()), Runnable { inputs: inputs.clone(), ..Runnable::new(image.clone(), acquired) }))
            });
            Ok::<_, DeploymentError>(acquiring.await)
        });
        DeploymentError::collected(join_all(acquiring).await.into_iter().flat_map(|group| group.unwrap_or_else(|error| vec![Err(error)])))
    }

    pub(crate) async fn image(&self, app: &App, receivers: &NEVec<Engine<'_>>, engines: &Engines<'_>) -> Result<(PinnedImage, Option<BuildInputs>), DeploymentError> {
        let (first, name) = (receivers.first(), app.id.name());
        let artifact = self.artifacts.get(name).ok_or_else(|| DockerError::missing(&app.id))?;
        let values = &artifact.values;
        let (capture, inputs) = match (&artifact.image, artifact.supplies.get(first.machine)) {
            (_, Some(supply)) => return Ok((supply.provide(first.docker, first.platform).await?, artifact.inputs())),
            (ImagePlan::Supplied(_), None) => return Err(DockerError::missing(&app.id).into()),
            (ImagePlan::Finished(image, inputs), None) => return Ok((image.clone(), Some(inputs.clone()))),
            (ImagePlan::Copy { from, into, inputs }, None) => return Ok((Box::pin(Capture::promote(&self.registry, from, into)).await?, Some(inputs.clone()))),
            (ImagePlan::Build { capture, .. }, None) => (Cow::Borrowed(&**capture), artifact.inputs()),
            (ImagePlan::Open { lost, .. }, None) => {
                let capture = self.sources(app)?.capture(app, (!self.builders.are_declared()).then_some(*first), values).await?;
                let inputs = lost.as_ref().map(|lost| lost.require(&capture.digest()).cloned()).transpose()?;
                (Cow::Owned(capture), inputs)
            }
        };
        let platforms = receivers.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>();
        let own = receivers.iter().unique_by(|engine| platforms::display(engine.platform).to_string()).copied();
        let builders = self.builders.select(&capture, &platforms, engines, own).await?;
        let (receivers, local) = (receivers.nonempty_iter().map(|engine| engine.docker).collect(), local_repository(&self.builders.project, name));
        let destination = self.repository().map_or(Destination::Engines(&local, &receivers), |repository| Destination::Registry(repository, &platforms));
        let build = Build { builders: &builders, registry: &self.registry, secrets: &values.secrets, cache: self.builders.cache(app), observer: first.docker.observer(), .. };
        let inputs = match inputs {
            Some(inputs) => inputs,
            None => BuildInputs { capture: capture.digest(), sources: capture.sources(&platforms, &build).await? },
        };
        let image = Box::pin(capture.build(destination, &Build { sources: Some(&inputs.sources).filter(|sources| !sources.is_empty()), ..build })).await?;
        Ok((image, Some(inputs)))
    }

    fn repository(&self) -> Option<&'definition Reference> { self.builders.repository().map(AsRef::as_ref) }
    fn sources(&self, app: &App) -> Result<&Sources, DeploymentError> { self.sources.as_ref().ok_or_else(|| DockerError::missing(&app.id))?.as_ref().map_err(DeploymentError::clone) }

    async fn known(&self, request: &ImageRequest<'_>, suppliers: impl Suppliers + Copy, engines: &Engines<'_>) -> Result<Artifact<'definition>, DeploymentError> {
        let ImageRequest { app, origin, machines } = request;
        let (known, unread): (Vec<_>, BTreeSet<&Name>) = machines.iter().map(|&machine| engines.platform(machine).cloned().ok_or(machine)).partition_result();
        let platforms = match origin {
            ImageOrigin::Reviewed(None) => Err("its reviewed plan left it open".into()),
            _ if !unread.is_empty() => Err(format!("nobody knows the platform of {} yet", unread.iter().format(", ")).into()),
            _ => NEVec::try_from_vec(known).ok_or("nobody has read the platforms of its cluster yet".into()),
        };
        let resolved = || BuildValues::resolve(self.builders.values(), app, |_| suppliers);
        let (supplies, lost, recorded) = match origin {
            ImageOrigin::Promoted(release) => {
                let values = resolved()?;
                let image = self.promoted(app, release, platforms.as_ref().ok(), &values).await?;
                return Ok(Artifact { supplies: BTreeMap::new(), values, image });
            }
            ImageOrigin::Release(release) => match self.supplies(release, machines, engines).await? {
                (supplies, None) => return Ok(Artifact { supplies, values: BuildValues::default(), image: ImagePlan::Supplied(release.running.inputs.clone()) }),
                (supplies, lost) => (supplies, lost, release.running.inputs.as_ref()),
            },
            ImageOrigin::Reviewed(inputs) => (BTreeMap::new(), None, *inputs),
            ImageOrigin::Source => (BTreeMap::new(), None, None),
        };
        let values = resolved()?;
        let recalling = async {
            let (Some(inputs), Some(repository), Ok(platforms)) = (recorded, self.repository(), &platforms) else { return Ok(None) };
            if let Some(image) = self.registry.find(&inputs.reference(repository, platforms)).await? {
                return Ok(Some(ImagePlan::Finished(image, inputs.clone())));
            }
            let Some(capture) = Capture::fetch(&self.registry, repository, &inputs.capture).await? else { return Ok(None) };
            let builders = self.builders.choice(&self.builders.candidates(engines, None).await?, &capture, platforms)?;
            Ok::<_, DeploymentError>(Some(ImagePlan::Build { capture: Box::new(capture), sources: Ok(inputs.sources.clone()), former: None, builders }))
        };
        let recalled = recalling.await.map_err(|error| request.rebuilding(error))?;
        let image = recalled.unwrap_or_else(|| ImagePlan::Open { platforms, lost });
        Ok(Artifact { supplies, values, image })
    }

    async fn promoted(&self, app: &App, Release { contents, running }: &Release, platforms: Option<&NEVec<Platform>>, values: &BuildValues) -> Result<ImagePlan<'definition>, DeploymentError> {
        let name = app.id.name();
        let arguments = values.arguments.values().flatten().map(|(argument, value)| (argument, value.as_str())).collect::<BTreeSet<_>>();
        let into = self.repository().ok_or_else(|| DeploymentError::refused(name, "needs a `registry` in this environment, into which the tested image is copied"))?;
        let unsaved = || DeploymentError::refused(name, "cannot be promoted, as no registry holds one image of that release with the files it was built from");
        let digest = running.images.values().unique().exactly_one().ok();
        let ((repository, digest), inputs) = contents.repository.as_deref().zip(digest).zip(running.inputs.clone()).ok_or_else(unsaved)?;
        let from = PinnedImage::new(repository.as_ref(), digest.clone());
        let (tested, capture) = tokio::join!(self.registry.resolve(&from.reference), Capture::fetch(&self.registry, &from.reference, &inputs.capture));
        let (tested, capture) = both(tested.map_err(DeploymentError::from), capture.map_err(DeploymentError::from))?;
        let lacking = platforms.into_iter().flatten().filter(|platform| !tested.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
        let lacking = lacking.map(|platform| platforms::display(platform).to_string()).unique().collect::<Vec<_>>();
        let capture = capture.ok_or_else(unsaved)?;
        lacking.is_empty().ok_or_else(|| DeploymentError::refused(name, format!("has no image for {} in that release", lacking.join(", "))))?;
        let differing = (&capture.arguments() ^ &arguments).into_iter().map(|(argument, _)| argument).collect::<BTreeSet<_>>();
        let other = || format!("was built with other values of {} than this environment gives. Read them as settings while the app runs, or build it here", differing.iter().format(", "));
        differing.is_empty().ok_or_else(|| DeploymentError::refused(name, other()))?;
        Ok(ImagePlan::Copy { from, into, inputs })
    }

    async fn supplies(&self, Release { contents, running }: &Release, machines: &[&Name], engines: &Engines<'_>) -> Result<(BTreeMap<Name, Supply>, Option<LostImage>), DeploymentError> {
        let released = ReleasedImage { project: &self.builders.project, contents, images: &running.images, .. };
        let settling = each(machines, self.builders.run.parallel, async |&machine| {
            let supplying = async {
                let unread = || DeploymentError::refused(contents.app.id.name(), "comes back once this machine answers, as its platform is unknown until then");
                let platform = engines.platform(machine).ok_or_else(unread)?;
                released.supply(&self.registry, (machine, platform), engines.docker(machine), async |other| Ok(engines.docker(other.name()).cloned())).await
            };
            supplying.await.map(|supply| (machine.clone(), supply)).map_err(|error| error.at(Segment::Machine(machine.clone())))
        });
        let settled = DeploymentError::collected::<_, Vec<_>>(settling.await)?;
        let refusal = |other: &str| {
            let (machines, unstored) = (running.images.keys().format(", "), released.unstored());
            let lost = format!("no machine that answers holds the image it was released with. {machines} had it, and {unstored}. It is not built again, as {other}");
            DeploymentError::refused(contents.app.id.name(), format!("{lost}. Check out the released files and repeat, or run `apply` to release what the checkout has"))
        };
        let lost = || match &running.inputs {
            Some(inputs) => Ok(LostImage { inputs: inputs.clone(), refusal: refusal("the checkout has other files now") }),
            None => Err(refusal("the release does not say which files it was built from")),
        };
        let lost = settled.iter().any(|(_, supply)| supply.is_none()).then(lost).transpose()?;
        Ok((settled.into_iter().filter_map(|(machine, supply)| Some((machine, supply?))).collect(), lost))
    }

    async fn captured(
        &self,
        ImageRequest { app, machines, .. }: &ImageRequest<'_>,
        artifact: Artifact<'definition>,
        state: Option<&Snapshot>,
        engines: &Engines<'_>,
        saving: Option<&ImageRepository>,
    ) -> Result<Artifact<'definition>, DeploymentError> {
        let Artifact { values, image: ImagePlan::Open { platforms, lost }, .. } = &artifact else { return Ok(artifact) };
        let (sources, named) = (self.sources(app)?, self.builders.environment);
        let Ok(platforms) = platforms else {
            sources.generated(app.id.name())?;
            return Ok(artifact);
        };
        let hosts = named.machines.iter().filter(|machine| !self.builders.are_declared() || named.builds.reserves(machine)).map(|machine| machine.id.name());
        let engine = hosts.sorted_by_key(|machine| !machines.contains(machine)).find_map(|machine| Some(Engine { machine, docker: engines.docker(machine)?, platform: engines.platform(machine)? }));
        let capture = match sources.capture(app, engine, values).await {
            Err(error) if error.only().is_some_and(DockerError::is_stopped) => return Ok(artifact),
            captured => captured?,
        };
        let (digest, repository) = (capture.digest(), self.repository());
        let current = state.filter(|_| lost.is_none()).and_then(|state| Release::read(state.current(&Address::from(&app.id).child(Segment::Release))?));
        let former = current.as_ref().and_then(|current| current.running.inputs.as_ref());
        let recorded = match lost {
            Some(lost) => Some(lost.require(&digest)?),
            None => former.filter(|former| former.capture == digest),
        };
        let inputs = recorded.cloned().unwrap_or(BuildInputs { capture: digest, .. });
        let built = OptionFuture::from(repository.map(|repository| inputs.built(&self.registry, repository, platforms))).await;
        if let Some((image, inputs)) = built.transpose()?.flatten() {
            return Ok(Artifact { image: ImagePlan::Finished(image, inputs), ..artifact });
        }
        OptionFuture::from(saving.map(|repository| capture.publish(&self.registry, repository.as_ref()))).await.transpose()?;
        if let (None, Some(_), Some(release)) = (repository, recorded, &current)
            && let Ok((supplies, None)) = self.supplies(release, machines, engines).await
        {
            return Ok(Artifact { supplies, image: ImagePlan::Supplied(Some(inputs)), ..artifact });
        }
        let own = engine.filter(|_| recorded.is_none() && matches!(app.source, Source::Dockerfile(_)));
        let candidates = self.builders.candidates(engines, own).await?;
        let sources = match recorded {
            Some(_) => Ok(inputs.sources),
            None => {
                let builders = candidates.iter().filter_map(|candidate| candidate.builder.clone().ok()).collect::<Vec<_>>();
                match capture.sources(platforms, &Build { builders: &builders, registry: &self.registry, .. }).await {
                    Err(unread @ BuildError::Unresolved { .. }) => Err(format!("{unread}. Start one, or name the image by its digest").into()),
                    read => Ok(read?),
                }
            }
        };
        let (builders, former) = (self.builders.choice(&candidates, &capture, platforms)?, former.map(|former| former.sources.clone()));
        Ok(Artifact { image: ImagePlan::Build { capture: Box::new(capture), sources, former, builders }, ..artifact })
    }
}

// --- [PROGRAMS]

#[derive(Debug, Clone)]
pub(crate) struct Runnable {
    pub reference: PinnedImage,
    pub inputs: Option<BuildInputs> = None,
    pub config: ImageConfig,
    pub revision: Option<Arc<(LockedRevision, Lock)>> = None,
}

impl Runnable {
    pub(crate) fn new(reference: PinnedImage, image: Image) -> Self { Self { reference, config: image.config.unwrap_or_default(), .. } }

    pub(crate) async fn published(registry: &Client, reference: &Reference) -> Result<Self, DeploymentError> {
        #[derive(Deserialize)]
        struct Published {
            config: Option<ImageConfig>,
        }
        let ResolvedImage { image, variants, .. } = registry.resolve(reference).await?;
        let linux = variants.iter().find(|variant| *variant.platform.os() == Os::Linux).map_or(&image.digest, |variant| &variant.manifest);
        let Published { config } = registry.configuration(&image.with_digest(linux.clone())).await?;
        Ok(Self { reference: image, config: config.unwrap_or_default(), .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReleaseVersion<'_> {
    pub(crate) fn published(&self, on: &ComputeTarget) -> Option<PinnedImage> { self.contents.pinned(self.images.get(on).or_else(|| self.images.values().next())?) }
}

impl Contents {
    fn pinned(&self, digest: &Digest) -> Option<PinnedImage> { Some(PinnedImage::new(&self.registry_images([digest]).next()?, digest.clone())) }
}

impl Context<'_> {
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
    ) -> Result<Runnable, DeploymentError> {
        let registry = self.development_registry(app)?;
        let archives = Archives { folder: self.home().path(Location::Revisions { project: &self.project.name }) };
        let (repository, engines) = (local_repository(&self.project, app.id.name()), nev![docker]);
        let name = BuildInputs { capture: development.image.digest(), .. }.reference(&repository, [platform]);
        let builders = [Builder::docker(docker).await?];
        let build = &Build { builders: &builders, registry: &registry, secrets, observer: docker.observer(), .. };
        let building = archives.hold_image(&name, async || {
            let image = Box::pin(development.image.build(Destination::Engines(&repository, &engines), build)).await?;
            let built = docker.acquire(&image, Some(platform)).await?;
            Ok::<_, DeploymentError>(Runnable::new(image, built))
        });
        let (built, revision) = tokio::join!(building, development.revision(&archives, build));
        let (runnable, held) = built?;
        Ok(Runnable { revision: Some(Arc::new((revision?, held))), ..runnable })
    }
}

pub(crate) async fn discard_unneeded(docker: &ProjectClient, known: &[Digest], needed: &[Digest], is_whole: bool) -> Result<(), DeploymentError> {
    let project = &docker.project;
    let is_one_of = |held: &ImageSummary, among: &[Digest]| among.iter().any(|digest| digest.as_ref() == held.id);
    let folder = format!("{NAMESPACE}/{}/", project.name);
    let is_ours = |held: &ImageSummary, image: &str| match image.parse::<Reference>() {
        Ok(name) if name.repository().strip_prefix(&*folder).is_some_and(|app| app.parse::<Name>().is_ok()) => is_whole || is_one_of(held, known),
        name => (image == held.id || name.is_ok_and(|name| name.digest().is_some())) && is_one_of(held, known),
    };
    let pruned = docker.prune_images(|held, image| !is_ours(held, image) || is_one_of(held, needed), docker.concurrency).await?;
    tracing::info!(project = project.name, images = pruned.len(), "removed what no release or session needs");
    Ok(())
}

async fn first<T, E>(sources: impl Stream<Item = Result<Option<T>, E>>) -> Result<Option<T>, E> {
    let searched = sources.map(Ok).try_fold(None, async |unread, answer| match answer {
        Ok(found) => found.map_or(Ok(unread), Err),
        Err(failure) => Ok(unread.or(Some(failure))),
    });
    match searched.await {
        Err(found) => Ok(Some(found)),
        Ok(unread) => unread.map_or(Ok(None), Err),
    }
}

fn local_repository(project: &Project, app: &Name) -> Reference { Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), format!("{NAMESPACE}/{}/{app}", project.name), String::new()) }

pub(crate) fn build_registry(source: &Source, publishes: bool) -> bool {
    match source {
        Source::Image(_) => false,
        Source::Dockerfile(_) => true,
        Source::Base(_) | Source::Files(_) => publishes || source.base().is_some_and(|base| base.package().images.is_some()),
    }
}
