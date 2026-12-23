use core::num::NonZero;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use oci_client::manifest::{OciDescriptor, OciImageIndex, OciManifest};
use oci_spec::image::{Digest, Platform};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio::task;

use crate::errors::{RegistryError, digest};
use crate::index::{Manifests, Variant, decode, variants};
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Layout {
    file: NamedTempFile,
    variants: NEVec<Variant>,
}

impl Layout {
    pub async fn open(path: &Path, staging: Option<&Path>) -> Result<Self, RegistryError> {
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        let (mut source, mut destination) = (fs_err::tokio::File::open(path).await?, tokio::fs::File::from_std(file.reopen()?));
        tokio::io::copy(&mut source, &mut destination).await?;
        destination.flush().await?;
        Self::decode(file, Some(path.to_owned())).await
    }

    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> { Self::decode(archive, None).await }

    pub async fn save(&self, path: &Path) -> Result<(), RegistryError> {
        let destination = path.to_owned();
        let staged = NamedTempFile::new_in(path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")))?;
        let (mut source, mut output) = (tokio::fs::File::from_std(self.archive()?), tokio::fs::File::from_std(staged.reopen()?));
        tokio::io::copy(&mut source, &mut output).await?;
        output.sync_all().await?;
        Ok(task::spawn_blocking(move || staged.persist_noclobber(destination).map(drop).map_err(|error| error.error)).await.map_err(io::Error::from)??)
    }

    pub fn archive(&self) -> io::Result<File> { self.file.reopen() }

    #[must_use]
    pub const fn variants(&self) -> &NEVec<Variant> { &self.variants }

    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> {
        let mut matching = self.variants.iter().filter(|variant| platforms::matches(&variant.platform, platform));
        match matching.next() {
            Some(found) if matching.all(|other| (&other.manifest, &other.config) == (&found.manifest, &found.config)) => Ok(found),
            _ => Err(RegistryError::Platform {
                required: platforms::display(platform).to_string(),
                available: self.variants.iter().map(|variant| platforms::display(&variant.platform).to_string()).collect(),
            }),
        }
    }

    async fn decode(file: NamedTempFile, path: Option<PathBuf>) -> Result<Self, RegistryError> {
        let archive = file.reopen()?;
        let blobs = task::spawn_blocking(move || Blobs::list(archive, path)).await.map_err(io::Error::from)??;
        let index = blobs.read(Path::new("index.json"), None).await?;
        let root = digest("index.json", &format!("sha256:{}", hex::encode(Hash::hash(&index))))?;
        let found = variants(&blobs, (OciManifest::ImageIndex(decode::<OciImageIndex>("index.json", &index)?), root), None, NonZero::<usize>::MIN).await?;
        NEVec::try_from_vec(found).map(|variants| Self { file, variants }).ok_or_else(|| blobs.incomplete())
    }
}

struct Blobs {
    archive: Arc<File>,
    path: Option<PathBuf>,
    entries: HashMap<PathBuf, (u64, u64)>,
}

impl Blobs {
    fn list(mut archive: File, path: Option<PathBuf>) -> Result<Self, RegistryError> {
        let length = archive.metadata()?.len();
        let entries = tar::Archive::new(&mut archive)
            .entries_with_seek()?
            .filter_map(|entry| match entry {
                Ok(entry) if entry.header().entry_type().is_file() => {
                    let (offset, size) = (entry.raw_file_position(), entry.size());
                    if offset.checked_add(size).is_none_or(|end| end > length) {
                        return Some(Err(RegistryError::Layout { path: path.clone() }));
                    }
                    match entry.path() {
                        Ok(name) => name.normalize_lexically().ok().map(|normal| Ok((normal, (offset, size)))),
                        Err(source) => Some(Err(source.into())),
                    }
                }
                Ok(_) => None,
                Err(source) => Some(Err(source.into())),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { archive: Arc::new(archive), path, entries })
    }

    fn incomplete(&self) -> RegistryError { RegistryError::Layout { path: self.path.clone() } }

    fn locate(&self, name: &Path, size: Option<i64>) -> Result<(u64, u64), RegistryError> {
        self.entries.get(name).copied().filter(|(_, held)| size.is_none_or(|size| u64::try_from(size) == Ok(*held))).ok_or_else(|| self.incomplete())
    }

    async fn read(&self, name: &Path, size: Option<i64>) -> Result<Vec<u8>, RegistryError> {
        let (offset, length) = self.locate(name, size)?;
        let archive = Arc::clone(&self.archive);
        let read = task::spawn_blocking(move || {
            let mut bytes = vec![0; usize::try_from(length).map_err(io::Error::other)?];
            archive.read_exact_at(&mut bytes, offset).map(|()| bytes)
        });
        Ok(read.await.map_err(io::Error::from)??)
    }
}

impl Manifests for Blobs {
    fn subject(&self) -> String { self.path.as_ref().map_or_else(|| "index.json".to_owned(), |path| path.display().to_string()) }

    async fn manifest(&self, digest: &Digest, size: i64) -> Result<OciManifest, RegistryError> {
        let manifest = decode::<OciManifest>(digest.as_ref(), &self.read(&blob(digest.as_ref()), Some(size)).await?)?;
        if let OciManifest::Image(image) = &manifest {
            let stored = image.layers.iter().filter(|layer| layer.urls.as_ref().is_none_or(Vec::is_empty));
            core::iter::once(&image.config).chain(stored).try_for_each(|descriptor| self.locate(&blob(&descriptor.digest), Some(descriptor.size)).map(drop))?;
        }
        Ok(manifest)
    }

    async fn configuration(&self, descriptor: &OciDescriptor) -> Result<Vec<u8>, RegistryError> { self.read(&blob(&descriptor.digest), Some(descriptor.size)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn blob(digest: &str) -> PathBuf {
    let (algorithm, encoded) = digest.split_once(':').unwrap_or_default();
    Path::new("blobs").join(algorithm).join(encoded)
}
