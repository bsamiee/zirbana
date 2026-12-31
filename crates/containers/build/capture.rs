// --- [MODULES] -------------------------------------------------------------------------

mod engines;

use core::future::ready;
use core::iter;
use core::pin::pin;
use core::slice;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};

use futures::{StreamExt, future, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use tokio::io::AsyncWrite;
use tokio::sync::OnceCell;
use zirbana_docker::Docker;
use zirbana_registry::layout::Layer;
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, ResolvedImage, platforms, tagged};

use crate::buildkit::{Build, Builder, Offer, Output, Request, Sources, with_platform};
use crate::definition::{BuildDefinition, ImageDefinition, Tree};
use crate::dockerfile::{BUILD_CONTEXT, Files, identity};
use crate::ecosystems::{EcosystemError, Evaluation};
use crate::errors::BuildError;
use crate::image::Image;
use crate::secrets::Secrets;
use crate::source::{Snapshot, SourceError, WorkingTree};
use crate::variables::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Artifact {
    Image(PinnedImage),
    Capture(Box<Capture>),
}

#[derive(Debug, Clone, Copy)]
pub enum Destination<'build> {
    Engines(&'build Reference, &'build NEVec<&'build Docker>),
    Registry(&'build Reference, &'build NEVec<Platform>),
}

#[derive(Debug, Clone)]
pub struct Capture {
    definition: ImageDefinition,
}

impl Capture {
    pub(crate) fn new(image: &Image, build: BuildDefinition) -> Self { Self { definition: ImageDefinition { build, labels: image.labels.clone() } } }

    pub fn digest(&self) -> Digest { self.definition.digest() }

    pub const fn context(&self) -> &Snapshot { &self.definition.build.files }

    pub fn arguments(&self) -> BTreeSet<(&VariableName, &str)> {
        let apps = self.definition.build.with_apps();
        apps.into_iter().flat_map(|app| &app.variables.arguments).map(|(name, value)| (name, value.as_str())).collect()
    }

    pub(crate) fn recipe(&self) -> Digest { identity(&self.definition.map(|_| ()).build) }

    pub(crate) const fn definition(&self) -> &BuildDefinition { &self.definition.build }

    pub(crate) fn with_context(self, files: Snapshot) -> Self {
        let ImageDefinition { build, labels } = self.definition;
        Self { definition: ImageDefinition { build: BuildDefinition { files, ..build }, labels } }
    }

    pub fn reference(&self, repository: &Reference, platforms: &NEVec<Platform>, sources: Option<&Sources>) -> Reference {
        reference(&self.digest(), repository, platforms.as_ref().as_slice(), sources)
    }

    pub fn select<'offers, K>(&self, platform: &Platform, builders: impl IntoIterator<Item = (K, &'offers [Offer])>) -> Option<K> {
        Offer::select(platform, self.definition.build.cross_compiles(), builders)
    }

    // --- [STORAGE]

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        const MEDIA_TYPE: &str = "application/x.image-definition.v1+json";
        let target = storage(&self.digest(), repository);
        if let Some(capture) = registry.find(&target).await? {
            return Ok(capture);
        }
        let definition = serde_json::to_vec(&self.definition.stored()).map_err(io::Error::from)?;
        let folders = self.definition.build.folders(BUILD_CONTEXT).into_iter().map(|(_, folder)| folder.clone());
        let layers = folders.map(|folder| move |layer: &mut Layer<'_>| folder.pack(layer).map_err(io::Error::other));
        let layout = Layout::artifact(MediaType::from(MEDIA_TYPE), definition, layers).await?.annotated(self.definition.labels.clone())?;
        Ok(registry.publish(&layout, &target).await?)
    }

    pub async fn find(registry: &Client, repository: &Reference, digest: &Digest, platforms: &NEVec<Platform>, sources: Option<&Sources>) -> Result<Option<Artifact>, BuildError> {
        match registry.find(&reference(digest, repository, platforms.as_ref().as_slice(), sources)).await? {
            Some(image) => Ok(Some(Artifact::Image(image))),
            None => Ok(Self::read(registry, repository, digest).await?.map(|capture| Artifact::Capture(Box::new(capture)))),
        }
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Option<Self>, BuildError> {
        match ImageDefinition::recorded(&registry.resolve(&image.reference).await?.annotations) {
            Some(digest) => Self::read(registry, &image.reference, &digest).await,
            None => Ok(None),
        }
    }

    pub async fn promote(registry: &Client, image: &PinnedImage, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let tested = registry.resolve(&image.reference).await?;
        let promoted = tagged(repository, image.digest.digest());
        let Some(digest) = ImageDefinition::recorded(&tested.annotations) else { return Ok(registry.copy(image, &promoted).await?) };
        let sources = Sources::read(&tested.annotations)?;
        if let Some(capture) = registry.find(&storage(&digest, &image.reference)).await? {
            registry.copy(&capture, &storage(&digest, repository)).await?;
        }
        let promoted = registry.copy(image, &promoted).await?;

        let parts = parts(registry, &tested, &digest, &sources).await?;
        let whole = (promoted.clone(), tested.variants.iter().map(|variant| variant.platform.clone()).collect::<Vec<_>>());
        let images = iter::chain([whole], parts).filter(|(_, platforms)| !platforms.is_empty()).unique_by(|(image, _)| image.digest.clone()).collect::<Vec<_>>();
        let naming = images.iter().map(async |(image, platforms)| {
            let [name, newest] = [Some(&sources), None].map(|sources| reference(&digest, repository, platforms, sources));
            let image = registry.copy(image, &tagged(repository, image.digest.digest())).await?;
            registry.copy(&image, &newest).await?;
            registry.claim(&name, async || Ok::<_, RegistryError>(image.digest.clone())).await
        });
        all(naming).await?;
        Ok(promoted)
    }

    pub async fn retained(registry: &Client, images: &[PinnedImage]) -> Result<Vec<Digest>, BuildError> {
        let retained = images.iter().map(async |image| {
            let resolved = registry.resolve(&image.reference).await?;
            let Some(digest) = ImageDefinition::recorded(&resolved.annotations) else { return Ok(vec![image.digest.clone()]) };
            let (capture, sources) = (registry.find(&storage(&digest, &image.reference)).await?, Sources::read(&resolved.annotations)?);
            let parts = parts(registry, &resolved, &digest, &sources).await?.into_iter().map(|(part, _)| part);
            Ok::<_, BuildError>(iter::once(image.clone()).chain(capture).chain(parts).map(|image| image.digest).collect())
        });
        Ok(all(retained).await?.into_iter().flatten().unique().collect())
    }

    async fn read(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Self>, BuildError> {
        let Some(artifact) = registry.find(&storage(digest, repository)).await? else { return Ok(None) };
        let unpacking = registry.unpack(&artifact, |definition: &ImageDefinition<Tree>, layers| {
            let mut layers = layers.into_iter();
            Ok(definition.try_map(|tree| {
                let mut layer = layers.next().ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "the capture holds fewer folders than its definition states"))?;
                Snapshot::unpack(&mut layer, tree.0)
            }))
        });
        let (stored, definition) = unpacking.await?;
        let found = stored.digest();
        (found == *digest).ok_or_else(|| RegistryError::Content { expected: digest.clone(), found })?;
        Ok(Some(Self { definition: definition? }))
    }

    // --- [BUILDS]

    pub async fn build(&self, destination: Destination<'_>, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        match destination {
            Destination::Registry(repository, platforms) => self.build_for_registry(repository, &distinct(platforms), build).await,
            Destination::Engines(name, engines) => self.build_for_engines(name, engines, build).await,
        }
    }

    async fn build_for_registry(&self, repository: &Reference, platforms: &[Platform], build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let (registry, published, request) = (build.registry, OnceCell::new(), OnceCell::new());
        if let Some(image) = registry.find(&reference(&self.digest(), repository, platforms, build.sources)).await? {
            return Ok(image);
        }
        let parts = platforms.iter().map(async |platform| {
            let part = reference(&self.digest(), repository, slice::from_ref(platform), build.sources);
            Ok::<_, BuildError>(match registry.find(&part).await? {
                Some(image) => Either::Left(image),
                None => Either::Right((part, platform, self.builder(platform, build)?)),
            })
        });
        let building = all(parts).await?.into_iter().map(async |part| match part {
            Either::Left(image) => Ok(image),
            Either::Right((part, platform, builder)) => {
                let request = request.get_or_try_init(|| self.request(build)).await?;
                self.claim(repository, slice::from_ref(platform), build, &published, builder.image(request, platform, Output::Registry(&part))).await
            }
        });
        match <[_; 1]>::try_from(all(building).await?) {
            Ok([image]) => Ok(image),
            Err(images) => {
                let digests = images.into_iter().map(|image| image.digest).collect::<Vec<_>>();
                let joining = async { Ok::<_, BuildError>(registry.join(repository, &digests, build.annotations(&self.definition)).await?.digest) };
                self.claim(repository, platforms, build, &published, joining).await
            }
        }
    }

    async fn claim(
        &self,
        repository: &Reference,
        platforms: &[Platform],
        build: &Build<'_>,
        published: &OnceCell<PinnedImage>,
        making: impl Future<Output = Result<Digest, BuildError>>,
    ) -> Result<PinnedImage, BuildError> {
        let registry = build.registry;
        let [name, newest] = [build.sources, None].map(|sources| reference(&self.digest(), repository, platforms, sources));
        let make = async || {
            let (made, published) = future::join(making, published.get_or_try_init(|| self.publish(registry, repository))).await;
            let image = PinnedImage::new(&name, made?);
            published?;
            let second = if newest == name { tagged(repository, image.digest.digest()) } else { newest };
            registry.copy(&image, &second).await?;
            Ok::<_, BuildError>(image.digest)
        };
        registry.claim(&name, make).await
    }

    pub async fn files(&self, platform: &Platform, files: Files<'_>, build: &Build<'_>, archive: impl AsyncWrite + Send + Unpin + 'static) -> Result<(), BuildError> {
        let request = self.request(build).await?;
        self.builder(platform, build)?.build(&request, platform, Output::Files(files, Box::new(archive))).await.map(drop)
    }

    pub async fn sources(&self, platforms: &NEVec<Platform>, build: &Build<'_>) -> Result<Sources, BuildError> {
        let definition = &self.definition.build;
        if definition.with_apps().iter().all(|app| app.declared().is_none()) {
            return Ok(Sources::default());
        }
        let (platforms, request) = (distinct(platforms), Request::new(&self.definition, build, Secrets::default()).await?);
        let asking = stream::iter(build.builders).then(async |builder| builder.sources(&request, &platforms).await);
        let mut answers = pin!(asking.filter(|answer| ready(!matches!(answer, Err(BuildError::Connection { .. })))));
        match answers.next().await {
            Some(answer) => answer,
            None => Sources::named(build.registry, definition).await,
        }
    }

    pub(crate) async fn paths(&self, docker: &Docker, platform: &Platform, registry: &Client) -> Result<BTreeSet<String>, BuildError> {
        let build = Build { builders: &[], registry, .. };
        let request = Request::new(&self.definition, &build, Secrets::default()).await?;
        Builder::docker(docker).await?.paths(&request, platform).await
    }

    fn builder<'build>(&self, platform: &Platform, build: &Build<'build>) -> Result<&'build Builder, BuildError> {
        let selected = self.select(platform, build.builders.iter().map(|builder| (builder, builder.offers())));
        selected.ok_or_else(|| BuildError::Unoffered { platform: Box::new(platform.clone()) })
    }

    async fn request<'build>(&'build self, build: &'build Build<'build>) -> Result<Request<'build>, BuildError> { Request::new(&self.definition, build, build.select_secrets(&self.definition)?).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn capture<E>(&self, image: &Image, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        self.define(&image.content, &image.generated, &run).await.map(|build| Capture::new(image, build))
    }
}

// --- [PLATFORMS]

async fn parts(registry: &Client, ResolvedImage { image, variants, .. }: &ResolvedImage, digest: &Digest, sources: &Sources) -> Result<Vec<(PinnedImage, Vec<Platform>)>, RegistryError> {
    let looking = variants.iter().map(async |variant| {
        let platforms = vec![variant.platform.clone()];
        let Some(part) = registry.find(&reference(digest, &image.reference, &platforms, Some(sources))).await? else { return Ok(None) };
        let built = registry.resolve(&part.reference).await?.variants;
        Ok::<_, RegistryError>(built.iter().any(|built| built.manifest == variant.manifest).then_some((part, platforms)))
    });
    future::join_all(looking).await.into_iter().filter_map(Result::transpose).collect()
}

// --- [REFERENCES]

fn reference(digest: &Digest, repository: &Reference, platforms: &[Platform], sources: Option<&Sources>) -> Reference {
    let inputs = sources.filter(|sources| !sources.is_empty()).map_or_else(|| digest.clone(), |sources| identity(&(digest, sources)));
    match distinct(platforms).as_slice() {
        [platform] => with_platform(&tagged(repository, inputs.digest()), platform),
        platforms => tagged(repository, identity(&(inputs, platforms.iter().map(|platform| platforms::display(platform).to_string()).collect::<Vec<_>>())).digest()),
    }
}

fn storage(digest: &Digest, repository: &Reference) -> Reference { tagged(repository, &format!("{}-capture", digest.digest())) }

fn distinct<'platform>(platforms: impl IntoIterator<Item = &'platform Platform>) -> Vec<Platform> {
    let normalized = platforms.into_iter().cloned().map(platforms::normalized);
    normalized.sorted_by_cached_key(|platform| platforms::display(platform).to_string()).dedup().collect()
}

// --- [OUTCOMES]

async fn all<T, E: Into<BuildError>>(work: impl IntoIterator<Item: Future<Output = Result<T, E>>>) -> Result<Vec<T>, BuildError> { collected(future::join_all(work).await) }

fn collected<T, E: Into<BuildError>>(outcomes: impl IntoIterator<Item = Result<T, E>>) -> Result<Vec<T>, BuildError> {
    let (done, failed): (Vec<_>, Vec<_>) = outcomes.into_iter().map(|outcome| outcome.map_err(Into::into)).partition_result();
    match <[_; 1]>::try_from(failed) {
        Ok([failure]) => Err(failure),
        Err(failed) => NEVec::try_from_vec(failed).map_or(Ok(done), |failures| Err(BuildError::Independent(failures))),
    }
}
