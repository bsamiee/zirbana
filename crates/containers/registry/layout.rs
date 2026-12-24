use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, MediaType, Platform};
use tempfile::NamedTempFile;
use tokio::task;

use crate::errors::{RegistryError, digest};
use crate::index::{Index, Manifest, Manifests, Variant, decode, embedded, variants};
use crate::platforms;

// --- [VALUES] --------------------------------------------------------------------------

const COPY_STEP: u64 = 4 * 1024 * 1024;
const METADATA_CONCURRENCY: usize = 8;
const BLOB_CONCURRENCY: usize = 4;
const BLOB_CHUNK: u64 = 512 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Layout {
    file: NamedTempFile,
    blobs: Blobs,
    variants: NEVec<Variant>,
}

impl Layout {
    pub async fn open(path: &Path, staging: Option<&Path>) -> Result<Self, RegistryError> {
        let (path, staging) = (path.to_owned(), staging.map(Path::to_owned));
        let cancel = Cancel::default();
        let cancelled = Arc::clone(&cancel.0);
        let (file, blobs) = task::spawn_blocking(move || {
            let mut source = fs_err::File::open(&path)?.into_file();
            let mut file = staging.as_deref().map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
            copy_cancellable(&mut source, file.as_file_mut(), &cancelled)?;
            let blobs = Blobs::list(file.reopen()?, Some(path))?;
            Ok::<_, RegistryError>((file, blobs))
        })
        .await
        .map_err(io::Error::from)??;
        drop(cancel);
        Self::from_blobs(file, blobs).await
    }

    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> {
        let opened = archive.reopen()?;
        let blobs = task::spawn_blocking(move || Blobs::list(opened, None)).await.map_err(io::Error::from)??;
        Self::from_blobs(archive, blobs).await
    }

    pub async fn save(&self, path: &Path) -> Result<(), RegistryError> {
        let (destination, mut source) = (path.to_owned(), self.archive()?);
        let cancel = Cancel::default();
        let cancelled = Arc::clone(&cancel.0);
        let staged = task::spawn_blocking(move || {
            let folder = destination.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
            let mut staged = NamedTempFile::new_in(folder)?;
            copy_cancellable(&mut source, staged.as_file_mut(), &cancelled)?;
            staged.as_file().sync_all()?;
            Ok::<_, io::Error>(staged)
        })
        .await
        .map_err(io::Error::from)??;
        drop(cancel);
        staged.persist_noclobber(path).map(drop).map_err(|error| error.error.into())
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

    async fn from_blobs(file: NamedTempFile, blobs: Blobs) -> Result<Self, RegistryError> {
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
        let publishing = Publication { layout: self, client, reference, auth };
        let Plan { blobs, layers } = publishing.plan(index.manifests).await?;
        stream::iter(blobs.values()).map(|descriptor| publishing.blob(descriptor)).buffer_unordered(BLOB_CONCURRENCY).try_collect::<()>().await?;
        for layer in layers {
            stream::iter(layer).map(|manifest| publishing.put_verified(manifest)).buffer_unordered(METADATA_CONCURRENCY).try_collect::<()>().await?;
        }
        let target = match (reference.tag(), reference.digest()) {
            (Some(tag), Some(_)) => Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned()),
            (None, Some(_)) => publishing.by_digest(&root),
            _ => reference.clone(),
        };
        publishing.put(&target, index.media_type.as_ref().unwrap_or(&MediaType::ImageIndex), bytes).await
    }
}

#[derive(Default)]
struct Cancel(Arc<AtomicBool>);

impl Drop for Cancel {
    fn drop(&mut self) { self.0.store(true, Ordering::Release); }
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

    fn has_local(&self, descriptor: &Descriptor) -> bool { descriptor.data().is_some() || self.entries.contains_key(&blob(descriptor.digest())) }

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
        let read = task::spawn_blocking(move || read_exact_slice(&archive, offset, length));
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

struct PendingManifest {
    id: Digest,
    media_type: MediaType,
    bytes: Vec<u8>,
}

struct PendingIndex {
    manifest: PendingManifest,
    children: Vec<Digest>,
}

struct Plan {
    blobs: HashMap<Digest, Descriptor>,
    layers: Vec<Vec<PendingManifest>>,
}

struct Publication<'client> {
    layout: &'client Layout,
    client: &'client oci_client::Client,
    reference: &'client Reference,
    auth: &'client RegistryAuth,
}

impl Publication<'_> {
    async fn plan(&self, roots: Vec<crate::index::Indexed>) -> Result<Plan, RegistryError> {
        let mut seen = HashSet::new();
        let mut frontier = roots.into_iter().filter_map(|entry| seen.insert(entry.descriptor.digest().clone()).then_some(entry.descriptor)).collect::<Vec<_>>();
        let mut blobs = HashMap::new();
        let mut images = Vec::new();
        let mut indexes = Vec::new();
        let mut pending_indexes = HashSet::new();
        while !frontier.is_empty() {
            let inspected = stream::iter(core::mem::take(&mut frontier)).map(|descriptor| self.inspect_missing(descriptor)).buffer_unordered(METADATA_CONCURRENCY).try_collect::<Vec<_>>().await?;
            for (descriptor, bytes, manifest) in inspected.into_iter().flatten() {
                let id = descriptor.digest().clone();
                let pending = PendingManifest { id: id.clone(), media_type: descriptor.media_type().clone(), bytes };
                match manifest {
                    Manifest::Image(image) => {
                        for part in core::iter::once(image.config()).chain(image.layers()) {
                            blobs
                                .entry(part.digest().clone())
                                .and_modify(|stored| {
                                    if !self.layout.blobs.has_local(stored) && self.layout.blobs.has_local(part) {
                                        *stored = part.clone();
                                    }
                                })
                                .or_insert_with(|| part.clone());
                        }
                        images.push(pending);
                    }
                    Manifest::Index(child_index) => {
                        let mut children = Vec::with_capacity(child_index.manifests.len());
                        for entry in child_index.manifests {
                            let child = entry.descriptor.digest().clone();
                            children.push(child.clone());
                            if seen.insert(child) {
                                frontier.push(entry.descriptor);
                            }
                        }
                        pending_indexes.insert(id);
                        indexes.push(PendingIndex { manifest: pending, children });
                    }
                }
            }
        }
        let mut layers = vec![images];
        let mut remaining = indexes;
        while !remaining.is_empty() {
            let (ready, deferred): (Vec<_>, Vec<_>) = remaining.into_iter().partition(|entry| entry.children.iter().all(|child| !pending_indexes.contains(child)));
            if ready.is_empty() {
                return Err(self.layout.blobs.incomplete());
            }
            let layer = ready
                .into_iter()
                .map(|entry| {
                    pending_indexes.remove(&entry.manifest.id);
                    entry.manifest
                })
                .collect();
            layers.push(layer);
            remaining = deferred;
        }
        Ok(Plan { blobs, layers })
    }

    async fn inspect_missing(&self, descriptor: Descriptor) -> Result<Option<(Descriptor, Vec<u8>, Manifest)>, RegistryError> {
        let id = descriptor.digest();
        let target = self.by_digest(id);
        match self.client.fetch_manifest_digest(&target, self.auth).await.map_err(|source| RegistryError::request(&target, source)) {
            Ok(_) => return Ok(None),
            Err(error) if error.is_missing() => (),
            Err(error) => return Err(error),
        }
        let bytes = self.layout.blobs.described(&descriptor).await?;
        let manifest = decode::<Manifest>(id.as_ref(), &bytes)?;
        Ok(Some((descriptor, bytes, manifest)))
    }

    async fn blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let failed = |source| RegistryError::request(self.reference, source);
        if self.client.blob_exists(self.reference, id.as_ref()).await.map_err(failed)? {
            return Ok(());
        }
        let name = blob(id);
        match embedded(descriptor)? {
            Some(bytes) => self.client.push_blob(self.reference, bytes, id.as_ref()).await.map(drop).map_err(failed),
            None if !self.layout.blobs.entries.contains_key(&name) && descriptor.urls().as_ref().is_some_and(|urls| !urls.is_empty()) => Ok(()),
            None => {
                let (offset, size) = self.layout.blobs.locate(&name, Some(descriptor.size()))?;
                let data = stream::try_unfold((Arc::clone(&self.layout.blobs.archive), offset, size), async |(archive, position, remaining)| {
                    if remaining == 0 {
                        return Ok(None);
                    }
                    let count = remaining.min(BLOB_CHUNK);
                    let file = Arc::clone(&archive);
                    let bytes = task::spawn_blocking(move || read_exact_slice(&file, position, count)).await.map_err(io::Error::from)??;
                    Ok(Some((bytes.into(), (archive, position + count, remaining - count))))
                });
                self.client.push_blob_stream(self.reference, data, id.as_ref(), Some(size)).await.map(drop).map_err(failed)
            }
        }
    }

    async fn put_verified(&self, PendingManifest { id, media_type, bytes }: PendingManifest) -> Result<(), RegistryError> {
        let found = self.put(&self.by_digest(&id), &media_type, bytes).await?;
        (id == found).then_some(()).ok_or(RegistryError::Content { expected: id, found })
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn blob(digest: &Digest) -> PathBuf { Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest()) }

fn copy_cancellable(source: &mut File, destination: &mut File, cancelled: &AtomicBool) -> io::Result<()> {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        if io::copy(&mut source.by_ref().take(COPY_STEP), destination)? == 0 {
            return (!cancelled.load(Ordering::Acquire)).then_some(()).ok_or_else(|| io::Error::from(io::ErrorKind::Interrupted));
        }
    }
}

fn read_exact_slice(file: &File, offset: u64, length: u64) -> io::Result<Vec<u8>> {
    let length = usize::try_from(length).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(io::Error::other)?;
    bytes.resize(length, 0);
    file.read_exact_at(&mut bytes, offset).map(|()| bytes)
}
