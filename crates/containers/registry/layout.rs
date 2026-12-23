use core::num::NonZero;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::stream;
use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, MediaType, Platform};
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, SeekFrom};
use tokio::task;

use crate::errors::{RegistryError, digest};
use crate::index::{Index, Manifest, Manifests, Variant, decode, embedded, variants};
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Layout {
    file: NamedTempFile,
    blobs: Blobs,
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
        let (_, index, root) = blobs.index().await?;
        let found = variants(&blobs, (Manifest::Index(index), root), None, NonZero::<usize>::MIN).await?;
        let variants = NEVec::try_from_vec(found).ok_or_else(|| blobs.incomplete())?;
        Ok(Self { file, blobs, variants })
    }

    pub(crate) async fn publish(&self, client: &oci_client::Client, reference: &Reference, auth: &RegistryAuth) -> Result<Digest, RegistryError> {
        let (bytes, index, root) = self.blobs.index().await?;
        if let Some(expected) = reference.digest().filter(|expected| *expected != root.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: root });
        }
        let mut publishing = Publication { layout: self, client, reference, auth, manifests: HashSet::new(), blobs: HashSet::new() };
        for entry in index.manifests {
            publishing.manifest(&entry.descriptor).await?;
        }
        let target = match (reference.tag(), reference.digest()) {
            (Some(tag), Some(_)) => Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned()),
            (None, Some(_)) => publishing.by_digest(&root),
            _ => reference.clone(),
        };
        publishing.put(&target, index.media_type.as_ref().unwrap_or(&MediaType::ImageIndex), bytes).await
    }
}

#[derive(Debug)]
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

    async fn index(&self) -> Result<(Vec<u8>, Index, Digest), RegistryError> {
        let name = "index.json";
        let bytes = self.read(Path::new(name), None).await?;
        let index = decode(name, &bytes)?;
        let root = digest(name, &format!("sha256:{}", hex::encode(Hash::hash(&bytes))))?;
        Ok((bytes, index, root))
    }

    fn locate(&self, name: &Path, size: Option<u64>) -> Result<(u64, u64), RegistryError> {
        self.entries.get(name).copied().filter(|(_, held)| size.is_none_or(|size| size == *held)).ok_or_else(|| self.incomplete())
    }

    async fn read(&self, name: &Path, size: Option<u64>) -> Result<Vec<u8>, RegistryError> {
        let (offset, length) = self.locate(name, size)?;
        let archive = Arc::clone(&self.archive);
        let read = task::spawn_blocking(move || {
            let mut bytes = vec![0; usize::try_from(length).map_err(io::Error::other)?];
            archive.read_exact_at(&mut bytes, offset).map(|()| bytes)
        });
        Ok(read.await.map_err(io::Error::from)??)
    }

    async fn described(&self, descriptor: &Descriptor) -> Result<Vec<u8>, RegistryError> {
        match embedded(descriptor)? {
            Some(bytes) => Ok(bytes),
            None => self.read(&blob(descriptor.digest()), Some(descriptor.size())).await,
        }
    }
}

impl Manifests for Blobs {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<Manifest, RegistryError> {
        let manifest = decode::<Manifest>(descriptor.digest().as_ref(), &self.described(descriptor).await?)?;
        if let Manifest::Image(image) = &manifest {
            let stored = image.layers().iter().filter(|layer| layer.urls().as_ref().is_none_or(Vec::is_empty));
            core::iter::once(image.config()).chain(stored).filter(|part| part.data().is_none()).try_for_each(|part| self.locate(&blob(part.digest()), Some(part.size())).map(drop))?;
        }
        Ok(manifest)
    }

    async fn configuration(&self, descriptor: &Descriptor) -> Result<Vec<u8>, RegistryError> { self.described(descriptor).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn blob(digest: &Digest) -> PathBuf { Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest()) }

struct Publication<'client> {
    layout: &'client Layout,
    client: &'client oci_client::Client,
    reference: &'client Reference,
    auth: &'client RegistryAuth,
    manifests: HashSet<Digest>,
    blobs: HashSet<Digest>,
}

impl Publication<'_> {
    async fn manifest(&mut self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        if !self.manifests.insert(id.clone()) {
            return Ok(());
        }
        let target = self.by_digest(id);
        match self.client.fetch_manifest_digest(&target, self.auth).await.map_err(|source| RegistryError::request(&target, source)) {
            Ok(_) => return Ok(()),
            Err(error) if error.is_missing() => (),
            Err(error) => return Err(error),
        }
        let bytes = self.layout.blobs.described(descriptor).await?;
        match decode::<Manifest>(id.as_ref(), &bytes)? {
            Manifest::Image(image) =>
                for part in core::iter::once(image.config()).chain(image.layers()) {
                    self.blob(part).await?;
                },
            Manifest::Index(index) =>
                for entry in index.manifests {
                    Box::pin(self.manifest(&entry.descriptor)).await?;
                },
        }
        let found = self.put(&target, descriptor.media_type(), bytes).await?;
        (id == &found).then_some(()).ok_or_else(|| RegistryError::Content { expected: id.clone(), found })
    }

    async fn blob(&mut self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let failed = |source| RegistryError::request(self.reference, source);
        if !self.blobs.insert(id.clone()) || self.client.blob_exists(self.reference, id.as_ref()).await.map_err(failed)? {
            return Ok(());
        }
        let name = blob(id);
        match embedded(descriptor)? {
            Some(bytes) => self.client.push_blob(self.reference, bytes, id.as_ref()).await.map(drop).map_err(failed),
            None if !self.layout.blobs.entries.contains_key(&name) && descriptor.urls().as_ref().is_some_and(|urls| !urls.is_empty()) => Ok(()),
            None => {
                let (offset, size) = self.layout.blobs.locate(&name, Some(descriptor.size()))?;
                let mut file = tokio::fs::File::from_std(self.layout.archive()?);
                file.seek(SeekFrom::Start(offset)).await?;
                let data = stream::try_unfold(BufReader::new(file.take(size)), async |mut input| {
                    let bytes = input.fill_buf().await?.to_vec();
                    input.consume(bytes.len());
                    Ok((!bytes.is_empty()).then(|| (bytes.into(), input)))
                });
                self.client.push_blob_stream(self.reference, data, id.as_ref(), Some(size)).await.map(drop).map_err(failed)
            }
        }
    }

    fn by_digest(&self, digest: &Digest) -> Reference {
        let digest = digest.to_string();
        Reference::with_tag_and_digest(self.reference.registry().to_owned(), self.reference.repository().to_owned(), digest.clone(), digest)
    }

    async fn put(&self, reference: &Reference, media_type: &MediaType, bytes: Vec<u8>) -> Result<Digest, RegistryError> {
        let content = media_type.as_ref().parse().map_err(io::Error::other)?;
        let accepted = self.client.push_manifest_raw(reference, bytes, content).await.map_err(|source| RegistryError::request(reference, source))?;
        digest(&reference.whole(), &accepted.digest)
    }
}
