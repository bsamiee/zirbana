use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use bollard::query_parameters::{ExportImageOptions, ImportImageOptions};
use futures::TryStreamExt;
use oci_client::manifest::{IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Digest, ImageIndex, ImageManifest};
use serde::de::DeserializeOwned;
use tar::Archive;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::task;
use tokio_util::io::{ReaderStream, StreamReader};
use zirbana_docker::endpoint::{Daemon, Docker, Store};
use crate::registry::Digests;

use crate::acquisition::{Observation, observe_image, platform_json};
use crate::error::{Call, ImageError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn transfer(source: &Docker, (destination, daemon): (&Docker, &Daemon), digest: &Digest) -> Result<Observation, ImageError> {
    let missing = || ImageError::TransferMissing { digest: digest.clone() };
    let platform = &daemon.platform;
    let from = observe_image(source, digest.as_ref(), Some(platform)).await?.filter(|held| &held.id == digest).ok_or_else(missing)?;
    let observe = async |id: &Digest| observe_image(destination, id.as_ref(), Some(platform)).await.map(|held| held.filter(|held| &held.id == id));
    if let Some(held) = observe(digest).await?.filter(|held| held.manifest == from.manifest) {
        return Ok(held);
    }
    let mut archive = tokio::fs::File::from_std(tempfile::tempfile()?);
    let platforms = Some(vec![platform_json(platform)]);
    let chunks = source.export_image(digest.as_ref(), Some(ExportImageOptions { platform: platforms })).map_err(io::Error::other);
    tokio::io::copy(&mut StreamReader::new(chunks), &mut archive).await?;
    archive.flush().await?;
    let reader = archive.try_clone().await?.into_std().await;
    let call = Call::Archive { digest: digest.clone() };
    let identity = task::spawn_blocking(move || archived(reader, &call)).await.map_err(io::Error::other)??;
    let source_id = from.manifest.as_ref().unwrap_or(&from.id);
    let exported_id = if from.manifest.is_some() { &identity.manifest } else { &identity.config };
    if source_id != exported_id {
        return Err(ImageError::Moved { image: exported_id.to_string(), digest: source_id.clone() });
    }
    let target = match daemon.store {
        Store::Containerd => &identity.manifest,
        Store::Graph => &identity.config,
    };
    match observe(target).await? {
        Some(held) => Ok(held),
        None => {
            archive.seek(SeekFrom::Start(0)).await?;
            let options = ImportImageOptions { quiet: true, platform: None };
            destination
                .import_image_stream(options, ReaderStream::new(archive), None)
                .try_for_each(async |_| Ok(()))
                .await
                .map_err(|source| ImageError::Transfer { digest: digest.clone(), source: source.into() })?;
            observe(target).await?.ok_or_else(missing)
        }
    }
}

fn archived(mut reader: File, call: &Call) -> Result<Digests, ImageError> {
    let absent = || ImageError::TransferArchive { call: call.clone() };
    reader.seek(SeekFrom::Start(0))?;
    let entries = Archive::new(&mut reader)
        .entries_with_seek()?
        .filter_map(|entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return Some(Err(error)),
            };
            entry.header().entry_type().is_file().then(|| Ok((entry.path()?.into_owned(), (entry.raw_file_position(), entry.size()))))
        })
        .collect::<io::Result<HashMap<_, _>>>()?;
    let position = |path: &Path| entries.get(path).copied().ok_or_else(absent);
    let index: ImageIndex = decode(&mut reader, position(Path::new("index.json"))?, call)?;
    let [descriptor] = index.manifests().as_slice() else { return Err(absent()) };
    if !matches!(descriptor.media_type().as_ref(), OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE) {
        return Err(absent());
    }
    let manifest = descriptor.digest().clone();
    let blob = Path::new("blobs").join(manifest.algorithm().to_string()).join(manifest.digest());
    let content: ImageManifest = decode(&mut reader, position(&blob)?, call)?;
    Ok(Digests { manifest, config: content.config().digest().clone() })
}

fn decode<T: DeserializeOwned>(reader: &mut File, (offset, size): (u64, u64), call: &Call) -> Result<T, ImageError> {
    reader.seek(SeekFrom::Start(offset))?;
    let mut decoder = serde_json::Deserializer::from_reader(reader.take(size));
    serde_path_to_error::deserialize(&mut decoder).map_err(|source| ImageError::Undecoded { call: call.clone(), source })
}
