use core::num::NonZero;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

use futures::future;
use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Digest};
use tar::Header;
use zirbana_docker::ImageStore;
use zirbana_registry::layout::{Files, Layer};
use zirbana_registry::{Client, InspectedImage, Layout, PinnedImage, RegistryError, platforms};

use crate::buildkit::{Builder, FileTree};
use crate::definition::{Image, ImageDefinition, Recipe};
use crate::ecosystems::EcosystemError;
use crate::ecosystems::evaluation::Evaluation;
use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const DEFINITION: &str = "definition.json";
const SOURCE: &str = "source";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Capture {
    definition: ImageDefinition,
    source: Snapshot,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn capture<E>(&self, image: &Image, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        let Image { content, platforms, generated, labels } = image;
        let application = content.application();
        let inputs = match application {
            Some(application) => Some(application.inputs(self.manifests().await?, run).await?),
            None => None,
        };
        let Recipe { dockerfile, images, cross, paths, written } = Recipe::new(content, inputs.as_ref(), generated)?;
        let source = self.scope(paths).await?.with(written).await?;
        let mut platforms = platforms.clone();
        platforms.sort_by(|left, right| platforms::display(left).to_string().cmp(&platforms::display(right).to_string()));
        let definition = ImageDefinition {
            tree: source.tree(),
            dockerfile,
            images,
            arguments: application.map_or_default(|application| application.arguments.clone()),
            secrets: application.map_or_default(|application| application.secrets.clone()),
            labels: labels.clone(),
            cross,
            platforms,
        };
        Ok(Capture { definition, source })
    }
}

impl Capture {
    #[must_use]
    pub const fn definition(&self) -> &ImageDefinition { &self.definition }

    pub async fn load(&self, builder: &Builder, name: &str) -> Result<Digest, BuildError> {
        let digest = builder.image(name, &self.definition, FileTree::read(&self.source).await?, None).await?;
        if let Some((docker, _)) = builder.engine() {
            docker.tag_image(digest.as_ref(), name).await?;
        }
        Ok(digest)
    }

    pub async fn publish(&self, builders: &[Builder], registry: &Client, repository: &Reference) -> Result<InspectedImage, NEVec<BuildError>> {
        let target = self.definition.published_in(repository);
        if let Some(held) = find(registry, &target).await? {
            return Ok(held);
        }
        let files = FileTree::read(&self.source).await?;
        let building = self.definition.platforms.iter().map(async |platform| {
            let definition = ImageDefinition { platforms: NEVec::new(platform.clone()), ..self.definition.clone() };
            let part = definition.published_in(repository);
            match find(registry, &part).await? {
                Some(held) => Ok(held.image.digest),
                None => {
                    let runs = |builder: &&Builder| definition.cross || builder.platforms().iter().any(|offered| platforms::matches(offered, platform));
                    let builder = builders.iter().find(runs).ok_or_else(|| BuildError::Unoffered {
                        platform: platforms::display(platform).to_string(),
                        offered: builders.iter().flat_map(Builder::platforms).map(|offered| platforms::display(offered).to_string()).unique().collect(),
                    })?;
                    push(builder, &definition, files.clone(), registry, &part).await
                }
            }
        });
        let (built, failed): (Vec<_>, Vec<_>) = future::join_all(building).await.into_iter().partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        let digest = registry.join(&target, &built).await.map_err(BuildError::from)?;
        Ok(registry.inspect(&target.clone_with_digest(digest.to_string()), None, NonZero::<usize>::MIN).await.map_err(BuildError::from)?)
    }

    pub async fn pack(&self) -> Result<Layout, BuildError> {
        let (files, definition) = (FileTree::read(&self.source).await?, serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        let platform = self.definition.platforms.first().clone();
        let write = move |layer: &mut Layer<'_>| {
            let mut header = Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(u64::try_from(definition.len()).map_err(io::Error::other)?);
            layer.append_data(&mut header, DEFINITION, definition.as_slice())?;
            files.append(layer, Path::new(SOURCE))
        };
        Ok(Layout::pack([(platform, Config::default(), write)]).await?)
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Self, BuildError> {
        let reference = image.reference.parse::<Reference>().map_err(|source| RegistryError::Reference { image: image.reference.clone(), source })?;
        let found = registry.inspect(&reference, None, NonZero::<usize>::MIN).await?;
        let variant = found.variants.first().ok_or(RegistryError::Layout { path: None })?;
        let (_, unpacked) = registry.unpack(&found.image, variant, |files| Ok(unpack(files))).await?;
        Ok(unpacked?)
    }
}

async fn push(builder: &Builder, definition: &ImageDefinition, files: FileTree, registry: &Client, target: &Reference) -> Result<Digest, BuildError> {
    match builder.engine() {
        Some((docker, ImageStore::GraphDriver)) => {
            let digest = builder.image(&target.whole(), definition, files, None).await?;
            Ok(registry.publish(target, &docker.export_image(&digest, &definition.platforms).await?).await?)
        }
        Some((_, ImageStore::Containerd)) | None => builder.image(&target.whole(), definition, files, Some(registry.credentials())).await,
    }
}

async fn find(registry: &Client, target: &Reference) -> Result<Option<InspectedImage>, BuildError> {
    match registry.inspect(target, None, NonZero::<usize>::MIN).await {
        Err(absent) if absent.is_missing() => Ok(None),
        found => Ok(found.map(Some)?),
    }
}

fn unpack(files: &mut Files) -> Result<Capture, SourceError> {
    let mut entries = files.entries()?;
    let mut stated = Vec::new();
    entries.next().transpose()?.ok_or(ErrorKind::UnexpectedEof).map_err(io::Error::from)?.read_to_end(&mut stated)?;
    let definition = serde_path_to_error::deserialize::<_, ImageDefinition>(&mut serde_json::Deserializer::from_slice(&stated)).map_err(io::Error::other)?;
    let source = Snapshot::stage(definition.tree.kind(), |repository, editor| {
        entries.try_for_each(|entry| {
            let mut entry = entry?;
            let path = entry.path()?.strip_prefix(SOURCE).map_err(io::Error::other)?.to_owned();
            let (kind, bytes) = match entry.link_name_bytes() {
                Some(target) => (EntryKind::Link, target.into_owned()),
                None => {
                    let kind = if entry.header().mode()? & 0o100 == 0 { EntryKind::Blob } else { EntryKind::BlobExecutable };
                    let mut bytes = Vec::new();
                    entry.read_to_end(&mut bytes)?;
                    (kind, bytes)
                }
            };
            editor.upsert(path.as_os_str().as_encoded_bytes().as_bstr(), kind, repository.write_blob(bytes)?)?;
            Ok(())
        })
    })?;
    let (expected, found) = (definition.tree, source.tree());
    if expected == found { Ok(Capture { definition, source }) } else { Err(SourceError::Changed { expected, found }) }
}
