use core::future::ready;
use core::num::NonZero;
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
use nonempty_collections::NEVec;
use oci_spec::image::{Config, Descriptor, Digest, ImageConfiguration, ImageIndexBuilder, ImageManifestBuilder, MediaType, OciLayoutBuilder, Platform, RootFs, SCHEMA_VERSION, Sha256Digest};
use serde::Serialize;
use tar::{Archive, Builder, Header, HeaderMode};
use tempfile::NamedTempFile;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::task;

use crate::errors::RegistryError;
use crate::index::{Chunks, Content, Index, Manifest, Root, Variant, decode, embedded, variants};
use crate::platforms;

// --- [VALUES] --------------------------------------------------------------------------

const INDEX: &str = "index.json";
const CHUNK: usize = 512 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Files = Archive<Box<dyn Read + Send>>;

pub type Layer<'layer> = Builder<&'layer mut dyn Write>;

#[derive(Debug)]
pub struct Layout {
    file: NamedTempFile,
    blobs: Arc<Blobs>,
    digest: Digest,
    names: Vec<String>,
    variants: NEVec<Variant>,
}

impl Layout {
    pub async fn open(path: &Path, staging: Option<&Path>) -> Result<Self, RegistryError> {
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        transcribe(fs_err::File::open(path)?.into_file(), file.reopen()?).await?;
        let (opened, path) = (file.reopen()?, path.to_owned());
        let blobs = task::spawn_blocking(move || Blobs::list(opened, Some(path))).await.map_err(io::Error::from)??;
        Self::from_blobs(file, blobs).await
    }

    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> {
        let opened = archive.reopen()?;
        let blobs = task::spawn_blocking(move || Blobs::list(opened, None)).await.map_err(io::Error::from)??;
        Self::from_blobs(archive, blobs).await
    }

    pub async fn save(&self, path: &Path) -> Result<(), RegistryError> {
        let folder = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let staged = NamedTempFile::new_in(folder)?;
        transcribe(self.archive()?, staged.reopen()?).await?;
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

    pub async fn pack<F>(images: impl IntoIterator<Item = (Platform, Config, F)>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        let images = images.into_iter().collect::<Vec<_>>();
        let packed = task::spawn_blocking(move || {
            let mut archive = Builder::new(NamedTempFile::new()?);
            let manifests = images.into_iter().map(|(platform, config, write)| image(&mut archive, platform, config, write)).collect::<Result<Vec<_>, RegistryError>>()?;
            let index = ImageIndexBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageIndex).manifests(manifests).build().map_err(io::Error::other)?;
            let layout = OciLayoutBuilder::default().image_layout_version("1.0.0").build().map_err(io::Error::other)?;
            append(&mut archive, Path::new("oci-layout"), &serde_json::to_vec(&layout).map_err(io::Error::from)?)?;
            append(&mut archive, Path::new(INDEX), &serde_json::to_vec(&index).map_err(io::Error::from)?)?;
            Ok::<_, RegistryError>(archive.into_inner()?)
        });
        Self::read(packed.await.map_err(io::Error::from)??).await
    }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.digest }

    #[must_use]
    pub fn names(&self) -> &[String] { &self.names }

    pub(crate) const fn content(&self) -> &Arc<Blobs> { &self.blobs }

    pub(crate) async fn root(&self) -> Result<Root, RegistryError> { self.blobs.root().await.map(|(root, _)| root) }

    async fn from_blobs(file: NamedTempFile, blobs: Blobs) -> Result<Self, RegistryError> {
        let (Root { digest, manifest, .. }, names) = blobs.root().await?;
        let found = variants(&blobs, (manifest, digest.clone()), None, NonZero::<usize>::MIN).await?;
        let variants = NEVec::try_from_vec(found).ok_or_else(|| blobs.incomplete())?;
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
        let entries = Archive::new(&mut archive)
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

    async fn root(&self) -> Result<(Root, Vec<String>), RegistryError> {
        const NAME: &str = "io.containerd.image.name";
        let listed = self.read(Path::new(INDEX), None).await?;
        let index = decode::<Index>(INDEX, &listed)?;
        let named = index.manifests.iter().filter_map(|entry| entry.descriptor.annotations().as_ref()?.get(NAME).filter(|name| !name.contains('@')).cloned()).collect();
        let root = match index.manifests.iter().map(|entry| &entry.descriptor).unique_by(|descriptor| descriptor.digest()).exactly_one() {
            Ok(only) => self.manifest(only).await.map(|(bytes, manifest)| Root { digest: only.digest().clone(), bytes, manifest })?,
            Err(_) => Root { digest: sha256(Hash::hash(&listed)), bytes: listed.into(), manifest: Manifest::Index(index) },
        };
        Ok((root, named))
    }

    fn locate(&self, name: &Path, size: Option<u64>) -> Result<(u64, u64), RegistryError> {
        self.entries.get(name).copied().filter(|(_, held)| size.is_none_or(|size| size == *held)).ok_or_else(|| self.incomplete())
    }

    async fn read(&self, name: &Path, size: Option<u64>) -> Result<Vec<u8>, RegistryError> {
        let (offset, length) = self.locate(name, size)?;
        let archive = Arc::clone(&self.archive);
        let read = task::spawn_blocking(move || slice(&archive, offset, length));
        Ok(read.await.map_err(io::Error::from)??)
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

    pub(crate) async fn stored(&self, id: &Digest, size: Option<u64>) -> Result<(Bytes, Manifest), RegistryError> {
        let bytes = self.read(&blob(id), size).await?;
        let manifest = decode(id.as_ref(), &bytes)?;
        Ok((bytes.into(), manifest))
    }
}

impl Content for Blobs {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<(Bytes, Manifest), RegistryError> {
        let (bytes, manifest) = match embedded(descriptor)? {
            Some(bytes) => (bytes.clone().into(), decode(descriptor.digest().as_ref(), &bytes)?),
            None => self.stored(descriptor.digest(), Some(descriptor.size())).await?,
        };
        if let Manifest::Image(image) = &manifest {
            let stored = image.layers().iter().filter(|layer| layer.urls().as_ref().is_none_or(Vec::is_empty));
            core::iter::once(image.config()).chain(stored).filter(|part| part.data().is_none()).try_for_each(|part| self.locate(&blob(part.digest()), Some(part.size())).map(drop))?;
        }
        Ok((bytes, manifest))
    }

    fn blob(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send {
        ready(embedded(descriptor).map_err(RegistryError::from).and_then(|held| match held {
            Some(bytes) => Ok(stream::once(ready(Ok(bytes.into()))).boxed()),
            None => self.chunks(descriptor.digest(), Some(descriptor.size())).map(|(chunks, _)| chunks),
        }))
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

// --- [PACKING]

fn image(archive: &mut Builder<NamedTempFile>, platform: Platform, config: Config, write: impl FnOnce(&mut Layer<'_>) -> io::Result<()>) -> Result<Descriptor, RegistryError> {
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
    let mut root = RootFs::default();
    root.set_diff_ids(vec![sha256(unpacked.finalize()).to_string()]);
    let mut configuration = ImageConfiguration::default();
    configuration.set_architecture(platform.architecture().clone()).set_os(platform.os().clone()).set_variant(platform.variant().clone()).set_config(Some(config)).set_rootfs(root);
    let configuration = document(archive, MediaType::ImageConfig, &configuration)?;
    let manifest = ImageManifestBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageManifest).config(configuration).layers(vec![packed]).build().map_err(io::Error::other)?;
    let mut manifest = document(archive, MediaType::ImageManifest, &manifest)?;
    manifest.set_platform(Some(platform));
    Ok(manifest)
}

fn document(archive: &mut Builder<NamedTempFile>, media_type: MediaType, value: &impl Serialize) -> Result<Descriptor, RegistryError> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::from)?;
    let descriptor = Descriptor::new(media_type, u64::try_from(bytes.len()).map_err(io::Error::other)?, sha256(Hash::hash(&bytes)));
    append(archive, &blob(descriptor.digest()), &bytes)?;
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

// --- [ARCHIVES]

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
fn sha256(hash: [u8; 32]) -> Digest { hex::encode(hash).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }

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
