use core::future::ready;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use oci_spec::image::{Config, Descriptor, Digest, ImageConfiguration, ImageIndex, ImageIndexBuilder, ImageManifestBuilder, MediaType, Platform, RootFs, SCHEMA_VERSION};
use serde::Serialize;
use tar::{Archive, Builder, Header, HeaderMode};
use tempfile::NamedTempFile;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::task;

use crate::errors::RegistryError;
use crate::index::{Chunks, Content, Document, Manifest, Variant, decode, select, sha256, variants};

// --- [VALUES] --------------------------------------------------------------------------

const INDEX: &str = "index.json";
const CHUNK: usize = 512 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Files = Archive<Box<dyn Read + Send>>;

pub type Layer<'layer> = Builder<&'layer mut dyn Write>;

#[derive(Debug)]
pub enum Kind {
    Image(Platform, Box<Config>),
    Artifact(MediaType, Vec<u8>),
}

#[derive(Debug)]
pub struct Layout {
    file: NamedTempFile,
    blobs: Arc<Blobs>,
    digest: Digest,
    names: Vec<String>,
    variants: Vec<Variant>,
}

impl Layout {
    pub async fn open(path: &Path, staging: Option<&Path>) -> Result<Self, RegistryError> {
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        transcribe(fs_err::File::open(path)?.into_file(), file.reopen()?).await?;
        Self::list(file, Some(path.to_owned())).await
    }

    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> { Self::list(archive, None).await }

    pub async fn pack<F>(contents: impl IntoIterator<Item = (Kind, F)>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        let contents = contents.into_iter().collect::<Vec<_>>();
        let packed = task::spawn_blocking(move || {
            let mut archive = Builder::new(NamedTempFile::new()?);
            let manifests = contents.into_iter().map(|(kind, write)| package(&mut archive, kind, write)).collect::<Result<Vec<_>, RegistryError>>()?;
            let index = ImageIndexBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageIndex).manifests(manifests).build().map_err(io::Error::other)?;
            append(&mut archive, Path::new("oci-layout"), br#"{"imageLayoutVersion":"1.0.0"}"#)?;
            append(&mut archive, Path::new(INDEX), &serde_json::to_vec(&index).map_err(io::Error::from)?)?;
            Ok::<_, RegistryError>(archive.into_inner()?)
        });
        Self::read(packed.await.map_err(io::Error::from)??).await
    }

    pub async fn save(&self, path: &Path) -> Result<(), RegistryError> {
        let folder = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let staged = NamedTempFile::new_in(folder)?;
        transcribe(self.archive()?, staged.reopen()?).await?;
        staged.persist_noclobber(path).map(drop).map_err(|error| error.error.into())
    }

    pub fn archive(&self) -> io::Result<File> { self.file.reopen() }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.digest }

    #[must_use]
    pub fn names(&self) -> &[String] { &self.names }

    #[must_use]
    pub fn variants(&self) -> &[Variant] { &self.variants }

    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> { select(&self.variants, platform) }

    pub(crate) const fn content(&self) -> &Arc<Blobs> { &self.blobs }

    pub(crate) async fn root(&self) -> Result<Document, RegistryError> { self.blobs.root().await.map(|(root, _)| root) }

    async fn list(file: NamedTempFile, path: Option<PathBuf>) -> Result<Self, RegistryError> {
        let archive = file.reopen()?;
        let blobs = task::spawn_blocking(move || Blobs::list(archive, path)).await.map_err(io::Error::from)??;
        let (root, names) = blobs.root().await?;
        let (digest, variants) = (root.digest.clone(), variants(&blobs, root, None).await?);
        Ok(Self { file, blobs: Arc::new(blobs), digest, names, variants })
    }
}

#[derive(Debug)]
pub(crate) struct Blobs {
    archive: Arc<File>,
    path: Option<PathBuf>,
    entries: HashMap<PathBuf, (u64, u64)>,
}

impl Blobs {
    fn list(mut archive: File, path: Option<PathBuf>) -> Result<Self, RegistryError> {
        let length = archive.metadata()?.len();
        let mut entries = HashMap::new();
        for entry in Archive::new(&mut archive).entries_with_seek()? {
            let entry = entry?;
            if entry.header().entry_type().is_file()
                && let Ok(name) = entry.path()?.normalize_lexically()
            {
                entries.insert(name, (entry.raw_file_position(), entry.size()));
            }
        }
        let complete = entries.values().all(|(offset, size)| offset.checked_add(*size).is_some_and(|end| end <= length));
        complete.then_some(Self { archive: Arc::new(archive), path: path.clone(), entries }).ok_or(RegistryError::Layout { path })
    }

    async fn root(&self) -> Result<(Document, Vec<String>), RegistryError> {
        const NAME: &str = "io.containerd.image.name";
        let listed = self.read(Path::new(INDEX), None).await?;
        let index = decode::<ImageIndex>(INDEX, &listed)?;
        let named = index.manifests().iter().filter_map(|entry| entry.annotations().as_ref()?.get(NAME).filter(|name| !name.contains('@')).cloned()).collect();
        let root = match index.manifests().iter().unique_by(|entry| entry.digest().as_ref()).exactly_one() {
            Ok(only) => self.manifest(only).await?,
            Err(_) => Document { digest: sha256(Hash::hash(&listed)), bytes: listed.into(), manifest: Manifest::Index(Box::new(index)) },
        };
        Ok((root, named))
    }

    fn locate(&self, name: &Path, size: Option<u64>) -> Result<(u64, u64), RegistryError> {
        let held = self.entries.get(name).copied().filter(|(_, held)| size.is_none_or(|size| size == *held));
        held.ok_or_else(|| RegistryError::Layout { path: self.path.clone() })
    }

    async fn read(&self, name: &Path, size: Option<u64>) -> Result<Vec<u8>, RegistryError> {
        let (offset, length) = self.locate(name, size)?;
        let archive = Arc::clone(&self.archive);
        Ok(task::spawn_blocking(move || slice(&archive, offset, length)).await.map_err(io::Error::from)??)
    }

    pub(crate) async fn document(&self, id: &Digest, size: Option<u64>) -> Result<Document, RegistryError> {
        let bytes = self.read(&blob(id), size).await?;
        let found = sha256(Hash::hash(&bytes));
        (found == *id).then_some(()).ok_or_else(|| RegistryError::Content { expected: id.clone(), found })?;
        Document::decode(id.clone(), bytes.into())
    }

    pub(crate) fn chunks(&self, id: &Digest, size: Option<u64>) -> Result<(Chunks, u64), RegistryError> {
        let (offset, length) = self.locate(&blob(id), size)?;
        let chunks = stream::try_unfold((Arc::clone(&self.archive), offset, length), async |(archive, position, remaining)| {
            if remaining == 0 {
                return Ok(None);
            }
            let count = remaining.min(CHUNK as u64);
            let file = Arc::clone(&archive);
            let bytes = task::spawn_blocking(move || slice(&file, position, count)).await.map_err(io::Error::from)??;
            Ok(Some((Bytes::from(bytes), (archive, position + count, remaining - count))))
        });
        Ok((chunks.boxed(), length))
    }
}

impl Content for Blobs {
    async fn stored(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> {
        let document = self.document(descriptor.digest(), Some(descriptor.size())).await?;
        if let Manifest::Image(image) = &document.manifest {
            let local = image.layers().iter().filter(|layer| layer.urls().as_ref().is_none_or(Vec::is_empty));
            core::iter::once(image.config()).chain(local).filter(|part| part.data().is_none()).try_for_each(|part| self.locate(&blob(part.digest()), Some(part.size())).map(drop))?;
        }
        Ok(document)
    }

    fn stream(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send {
        ready(self.chunks(descriptor.digest(), Some(descriptor.size())).map(|(chunks, _)| chunks))
    }
}

struct Digesting<W> {
    inner: W,
    hash: Hash,
    length: u64,
}

impl<W: Write> Digesting<W> {
    fn new(inner: W) -> Self { Self { inner, hash: Hash::new(), length: 0 } }
}

impl<W: Write> Write for Digesting<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hash.update(bytes.get(..written).unwrap_or(bytes));
        self.length += u64::try_from(written).map_err(io::Error::other)?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> { self.inner.flush() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn package(archive: &mut Builder<NamedTempFile>, kind: Kind, write: impl FnOnce(&mut Layer<'_>) -> io::Result<()>) -> Result<Descriptor, RegistryError> {
    let mut content = Digesting::new(GzEncoder::new(Digesting::new(tempfile::tempfile()?), Compression::default()));
    let mut layer = Builder::new(&mut content as &mut dyn Write);
    layer.mode(HeaderMode::Deterministic);
    write(&mut layer)?;
    layer.finish()?;
    drop(layer);
    let Digesting { inner: encoder, hash: unpacked, .. } = content;
    let Digesting { inner: mut compressed, hash, length } = encoder.finish()?;
    let packed = Descriptor::new(MediaType::ImageLayerGzip, length, sha256(hash.finalize()));
    compressed.rewind()?;
    archive.append_data(&mut header(length), blob(packed.digest()), compressed)?;
    let (platform, configuration) = match kind {
        Kind::Artifact(media_type, configuration) => (None, store(archive, media_type, &configuration)?),
        Kind::Image(platform, config) => {
            let (mut root, mut configuration) = (RootFs::default(), ImageConfiguration::default());
            root.set_diff_ids(vec![sha256(unpacked.finalize()).to_string()]);
            configuration.set_architecture(platform.architecture().clone()).set_os(platform.os().clone()).set_variant(platform.variant().clone()).set_config(Some(*config)).set_rootfs(root);
            (Some(platform), store(archive, MediaType::ImageConfig, &json(&configuration)?)?)
        }
    };
    let manifest = ImageManifestBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageManifest).config(configuration).layers(vec![packed]).build().map_err(io::Error::other)?;
    let mut manifest = store(archive, MediaType::ImageManifest, &json(&manifest)?)?;
    manifest.set_platform(platform);
    Ok(manifest)
}

fn json(value: &impl Serialize) -> io::Result<Vec<u8>> { Ok(serde_json::to_vec(value)?) }

fn store(archive: &mut Builder<NamedTempFile>, media_type: MediaType, bytes: &[u8]) -> io::Result<Descriptor> {
    let descriptor = Descriptor::new(media_type, u64::try_from(bytes.len()).map_err(io::Error::other)?, sha256(Hash::hash(bytes)));
    append(archive, &blob(descriptor.digest()), bytes)?;
    Ok(descriptor)
}

fn append(archive: &mut Builder<NamedTempFile>, path: &Path, bytes: &[u8]) -> io::Result<()> { archive.append_data(&mut header(u64::try_from(bytes.len()).map_err(io::Error::other)?), path, bytes) }

fn header(size: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_size(size);
    header.set_mode(0o644);
    header
}

pub(crate) fn files(layers: Vec<(MediaType, File)>) -> io::Result<Files> {
    let contents = layers.into_iter().map(|(media_type, mut layer)| {
        layer.rewind()?;
        match media_type.as_ref().rsplit(['.', '+']).next() {
            Some("gzip") => Ok(Box::new(GzDecoder::new(layer)) as Box<dyn Read + Send>),
            Some("tar") => Ok(Box::new(layer) as Box<dyn Read + Send>),
            _ => Err(io::Error::new(io::ErrorKind::Unsupported, format!("cannot unpack a layer of type {media_type}"))),
        }
    });
    let mut archive = Archive::new(contents.reduce(|chain, next| Ok(Box::new(chain?.chain(next?)) as Box<dyn Read + Send>)).unwrap_or_else(|| Ok(Box::new(io::empty())))?);
    archive.set_ignore_zeros(true);
    Ok(archive)
}

fn blob(digest: &Digest) -> PathBuf { Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest()) }

async fn transcribe(source: File, destination: File) -> io::Result<()> {
    let mut destination = tokio::fs::File::from_std(destination);
    tokio::io::copy_buf(&mut BufReader::with_capacity(CHUNK, tokio::fs::File::from_std(source)), &mut destination).await?;
    destination.flush().await?;
    destination.sync_all().await
}

fn slice(file: &File, offset: u64, length: u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    file.read_exact_at(&mut bytes, offset).map(|()| bytes)
}
