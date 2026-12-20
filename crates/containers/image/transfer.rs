use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::pin::pin;

use bollard::query_parameters::{ExportImageOptions, ImportImageOptions};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEVec, nev};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Descriptor, Digest, ImageConfiguration, ImageIndex, ImageManifest, Platform};
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use zirbana_docker::endpoint::{Daemon, Docker};

use crate::acquisition::{Observation, matches_platform, observe_image, platform_json, runnable_platform, spell_platform};
use crate::error::{Call, ImageError};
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
        let mut matching = self.variants.iter().filter(|(available, _)| matches_platform(available, platform));
        match (matching.next(), matching.next()) {
            (Some((_, digests)), None) => Ok(digests),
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

fn archived(mut reader: File, call: &Call) -> Result<NEVec<(Platform, Digests)>, ImageError> {
    let absent = || ImageError::TransferArchive { call: call.clone() };
    let entries = tar::Archive::new(&mut reader)
        .entries_with_seek()?
        .filter_map(|entry| match entry {
            Ok(entry) => entry.header().entry_type().is_file().then(|| Ok((entry.path()?.into_owned(), (entry.raw_file_position(), entry.size())))),
            Err(error) => Some(Err(error)),
        })
        .collect::<io::Result<HashMap<_, _>>>()?;
    let position = |path: &Path| entries.get(path).copied().ok_or_else(absent);
    let blob = |descriptor: &Descriptor| {
        let digest = descriptor.digest();
        let path = Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest());
        let entry = position(&path)?;
        (entry.1 == descriptor.size()).ok_or_else(absent)?;
        Ok::<_, ImageError>(entry)
    };
    let index: ImageIndex = decode(&mut reader, position(Path::new("index.json"))?, call)?;
    let mut pending = index.manifests().iter().cloned().map(|descriptor| (descriptor, None)).collect::<Vec<_>>();
    let mut visited = HashSet::new();
    let mut variants = Vec::new();
    while let Some((descriptor, inherited)) = pending.pop() {
        let platform = descriptor.platform().clone().or(inherited);
        let manifest = descriptor.digest().clone();
        match (descriptor.artifact_type(), descriptor.media_type().as_ref(), platform.as_ref()) {
            (Some(_), _, _) => {}
            (_, _, Some(platform)) if !runnable_platform(platform) => {}
            (_, _, _) if descriptor.annotations().as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.type")).is_some_and(|kind| kind == "attestation-manifest") => {}
            (None, OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE, _) =>
                if visited.insert(manifest) {
                    let nested: ImageIndex = decode(&mut reader, blob(&descriptor)?, call)?;
                    pending.extend(nested.manifests().iter().cloned().map(|entry| (entry, platform.clone())));
                },
            (None, OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE, _) => {
                let content: ImageManifest = decode(&mut reader, blob(&descriptor)?, call)?;
                if content.artifact_type().is_some() || !matches!(content.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) {
                    continue;
                }
                let platform = match platform {
                    Some(platform) => platform,
                    None => {
                        let config: ImageConfiguration = decode(&mut reader, blob(content.config())?, call)?;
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
                let entry = (platform, Digests { manifest, config: content.config().digest().clone() });
                if runnable_platform(&entry.0) && !variants.contains(&entry) {
                    variants.push(entry);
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
