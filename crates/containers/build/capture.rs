use core::iter;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use serde::{Deserialize, Serialize};
use serde_json::{Deserializer, json};
use tokio::io::AsyncWrite;
use tokio::sync::OnceCell;
use zirbana_docker::Docker;
use zirbana_registry::layout::Layer;
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, ResolvedImage, platforms, tagged};

use crate::buildkit::{Build, Builder, Output, Pin, Request, distinct, with_platform};
use crate::definition::{Capture, Tree};
use crate::dockerfile::{Files, identity};
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::source::{Snapshot, SourceError};
use crate::variables::{VariableName, arguments, secrets};

// --- [MODULES] -------------------------------------------------------------------------

mod engines;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildInputs {
    pub capture: Digest,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, Pin> = BTreeMap::new(),
}

impl BuildInputs {
    const KEY: &str = "x.image-definition.inputs";

    // --- [RECORDS]

    pub async fn recorded(registry: &Client, image: &PinnedImage) -> Result<Option<Self>, BuildError> { Ok(Self::read(&registry.resolve(&image.reference).await?.annotations)?) }

    fn read(annotations: &BTreeMap<String, String>) -> io::Result<Option<Self>> {
        let record = annotations.get(Self::KEY).map(|record| serde_path_to_error::deserialize(&mut Deserializer::from_str(record)));
        record.transpose().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))
    }

    pub(crate) fn record(&self) -> (String, String) { (Self::KEY.to_owned(), json!(self).to_string()) }

    // --- [IMAGES]

    pub fn reference<'platform>(&self, repository: &Reference, platforms: impl IntoIterator<Item = &'platform Platform>) -> Reference {
        let inputs = if self.sources.is_empty() { self.capture.clone() } else { identity(self) };
        match distinct(platforms).as_slice() {
            [platform] => with_platform(&tagged(repository, inputs.digest()), platform),
            platforms => tagged(repository, identity(&(inputs, platforms.iter().map(|platform| platforms::display(platform).to_string()).collect::<Vec<_>>())).digest()),
        }
    }

    pub async fn built(&self, registry: &Client, repository: &Reference, platforms: &NEVec<Platform>) -> Result<Option<(PinnedImage, Self)>, BuildError> {
        for name in self.names(repository, platforms).iter().unique() {
            if let Some(image) = registry.find(name).await? {
                return Ok(Self::recorded(registry, &image).await?.map(|inputs| (image, inputs)));
            }
        }
        Ok(None)
    }

    fn names<'platform>(&self, repository: &Reference, platforms: impl IntoIterator<Item = &'platform Platform> + Copy) -> [Reference; 2] {
        [self, &Self { capture: self.capture.clone(), .. }].map(|inputs| inputs.reference(repository, platforms))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Destination<'build> {
    Engines(&'build Reference, &'build NEVec<&'build Docker>),
    Registry(&'build Reference, &'build NEVec<Platform>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub fn arguments(&self) -> BTreeSet<(&VariableName, &str)> { self.definition.apps().into_iter().flat_map(|app| arguments(&app.variables)).collect() }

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

    pub async fn fetch(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Self>, BuildError> {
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

    pub async fn promote(registry: &Client, image: &PinnedImage, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let ResolvedImage { variants, annotations, .. } = registry.resolve(&image.reference).await?;
        let (inputs, promoted) = (BuildInputs::read(&annotations)?, tagged(repository, image.digest.digest()));
        let Some(inputs) = inputs else { return Ok(registry.copy(image, &promoted).await?) };
        if let Some(capture) = registry.find(&storage(&inputs.capture, &image.reference)).await? {
            registry.copy(&capture, &storage(&inputs.capture, repository)).await?;
        }
        let promoted = registry.copy(image, &promoted).await?;
        let platforms = variants.into_iter().map(|variant| variant.platform).collect::<Vec<_>>();
        let names = iter::once(platforms.as_slice()).chain(platforms.iter().map(slice::from_ref)).map(|platforms| inputs.names(repository, platforms)).unique();
        let naming = names.map(async |[name, newest]| {
            registry.copy(&promoted, &newest).await?;
            registry.claim(&name, async || Ok::<_, RegistryError>(promoted.digest.clone())).await
        });
        all(naming).await?;
        Ok(promoted)
    }

    pub async fn retained(registry: &Client, images: &[PinnedImage]) -> Result<Vec<Digest>, BuildError> {
        let retained = images.iter().map(async |image| {
            let ResolvedImage { variants, annotations, .. } = registry.resolve(&image.reference).await?;
            let Some(inputs) = BuildInputs::read(&annotations)? else { return Ok(vec![image.digest.clone()]) };
            let parts = variants.iter().map(|variant| inputs.reference(&image.reference, [&variant.platform]));
            let stored = all(parts.chain([storage(&inputs.capture, &image.reference)]).map(async |name| registry.find(&name).await)).await?;
            Ok::<_, BuildError>(iter::once(image).chain(stored.iter().flatten()).map(|image| image.digest.clone()).collect())
        });
        Ok(all(retained).await?.into_iter().flatten().unique().collect())
    }

    // --- [BUILDS]

    pub async fn build(&self, destination: Destination<'_>, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        match destination {
            Destination::Registry(repository, platforms) => self.build_for_registry(repository, &distinct(platforms), build).await,
            Destination::Engines(name, engines) => self.build_for_engines(name, engines, build).await,
        }
    }

    pub async fn files(&self, platform: &Platform, files: Files<'_>, build: &Build<'_>, archive: impl AsyncWrite + Send + Unpin + 'static) -> Result<(), BuildError> {
        let request = self.request(build).await?;
        self.builder(platform, build)?.build(&request, platform, Output::Files(files, Box::new(archive))).await.map(drop)
    }

    async fn build_for_registry(&self, repository: &Reference, platforms: &[Platform], build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let (registry, inputs, published, request) = (build.registry, build.inputs(self), OnceCell::new(), OnceCell::new());
        let whole = inputs.names(repository, platforms);
        if let Some(image) = registry.find(&whole[0]).await? {
            return Ok(image);
        }
        let parts = platforms.iter().map(async |platform| {
            let part = inputs.names(repository, [platform]);
            Ok::<_, BuildError>(match registry.find(&part[0]).await? {
                Some(image) => Either::Left(image),
                None => Either::Right((part, platform, self.builder(platform, build)?)),
            })
        });
        let building = all(parts).await?.into_iter().map(async |part| match part {
            Either::Left(image) => Ok(image),
            Either::Right((part, platform, builder)) => {
                let request = request.get_or_try_init(|| self.request(build)).await?;
                self.claim(&part, registry, &published, builder.image(request, platform, Output::Registry(&part[0]))).await
            }
        });
        match <[_; 1]>::try_from(all(building).await?) {
            Ok([image]) => Ok(image),
            Err(images) => {
                let images = iter::zip(platforms.iter().cloned(), images.into_iter().map(|image| image.digest)).collect::<Vec<_>>();
                let joining = async { Ok::<_, BuildError>(registry.join(repository, &images, build.annotations(self)).await?.digest) };
                self.claim(&whole, registry, &published, joining).await
            }
        }
    }

    async fn claim<F>(&self, [name, newest]: &[Reference; 2], registry: &Client, published: &OnceCell<PinnedImage>, making: F) -> Result<PinnedImage, BuildError>
    where F: Future<Output = Result<Digest, BuildError>> {
        let make = async || {
            let (made, published) = future::join(making, published.get_or_try_init(|| self.publish(registry, name))).await;
            let image = PinnedImage::new(name, made?);
            published?;
            let second = if newest == name { tagged(name, image.digest.digest()) } else { newest.clone() };
            registry.copy(&image, &second).await?;
            Ok::<_, BuildError>(image.digest)
        };
        registry.claim(name, make).await
    }

    fn builder<'build>(&self, platform: &Platform, build: &Build<'build>) -> Result<&'build Builder, BuildError> {
        self.select(platform, build.builders.iter().map(|builder| (builder, &builder.offer)))
    }

    async fn request<'build>(&'build self, build: &'build Build<'build>) -> Result<Request<'build>, BuildError> {
        let apps = self.definition.apps();
        let selected = Secrets::select(apps.iter().flat_map(|app| secrets(&app.variables)), build.secrets)?;
        selected.variables(apps.iter().filter(|app| app.is_generated()).flat_map(|app| secrets(&app.variables)))?;
        Request::new(self, build, selected).await
    }
}

fn storage(digest: &Digest, repository: &Reference) -> Reference { tagged(repository, &format!("{}-capture", digest.digest())) }

async fn all<T, E: Into<BuildError>>(work: impl IntoIterator<Item: Future<Output = Result<T, E>>>) -> Result<Vec<T>, BuildError> {
    let (done, failed): (Vec<_>, Vec<_>) = future::join_all(work).await.into_iter().map(|outcome| outcome.map_err(Into::into)).partition_result();
    match <[_; 1]>::try_from(failed) {
        Ok([failure]) => Err(failure),
        Err(failed) => NEVec::try_from_vec(failed).map_or(Ok(done), |failures| Err(BuildError::Independent(failures))),
    }
}
