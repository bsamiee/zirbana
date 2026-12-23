use core::pin::pin;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use bollard::query_parameters::{ExportImageOptions, ImportImageOptions};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEVec, nev};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Arch, Digest, ImageConfiguration, ImageManifest, MediaType, Os, Platform, SCHEMA_VERSION};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use zirbana_docker::endpoint::{Daemon, Docker};

use crate::acquisition::{Observation, matches_platform, observe_image, platform_json, runnable_platform, spell_platform};
use crate::errors::{Call, ImageError};
use crate::registry::Digests;

// --- [MODELS] ----------------------------------------------------------------------------

#[derive(Debug)]
pub struct Archive {
    file: NamedTempFile,
    variants: NEVec<(Platform, Digests)>,
}

impl Archive {
    pub async fn export(source: &Docker, platform: &Platform, digest: &Digest) -> Result<Self, ImageError> { Self::export_platforms(source, &nev![platform.clone()], digest, None).await }

    pub async fn export_platforms(source: &Docker, platforms: &NEVec<Platform>, digest: &Digest, staging: Option<&Path>) -> Result<Self, ImageError> {
        let expected = stream::iter(platforms.iter())
            .then(async |platform| {
                let observation =
                    observe_image(source, digest.as_ref(), Some(platform)).await?.filter(|held| held.carries(digest)).ok_or_else(|| ImageError::TransferMissing { digest: digest.clone() })?;
                Ok::<_, ImageError>((platform, observation))
            })
            .try_collect::<Vec<_>>()
            .await?;
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        let mut output = tokio::fs::File::from_std(file.reopen()?);
        let options = ExportImageOptions { platform: Some(platforms.iter().map(platform_json).collect()) };
        let mut chunks = pin!(source.export_image(digest.as_ref(), Some(options)));
        while let Some(bytes) = chunks.try_next().await.map_err(|failure| ImageError::Transfer { digest: digest.clone(), source: Box::new(failure.into()) })? {
            output.write_all(&bytes).await?;
        }
        output.flush().await?;
        let archive = Self::read(file, Call::Archive { digest: digest.clone() }).await?;
        expected.into_iter().try_for_each(|(platform, from)| {
            let digests = archive.digests(platform)?;
            let (wanted, actual) = from.manifest.as_ref().map_or((&from.id, &digests.config), |manifest| (manifest, &digests.manifest));
            (wanted == actual).ok_or_else(|| ImageError::Moved { image: actual.to_string(), digest: wanted.clone() })
        })?;
        Ok(archive)
    }

    pub async fn open(path: &Path, staging: Option<&Path>) -> Result<Self, ImageError> {
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        let (mut source, mut destination) = (fs_err::tokio::File::open(path).await?, tokio::fs::File::from_std(file.reopen()?));
        tokio::io::copy(&mut source, &mut destination).await?;
        destination.flush().await?;
        Self::read(file, Call::ArchiveFile { path: path.to_owned() }).await
    }

    pub async fn save(&self, path: &Path) -> Result<(), ImageError> {
        let destination = path.to_owned();
        let staged = NamedTempFile::new_in(path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")))?;
        let (mut source, mut output) = (tokio::fs::File::from_std(self.file.reopen()?), tokio::fs::File::from_std(staged.reopen()?));
        tokio::io::copy(&mut source, &mut output).await?;
        output.sync_all().await?;
        tokio::task::spawn_blocking(move || staged.persist_noclobber(destination).map(drop).map_err(|error| error.error)).await.map_err(io::Error::other)??;
        Ok(())
    }

    pub fn digests(&self, platform: &Platform) -> Result<&Digests, ImageError> {
        let mut matching = self.variants.iter().filter(|(available, _)| matches_platform(available, platform)).map(|(_, digests)| digests);
        match matching.next() {
            Some(digests) if matching.all(|other| other == digests) => Ok(digests),
            _ => Err(ImageError::ArchivePlatform { required: spell_platform(platform), available: self.variants.iter().map(|(variant, _)| spell_platform(variant)).collect() }),
        }
    }

    async fn read(file: NamedTempFile, call: Call) -> Result<Self, ImageError> {
        let input = file.reopen()?;
        let variants = tokio::task::spawn_blocking(move || archived(input, &call)).await.map_err(io::Error::other)??;
        Ok(Self { file, variants })
    }

    pub async fn import(&self, destination: &Docker, daemon: &Daemon) -> Result<Observation, ImageError> {
        let digest = self.digests(&daemon.platform)?.native_id(daemon.store);
        let missing = || ImageError::TransferMissing { digest: digest.clone() };
        let observe = async || observe_image(destination, digest.as_ref(), Some(&daemon.platform)).await.map(|held| held.filter(|held| &held.id == digest));
        match observe().await? {
            Some(held) => Ok(held),
            None => {
                let input = tokio::fs::File::from_std(self.file.reopen()?);
                let options = ImportImageOptions { quiet: true, platform: self.variants.iter().nth(1).map(|_| vec![platform_json(&daemon.platform)]) };
                destination
                    .import_image_stream(options, ReaderStream::new(input), None)
                    .try_for_each(async |_| Ok(()))
                    .await
                    .map_err(|source| ImageError::Transfer { digest: digest.clone(), source: Box::new(source.into()) })?;
                observe().await?.ok_or_else(missing)
            }
        }
    }
}

// --- [OPERATIONS] ------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    schema_version: u32,
    artifact_type: Option<MediaType>,
    manifests: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    media_type: MediaType,
    digest: Digest,
    size: u64,
    artifact_type: Option<MediaType>,
    annotations: Option<HashMap<String, String>>,
    platform: Option<EntryPlatform>,
}

#[derive(Deserialize)]
struct EntryPlatform {
    os: Os,
    architecture: Arch,
    variant: Option<String>,
    #[serde(rename = "os.version")]
    os_version: Option<String>,
    #[serde(rename = "os.features")]
    os_features: Option<Vec<String>>,
    features: Option<Vec<String>>,
}

impl From<EntryPlatform> for Platform {
    fn from(platform: EntryPlatform) -> Self {
        let mut decoded = Self::default();
        decoded
            .set_os(platform.os)
            .set_architecture(platform.architecture)
            .set_variant(platform.variant)
            .set_os_version(platform.os_version)
            .set_os_features(platform.os_features)
            .set_features(platform.features);
        decoded
    }
}

fn archived(mut reader: File, call: &Call) -> Result<NEVec<(Platform, Digests)>, ImageError> {
    let absent = || ImageError::TransferArchive { call: call.clone() };
    let file_len = reader.metadata()?.len();
    let entries = tar::Archive::new(&mut reader)
        .entries_with_seek()?
        .filter_map(|entry| match entry {
            Ok(entry) if entry.header().entry_type().is_file() => {
                let (offset, size) = (entry.raw_file_position(), entry.size());
                if offset.checked_add(size).is_none_or(|end| end > file_len) {
                    return Some(Err(absent()));
                }
                match entry.path() {
                    Ok(path) => path.normalize_lexically().ok().map(|normalized| Ok((normalized, (offset, size)))),
                    Err(error) => Some(Err(error.into())),
                }
            }
            Ok(_) => None,
            Err(error) => Some(Err(error.into())),
        })
        .collect::<Result<HashMap<_, _>, ImageError>>()?;
    let position = |path: &Path| entries.get(path).copied().ok_or_else(absent);
    let blob = |digest: &Digest, size: u64| {
        let path = Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest());
        let located = position(&path)?;
        (located.1 == size).ok_or_else(absent)?;
        Ok::<_, ImageError>(located)
    };
    let index: Index = decode(&mut reader, position(Path::new("index.json"))?, call)?;
    (index.schema_version == SCHEMA_VERSION && index.artifact_type.is_none()).ok_or_else(absent)?;
    let mut pending = index.manifests.into_iter().map(|entry| (entry, None)).collect::<Vec<_>>();
    let mut visited: HashMap<Digest, Vec<Option<Platform>>> = HashMap::new();
    let mut variants = Vec::new();
    while let Some((entry, inherited)) = pending.pop() {
        let platform = entry.platform.map(Platform::from).or(inherited);
        if entry.artifact_type.is_some()
            || platform.as_ref().is_some_and(|target| !runnable_platform(target))
            || entry.annotations.as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.type")).is_some_and(|kind| kind == "attestation-manifest")
        {
            continue;
        }
        let manifest = entry.digest;
        match entry.media_type.as_ref() {
            OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE => {
                let seen = visited.entry(manifest.clone()).or_default();
                if !seen.contains(&platform) {
                    seen.push(platform.clone());
                    let nested: Index = decode(&mut reader, blob(&manifest, entry.size)?, call)?;
                    (nested.schema_version == SCHEMA_VERSION).ok_or_else(absent)?;
                    if nested.artifact_type.is_none() {
                        pending.extend(nested.manifests.into_iter().map(|child| (child, platform.clone())));
                    }
                }
            }
            OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE => {
                let content: ImageManifest = decode(&mut reader, blob(&manifest, entry.size)?, call)?;
                if content.artifact_type().is_some() || !matches!(content.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) {
                    continue;
                }
                let config_entry = blob(content.config().digest(), content.config().size())?;
                for layer in content.layers() {
                    if layer.urls().as_ref().is_none_or(Vec::is_empty) && layer.data().is_none() {
                        blob(layer.digest(), layer.size())?;
                    }
                }
                let resolved = match platform {
                    Some(known) => known,
                    None => {
                        let config: ImageConfiguration = decode(&mut reader, config_entry, call)?;
                        let mut decoded = Platform::default();
                        decoded
                            .set_os(config.os().clone())
                            .set_architecture(config.architecture().clone())
                            .set_variant(config.variant().clone())
                            .set_os_version(config.os_version().clone())
                            .set_os_features(config.os_features().clone());
                        decoded
                    }
                };
                let variant = (resolved, Digests { manifest, config: content.config().digest().clone() });
                if runnable_platform(&variant.0) && !variants.contains(&variant) {
                    variants.push(variant);
                }
            }
            _ => {}
        }
    }
    NEVec::try_from_vec(variants).ok_or_else(absent)
}

fn decode<T: DeserializeOwned>(reader: &mut File, (offset, size): (u64, u64), call: &Call) -> Result<T, ImageError> {
    reader.seek(SeekFrom::Start(offset))?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_reader(reader.take(size))).map_err(|source| ImageError::Undecoded { call: call.clone(), source })
}
