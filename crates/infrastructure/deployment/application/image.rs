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
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::registry::ImageRepository;
use zirbana::secrets;
use zirbana_build::{Archives, Build, BuildError, Builder, Capture, Destination, Development, LockedRevision, VariableName, WorkingTree};
use zirbana_docker::images::Image;
use zirbana_docker::{Docker, DockerError, Project, ProjectClient};
use zirbana_filesystem::locks::Lock;
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{Client, PinnedImage, RegistryError, ResolvedImage, platforms};

use super::artifacts::{Artifact, Holder, ImageOrigin, ImagePlan, ImageRequest, LostImage, Supply};
use super::builders::{Builders, Engine, Engines};
use super::sources::{BuildValues, Sources};
use crate::DeploymentError;
use crate::accounts::requirements::build_registry;
use crate::definition::values::Suppliers;
use crate::errors::both;
use crate::host::each;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::Location;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::release::{BuildInputs, Contents, Release, ReleaseVersion};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RELEASED_IMAGES]

pub(crate) struct ReleasedImage<'run> {
    pub project: &'run Project,
    pub contents: &'run Contents,
    pub images: &'run BTreeMap<ComputeTarget, Digest>,
    pub published: OnceCell<(Vec<ResolvedImage>, Option<Arc<RegistryError>>)> = OnceCell::const_new(),
}

impl ReleasedImage<'_> {
    pub(super) async fn held(&self, docker: &Docker, platform: &Platform, on: &ComputeTarget) -> Result<Option<(PinnedImage, Image)>, DockerError> {
        let local = local_repository(self.project, self.contents.app.id.name());
        let named = |digest: &Digest| self.contents.pinned(digest).unwrap_or_else(|| PinnedImage::new(&local.clone_with_digest(digest.to_string()), digest.clone()));
        let digests = self.images.get(on).into_iter().chain(self.images.values()).unique();
        first(stream::iter(digests).then(async |digest| Ok(docker.image(digest.as_ref(), Some(platform)).await?.map(|image| (named(digest), image))))).await
    }

    async fn published(&self, registry: &Client) -> &(Vec<ResolvedImage>, Option<Arc<RegistryError>>) {
        let resolving = self.published.get_or_init(async || {
            let images = self.images.values().unique().filter_map(|digest| self.contents.pinned(digest));
            let resolved = join_all(images.map(async |image| registry.resolve(&image.reference).await)).await;
            let (stored, failed): (Vec<_>, Vec<_>) = resolved.into_iter().partition_result();
            (stored, failed.into_iter().find(|failure| failure.kind() != ErrorKind::NotFound).map(Arc::new))
        });
        resolving.await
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
            let (stored, unread) = self.published(registry).await;
            let fitting = stored.iter().filter(|stored| stored.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
            match fitting.min_by_key(|stored| self.images.get(&on) != Some(&stored.image.digest)) {
                Some(stored) => Ok(Some(Supply { image: stored.image.clone(), holder: None })),
                None => unread.as_ref().map_or(Ok(None), |unread| Err(Arc::clone(unread).into())),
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

    pub(crate) fn unstored(&self) -> String {
        let variants = self.published.get().into_iter().flat_map(|(stored, _)| stored).flat_map(|stored| &stored.variants);
        let platforms = variants.map(|variant| platforms::display(&variant.platform).to_string()).collect::<BTreeSet<_>>();
        match self.contents.registry_images(self.images.values()).next().map(|image| format!("`{}/{}`", image.registry(), image.repository())) {
            None => "the release used no registry".to_owned(),
            Some(repository) if platforms.is_empty() => format!("{repository} does not hold it either"),
            Some(repository) => format!("{repository} holds it for {} alone", platforms.iter().format(", ")),
        }
    }
}

// --- [BUILDS]

pub(crate) struct Builds<'definition> {
    pub builders: Builders<'definition>,
    pub registry: Arc<Client>,
    pub sources: Option<Result<Sources, DeploymentError>>,
    pub artifacts: BTreeMap<Name, Artifact>,
}

impl Builds<'_> {
    fn repository(&self) -> Option<&Reference> { self.builders.repository().map(AsRef::as_ref) }

    pub(crate) fn opened(&self) -> Option<&Sources> { self.sources.as_ref()?.as_ref().ok() }

    fn sources(&self, app: &App) -> Result<&Sources, DeploymentError> { self.sources.as_ref().ok_or_else(|| DockerError::missing(&app.id))?.as_ref().map_err(DeploymentError::clone) }

    pub(crate) async fn settle<S: Suppliers>(
        &mut self,
        requests: &[ImageRequest<'_>],
        state: Option<&Snapshot>,
        suppliers: impl Fn(&App) -> S,
        engines: &Engines<'_>,
        saving: Option<&ImageRepository>,
    ) -> Vec<DeploymentError> {
        let bound = self.builders.run.parallel;
        let finding = each(requests, bound, async |request| {
            let known = self.known(request, &suppliers, engines).await;
            known.map(|artifact| (request, artifact)).map_err(|error| error.at(&request.app.id))
        });
        let (known, refused): (Vec<_>, Vec<_>) = finding.await.into_iter().partition_result();
        let open = known.iter().filter(|(_, artifact)| matches!(artifact.image, ImagePlan::Open { .. })).map(|(request, artifact)| (request.app, &artifact.values)).collect::<Vec<_>>();
        let opening = (!open.is_empty()).then(|| Sources::open(&self.builders, &open, WorkingTree::read(&self.builders.host.root, None)));
        self.sources = OptionFuture::from(opening).await;
        let capturing = each(known, bound, async |(request, artifact)| {
            let captured = self.captured(request, artifact, state, engines, saving).await;
            captured.map(|artifact| (request.app.id.name().clone(), artifact)).map_err(|error| request.rebuilding(error).at(&request.app.id))
        });
        let (artifacts, failed): (BTreeMap<_, _>, Vec<_>) = capturing.await.into_iter().partition_result();
        self.artifacts = artifacts;
        refused.into_iter().chain(failed).collect()
    }

    // --- [KNOWN_IMAGES]

    async fn known<S: Suppliers>(&self, request: &ImageRequest<'_>, suppliers: impl Fn(&App) -> S, engines: &Engines<'_>) -> Result<Artifact, DeploymentError> {
        let ImageRequest { app, origin, machines, platforms } = request;
        let (resolved, platforms) = (|| BuildValues::resolve(self.builders.values(), app, &suppliers), platforms.as_ref());
        let (supplies, lost, recorded) = match origin {
            ImageOrigin::Promoted(release) => {
                let values = resolved()?;
                let image = self.promoted(app, release, platforms.ok(), &values).await?;
                return Ok(Artifact { supplies: BTreeMap::new(), values, image });
            }
            ImageOrigin::Release(release) => match self.supplies(release, machines, engines).await? {
                (supplies, None) => return Ok(Artifact { supplies, values: BuildValues::default(), image: ImagePlan::Supplied(release.running.inputs.clone()) }),
                (supplies, Some(refusal)) => match &release.running.inputs {
                    None => return Err(refusal),
                    Some(inputs) => (supplies, Some(LostImage { inputs: inputs.clone(), refusal }), Some(inputs)),
                },
            },
            ImageOrigin::Reviewed(inputs) => (BTreeMap::new(), None, *inputs),
            ImageOrigin::Source => (BTreeMap::new(), None, None),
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
        let recalled = OptionFuture::from(recalling).await.transpose().map_err(|error| request.rebuilding(error))?;
        let image = recalled.flatten().unwrap_or_else(|| ImagePlan::Open { waits_for: platforms.err().cloned().unwrap_or("nobody has read its files yet".into()), lost });
        Ok(Artifact { supplies, values, image })
    }

    async fn promoted(&self, app: &App, Release { contents, running }: &Release, platforms: Option<&NEVec<Platform>>, values: &BuildValues) -> Result<ImagePlan, DeploymentError> {
        let name = app.id.name();
        let arguments = values.arguments.values().flatten().map(|(argument, value)| (argument, value.as_str())).collect::<BTreeSet<_>>();
        self.repository().ok_or_else(|| unregistered(name))?;
        let unsaved = || DeploymentError::refused(name, "cannot be promoted, as no registry holds one image of that release with the files it was built from");
        let digest = running.images.values().unique().exactly_one().ok();
        let ((repository, digest), inputs) = contents.repository.as_deref().zip(digest).zip(running.inputs.clone()).ok_or_else(unsaved)?;
        let from = PinnedImage::new(&repository.as_ref().clone_with_digest(digest.to_string()), digest.clone());
        let (tested, capture) = tokio::join!(self.registry.resolve(&from.reference), Capture::fetch(&self.registry, &from));
        let (tested, capture) = both(tested.map_err(DeploymentError::from), capture.map_err(DeploymentError::from))?;
        let lacking = platforms.into_iter().flatten().filter(|platform| !tested.variants.iter().any(|variant| platforms::runs(platform, &variant.platform)));
        let lacking = lacking.map(|platform| platforms::display(platform).to_string()).unique().collect::<Vec<_>>();
        let capture = capture.ok_or_else(unsaved)?;
        lacking.is_empty().ok_or_else(|| DeploymentError::refused(name, format!("has no image for {} in that release", lacking.join(", "))))?;
        let differing = (&capture.arguments() ^ &arguments).into_iter().map(|(argument, _)| argument).collect::<BTreeSet<_>>();
        let other = || format!("was built with other values of {} than this environment gives. Read them as settings while the app runs, or build it here", differing.iter().format(", "));
        differing.is_empty().ok_or_else(|| DeploymentError::refused(name, other()))?;
        Ok(ImagePlan::Copy(from, inputs))
    }

    async fn supplies(&self, Release { contents, running }: &Release, machines: &[&Name], engines: &Engines<'_>) -> Result<(BTreeMap<Name, Supply>, Option<DeploymentError>), DeploymentError> {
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
        let refusal = || {
            let (machines, other) =
                (running.images.keys().format(", "), running.inputs.as_ref().map_or("the release does not say which files it was built from", |_| "the checkout has other files now"));
            let lost = format!("no machine that answers holds the image it was released with. {machines} had it, and {}. It is not built again, as {other}", released.unstored());
            DeploymentError::refused(contents.app.id.name(), format!("{lost}. Check out the released files and repeat, or run `apply` to release what the checkout has"))
        };
        let lost = settled.iter().any(|(_, supply)| supply.is_none()).then(refusal);
        Ok((settled.into_iter().filter_map(|(machine, supply)| Some((machine, supply?))).collect(), lost))
    }

    // --- [CAPTURES]

    async fn captured(
        &self,
        ImageRequest { app, machines, platforms, .. }: &ImageRequest<'_>,
        artifact: Artifact,
        state: Option<&Snapshot>,
        engines: &Engines<'_>,
        saving: Option<&ImageRepository>,
    ) -> Result<Artifact, DeploymentError> {
        let Artifact { supplies, values, image: ImagePlan::Open { lost, .. } } = artifact else { return Ok(artifact) };
        let (sources, named) = (self.sources(app)?, self.builders.environment);
        let platforms = match platforms {
            Ok(platforms) => platforms,
            Err(unknown) => {
                sources.generated(app, &values).await?;
                return Ok(Artifact { supplies, values, image: ImagePlan::Open { waits_for: unknown.clone(), lost } });
            }
        };
        let hosts = named.machines.iter().filter(|machine| !self.builders.are_declared() || named.builds.reserves(machine)).map(|machine| machine.id.name());
        let engine = hosts.sorted_by_key(|machine| !machines.contains(machine)).find_map(|machine| engines.answering(machine));
        let capture = match sources.capture(app, engine, &values).await {
            Err(error) if error.only().is_some_and(DockerError::is_stopped) =>
                return Ok(Artifact { supplies, values, image: ImagePlan::Open { waits_for: "no Docker answers that could read its project".into(), lost } }),
            captured => captured?,
        };
        let (digest, repository) = (capture.digest(), self.repository());
        let current = state.filter(|_| lost.is_none()).and_then(|state| Release::read(state.current(&Address::from(&app.id).child(Segment::Release))?));
        let former = current.as_ref().and_then(|current| current.running.inputs.as_ref());
        let recorded = match &lost {
            Some(lost) => Some(lost.require(&digest)?),
            None => former.filter(|former| former.capture == digest).map(|former| &former.sources),
        };
        let built = OptionFuture::from(repository.map(|repository| capture.built(&self.registry, repository, platforms, recorded))).await;
        if let Some((image, sources)) = built.transpose()?.flatten() {
            return Ok(Artifact { supplies, values, image: ImagePlan::Finished(image, BuildInputs { capture: digest, sources }) });
        }
        OptionFuture::from(saving.map(|repository| capture.publish(&self.registry, repository.as_ref()))).await.transpose()?;
        if let (None, Some(sources), Some(release)) = (repository, recorded, &current)
            && let Ok((supplies, None)) = self.supplies(release, machines, engines).await
        {
            return Ok(Artifact { supplies, values, image: ImagePlan::Supplied(Some(BuildInputs { capture: digest, sources: sources.clone() })) });
        }
        let sources = match recorded {
            Some(sources) => Ok(sources.clone()),
            None => {
                let builders = self.builders.open(engines, engine.filter(|_| matches!(app.source, Source::Dockerfile(_)))).await?;
                match capture.sources(platforms, &Build { builders: &builders, registry: &self.registry, .. }).await {
                    Err(unread @ BuildError::Unresolved { .. }) => Err(format!("{unread}. Start one, or name the image by its digest").into()),
                    read => Ok(read?),
                }
            }
        };
        let (choice, former) = (self.builders.choice(&capture, platforms, engines).await?, former.map(|former| former.sources.clone()));
        Ok(Artifact { supplies, values, image: ImagePlan::Build { capture: Box::new(capture), sources, former, choice } })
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
        let tree = self.opened().map(|sources| sources.identity(app));
        capture.into_iter().chain(tree).collect()
    }

    // --- [IMAGES]

    pub(crate) async fn acquire(&self, app: &App, declared: Option<&PinnedImage>, receivers: Vec<Engine<'_>>, engines: &Engines<'_>) -> Vec<Result<(ComputeTarget, Runnable), DeploymentError>> {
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
        join_all(acquiring).await.into_iter().flat_map(|group| group.unwrap_or_else(|error| vec![Err(error)])).collect()
    }

    pub(crate) async fn image(&self, app: &App, receivers: &NEVec<Engine<'_>>, engines: &Engines<'_>) -> Result<(PinnedImage, Option<BuildInputs>), DeploymentError> {
        let (first, name) = (receivers.first(), app.id.name());
        let artifact = self.artifacts.get(name).ok_or_else(|| DockerError::missing(&app.id))?;
        let values = &artifact.values;
        let (capture, sources) = match (&artifact.image, artifact.supplies.get(first.machine)) {
            (_, Some(supply)) => return Ok((supply.provide(first.docker, first.platform).await?, artifact.inputs())),
            (ImagePlan::Supplied(_), None) => return Err(DockerError::missing(&app.id).into()),
            (ImagePlan::Finished(image, inputs), None) => return Ok((image.clone(), Some(inputs.clone()))),
            (ImagePlan::Copy(from, inputs), None) => {
                let repository = self.repository().ok_or_else(|| unregistered(name))?;
                return Ok((Box::pin(Capture::promote(&self.registry, from, repository)).await?, Some(inputs.clone())));
            }
            (ImagePlan::Build { capture, sources, .. }, None) => (Cow::Borrowed(&**capture), sources.as_ref().ok().cloned()),
            (ImagePlan::Open { lost, .. }, None) => {
                let capture = self.sources(app)?.capture(app, (!self.builders.are_declared()).then_some(*first), values).await?;
                let sources = lost.as_ref().map(|lost| lost.require(&capture.digest()).cloned()).transpose()?;
                (Cow::Owned(capture), sources)
            }
        };
        let platforms = receivers.nonempty_iter().map(|engine| engine.platform.clone()).collect::<NEVec<_>>();
        let own = receivers.iter().unique_by(|engine| platforms::display(engine.platform).to_string()).copied();
        let builders = self.builders.select(&capture, &platforms, engines, own).await?;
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Contents {
    fn pinned(&self, digest: &Digest) -> Option<PinnedImage> { Some(PinnedImage::new(&self.registry_images([digest]).next()?, digest.clone())) }
}

impl ReleaseVersion<'_> {
    pub(crate) fn published(&self, on: &ComputeTarget) -> Option<PinnedImage> { self.contents.pinned(self.images.get(on).or_else(|| self.images.values().next())?) }
}

fn unregistered(app: &Name) -> DeploymentError { DeploymentError::refused(app, "needs a `registry` in this environment, into which the tested image is copied") }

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

// --- [IMAGES]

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
    ) -> Result<(Runnable, Lock), DeploymentError> {
        let registry = self.development_registry(app)?;
        let archives = Archives::new(self.home().path(Location::Revisions { project: &self.project.name }));
        let (repository, engines) = (local_repository(&self.project, app.id.name()), nev![docker]);
        let name = development.image().reference(&repository, &nev![platform.clone()], None);
        let builders = [Builder::docker(docker).await?];
        let build = &Build { builders: &builders, registry: &registry, secrets, observer: docker.observer(), .. };
        let building = archives.hold_image(&name, async || {
            let image = Box::pin(development.image().build(Destination::Engines(&repository, &engines), build)).await?;
            let built = docker.acquire(&image, Some(platform)).await?;
            Ok::<_, DeploymentError>(Runnable::new(image, built))
        });
        let (built, revision) = tokio::join!(building, development.revision(&archives, build));
        let (runnable, held) = built?;
        Ok((Runnable { revision: Some(Arc::new(revision?)), ..runnable }, held))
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

fn local_repository(project: &Project, app: &Name) -> Reference { Reference::with_tag(zirbana_registry::Host::DOCKER_HUB.to_string(), format!("{NAMESPACE}/{}/{app}", project.name), String::new()) }
