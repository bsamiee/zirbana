// --- [MODULES] -------------------------------------------------------------------------

mod engines;

use core::iter;
use core::slice;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};

use futures::future;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use tokio::io::AsyncWrite;
use tokio::sync::OnceCell;
use zirbana_docker::Docker;
use zirbana_registry::layout::Layer;
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, ResolvedImage, platforms, tagged};

use crate::buildkit::{Build, Builder, Output, Request, Sources, distinct, with_platform};
use crate::definition::{Capture, Tree};
use crate::dockerfile::{Files, identity};
use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError};
use crate::variables::{VariableName, arguments};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub fn arguments(&self) -> BTreeSet<(&VariableName, &str)> { self.definition.apps().into_iter().flat_map(|app| arguments(&app.variables)).collect() }

    pub fn reference(&self, repository: &Reference, platforms: &NEVec<Platform>, sources: Option<&Sources>) -> Reference {
        reference(&self.digest(), repository, platforms.as_ref().as_slice(), sources)
    }

    // --- [STORAGE]

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        const MEDIA_TYPE: &str = "application/x.image-definition.v1+json";
        let target = storage(&self.digest(), repository);
        if let Some(capture) = registry.find(&target).await? {
            return Ok(capture);
        }
        let definition = serde_json::to_vec(self).map_err(io::Error::from)?;
        let layers = self.folders().into_iter().map(|(_, folder)| folder.clone()).map(|folder| move |layer: &mut Layer<'_>| folder.pack(layer).map_err(io::Error::other));
        let layout = Layout::artifact(MediaType::from(MEDIA_TYPE), definition, layers).await?.annotated(self.definition.labels.clone()).await?;
        Ok(registry.publish(&layout, &target).await?)
    }

    pub async fn find(registry: &Client, repository: &Reference, digest: &Digest, platforms: &NEVec<Platform>, sources: Option<&Sources>) -> Result<Option<Artifact>, BuildError> {
        match registry.find(&reference(digest, repository, platforms.as_ref().as_slice(), sources)).await? {
            Some(image) => Ok(Some(Artifact::Image(image))),
            None => Ok(Self::read(registry, repository, digest).await?.map(|capture| Artifact::Capture(Box::new(capture)))),
        }
    }

    pub async fn built(&self, registry: &Client, repository: &Reference, platforms: &NEVec<Platform>, sources: Option<&Sources>) -> Result<Option<(PinnedImage, Sources)>, BuildError> {
        let [recorded, newest] = [sources, None].map(|sources| self.reference(repository, platforms, sources));
        for name in [Some(&recorded), Some(&newest).filter(|newest| **newest != recorded)].into_iter().flatten() {
            if let Some(image) = registry.find(name).await? {
                let sources = Sources::recorded(registry, &image).await?;
                return Ok(Some((image, sources)));
            }
        }
        Ok(None)
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Option<Self>, BuildError> {
        match Self::recorded(&registry.resolve(&image.reference).await?.annotations) {
            Some(digest) => Self::read(registry, &image.reference, &digest).await,
            None => Ok(None),
        }
    }

    pub async fn promote(registry: &Client, image: &PinnedImage, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let tested = registry.resolve(&image.reference).await?;
        let promoted = tagged(repository, image.digest.digest());
        let Some(digest) = Self::recorded(&tested.annotations) else { return Ok(registry.copy(image, &promoted).await?) };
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
            let Some(digest) = Self::recorded(&resolved.annotations) else { return Ok(vec![image.digest.clone()]) };
            let (capture, sources) = (registry.find(&storage(&digest, &image.reference)).await?, Sources::read(&resolved.annotations)?);
            let parts = parts(registry, &resolved, &digest, &sources).await?.into_iter().map(|(part, _)| part);
            Ok::<_, BuildError>(iter::once(image.clone()).chain(capture).chain(parts).map(|image| image.digest).collect())
        });
        Ok(all(retained).await?.into_iter().flatten().unique().collect())
    }

    async fn read(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Self>, BuildError> {
        let Some(artifact) = registry.find(&storage(digest, repository)).await? else { return Ok(None) };
        let unpacking = registry.unpack(&artifact, |Capture { definition, context, contexts }: &Capture<Tree>, layers| {
            let mut layers = layers.into_iter();
            let mut unpack = |tree: &Tree| {
                let mut layer = layers.next().ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "the capture holds fewer folders than its definition states"))?;
                Snapshot::unpack(&mut layer, tree.0)
            };
            let context = unpack(context);
            let contexts = contexts.iter().map(|(name, tree)| Ok((name.clone(), unpack(tree)?))).collect::<Result<_, SourceError>>();
            Ok(context.and_then(|context| Ok(Self { definition: definition.clone(), context, contexts: contexts? })))
        });
        let (stored, capture) = unpacking.await?;
        let found = stored.digest();
        (found == *digest).ok_or_else(|| RegistryError::Content { expected: digest.clone(), found })?;
        Ok(Some(capture?))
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
                let joining = async { Ok::<_, BuildError>(registry.join(repository, &digests, build.annotations(self)).await?.digest) };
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

    fn builder<'build>(&self, platform: &Platform, build: &Build<'build>) -> Result<&'build Builder, BuildError> {
        let selected = self.select(platform, build.builders.iter().map(|builder| (builder, builder.offers())));
        selected.ok_or_else(|| BuildError::Unoffered { platform: Box::new(platform.clone()) })
    }

    async fn request<'build>(&'build self, build: &'build Build<'build>) -> Result<Request<'build>, BuildError> { Request::new(self, build, build.select_secrets(&self.definition)?).await }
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

// --- [OUTCOMES]

async fn all<T, E: Into<BuildError>>(work: impl IntoIterator<Item: Future<Output = Result<T, E>>>) -> Result<Vec<T>, BuildError> { collected(future::join_all(work).await) }

fn collected<T, E: Into<BuildError>>(outcomes: impl IntoIterator<Item = Result<T, E>>) -> Result<Vec<T>, BuildError> {
    let (done, failed): (Vec<_>, Vec<_>) = outcomes.into_iter().map(|outcome| outcome.map_err(Into::into)).partition_result();
    match <[_; 1]>::try_from(failed) {
        Ok([failure]) => Err(failure),
        Err(failed) => NEVec::try_from_vec(failed).map_or(Ok(done), |failures| Err(BuildError::Independent(failures))),
    }
}
