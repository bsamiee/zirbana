use core::future::ready;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::{fs::File, sync::Arc};

use bytes::Bytes;
use digest_io::HashWriter;
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, Digest, ImageConfiguration, ImageManifestBuilder, MediaType, Platform, RootFs, SCHEMA_VERSION, Sha256Digest};
use sha2::{Sha256, digest::Update};
use tar::{Archive, Builder, Header, HeaderMode};
use tempfile::{NamedTempFile, TempPath};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter, copy_buf};
use tokio::task;
use tokio_util::io::ReaderStream;

use crate::content::{BlobStream, Content, all};
use crate::errors::RegistryError;
use crate::manifest::{Document, Manifest, Variant, encoded, sha256};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "server")]
mod server;

// --- [VALUES] --------------------------------------------------------------------------

const INDEX: &str = "index.json";

const BLOBS: &str = "blobs/sha256";

const NAME: &str = "io.containerd.image.name";

const TRANSFER_BUFFER: usize = 512 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Files = Archive<Box<dyn Read + Send>>;

pub type Layer<'layer> = Builder<&'layer mut dyn Write>;

#[derive(Debug, Clone)]
pub struct Layout {
    pub(crate) root: Document,
    blobs: HashMap<Digest, Blob>,
    referrers: HashMap<Digest, Vec<Descriptor>>,
    names: Vec<String>,
    variants: Vec<Variant>,
}

impl Layout {
    pub async fn read(archive: impl AsyncRead + Send + Unpin) -> Result<Self, RegistryError> {
        const SUBJECT: &str = "io.containerd.manifest.subject";
        let spool = task::spawn_blocking(NamedTempFile::new).await.map_err(io::Error::from)??;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, tokio::fs::File::from_std(spool.reopen()?));
        copy_buf(&mut BufReader::with_capacity(TRANSFER_BUFFER, archive), &mut output).await?;
        output.flush().await?;
        let mut members = task::spawn_blocking(move || members(spool.into_temp_path())).await.map_err(io::Error::from)??;
        let index = members.remove(Path::new(INDEX)).ok_or_else(|| missing(INDEX))?.open().await?.map_ok(Vec::<u8>::from).try_concat().await?;
        let root = Document::decode(sha256(&index), index.into())?;
        let digest = |path: &Path| Some(Digest::from(path.strip_prefix(BLOBS).ok()?.to_str()?.parse::<Sha256Digest>().ok()?));
        let blobs = members.into_iter().filter_map(|(path, blob)| Some((digest(&path)?, blob))).collect::<HashMap<_, _>>();

        let annotation = |entry: &Descriptor, name: &str| entry.annotations().as_ref()?.get(name).cloned();
        let entries = root.manifest.children();
        let names = entries.iter().filter_map(|entry| annotation(entry, NAME)).filter(|name| !name.contains('@')).collect();
        let (images, artifacts): (Vec<_>, Vec<_>) = entries.iter().partition_map(|entry| match annotation(entry, SUBJECT) {
            None => Either::Left(entry.digest()),
            Some(subject) => Either::Right((subject, entry.clone())),
        });
        let image = images.into_iter().unique().exactly_one().ok().cloned();
        let referrers = artifacts.into_iter().filter(|(_, artifact)| blobs.contains_key(artifact.digest())).filter_map(|(subject, artifact)| Some((subject.parse().ok()?, artifact))).into_group_map();
        let layout = Self { root, blobs, referrers, names, variants: Vec::new() };
        let root = match image {
            Some(image) => layout.manifest(&image).await?,
            None => layout.root.clone(),
        };
        let variants = layout.variants(&root).await?;
        Ok(Self { root, variants, ..layout })
    }

    pub async fn pack<F>(images: impl IntoIterator<Item = (Platform, Config, F)>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        let packing = images.into_iter().map(async |(platform, config, write)| {
            let layer = pack_layer(write).await?;
            let mut configuration = ImageConfiguration::default();
            let mut root = RootFs::default();
            root.set_diff_ids(vec![layer.unpacked.to_string()]);
            configuration
                .set_architecture(platform.architecture().clone())
                .set_os(platform.os().clone())
                .set_variant(platform.variant().clone())
                .set_os_version(platform.os_version().clone())
                .set_os_features(platform.os_features().clone())
                .set_config(Some(config))
                .set_rootfs(root);
            Self::new(MediaType::ImageConfig, serde_jcs::to_vec(&configuration).map_err(io::Error::from)?, vec![layer], Some(platform))
        });
        match <[_; 1]>::try_from(all(packing).await?) {
            Ok([layout]) => Ok(layout),
            Err(layouts) => Self::join(layouts, None),
        }
    }

    pub async fn artifact<F>(media_type: MediaType, configuration: Vec<u8>, layers: impl IntoIterator<Item = F>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        Self::new(media_type, configuration, all(layers.into_iter().map(pack_layer)).await?, None)
    }

    fn new(media_type: MediaType, configuration: Vec<u8>, layers: Vec<PackedLayer>, platform: Option<Platform>) -> Result<Self, RegistryError> {
        let config = Descriptor::new(media_type, u64::try_from(configuration.len()).map_err(io::Error::other)?, sha256(&configuration));
        let descriptors = layers.iter().map(|layer| layer.descriptor.clone()).collect::<Vec<_>>();
        let blobs = layers.into_iter().map(|layer| (layer.descriptor.digest().clone(), layer.content)).chain([(config.digest().clone(), Blob::Memory(configuration.into()))]).collect();
        let manifest = ImageManifestBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageManifest).config(config).layers(descriptors).build().map_err(io::Error::other)?;
        let root = Document::encode(Manifest::Image(Box::new(manifest)))?;
        let variants = platform.map(|platform| Variant { platform, manifest: root.digest.clone() }).into_iter().collect();
        Ok(Self { root, blobs, referrers: HashMap::new(), names: Vec::new(), variants })
    }

    pub fn join(layouts: Vec<Self>, name: Option<&Reference>) -> Result<Self, RegistryError> {
        let (root, variants) = Document::join(layouts.iter().map(|layout| (&layout.root, layout.variants.as_slice())), BTreeMap::new())?;
        let (variants, names) = (variants.into_iter().cloned().collect(), name.map(Reference::whole).into_iter().collect());
        let blobs = layouts.iter().flat_map(Self::contents).map(|(id, blob)| (id.clone(), blob)).collect();
        Ok(Self { root, blobs, referrers: layouts.into_iter().flat_map(|layout| layout.referrers).collect(), names, variants })
    }

    pub fn annotated(self, annotations: BTreeMap<String, String>) -> Result<Self, RegistryError> {
        let former = self.root.digest.clone();
        let root = self.root.annotated(annotations)?;
        let current = |variant: Variant| if variant.manifest == former { Variant { manifest: root.digest.clone(), ..variant } } else { variant };
        let variants = self.variants.into_iter().map(current).collect();
        Ok(Self { root, variants, ..self })
    }

    pub fn archive(&self) -> Result<impl Stream<Item = Result<Bytes, RegistryError>> + Send + use<>, RegistryError> {
        let entries = self.names.iter().map(Some).pad_using(1, |_| None).map(|name| {
            let mut entry = self.root.descriptor();
            entry.set_annotations(name.map(|name| HashMap::from([(NAME.to_owned(), name.clone())])));
            entry
        });
        let documents = [("oci-layout", Bytes::from_static(br#"{"imageLayoutVersion":"1.0.0"}"#)), (INDEX, Document::index(entries.collect(), BTreeMap::new())?.bytes)];
        let documents = documents.map(|(path, bytes)| (path.to_owned(), sha256(&bytes), Blob::Memory(bytes)));
        let members = self.contents().map(|(id, blob)| (format!("{BLOBS}/{}", id.digest()), id.clone(), blob)).chain(documents).collect::<Vec<_>>();
        Ok(stream::iter(members).then(|(path, id, blob)| member(path, id, blob)).try_flatten().chain(stream::iter([Ok(Bytes::from_static(&[0; 1024]))])))
    }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.root.digest }

    #[must_use]
    pub fn names(&self) -> &[String] { &self.names }

    pub fn variant(&self, machine: &Platform) -> Result<&Variant, RegistryError> { Variant::best(&self.variants, machine) }

    fn contents(&self) -> impl Iterator<Item = (&Digest, Blob)> {
        let blobs = self.blobs.iter().filter(|(id, _)| **id != self.root.digest).map(|(id, blob)| (id, blob.clone()));
        blobs.chain([(&self.root.digest, Blob::Memory(self.root.bytes.clone()))])
    }

    fn get(&self, id: &Digest) -> Result<Blob, RegistryError> {
        let root = || (*id == self.root.digest).then(|| Blob::Memory(self.root.bytes.clone()));
        self.blobs.get(id).cloned().or_else(root).ok_or_else(|| missing(id.as_ref()))
    }
}

impl Content for Layout {
    async fn manifest(&self, id: &Digest) -> Result<Document, RegistryError> { Document::decode(id.clone(), self.bytes(id).await?) }

    fn referrers(&self, subject: &Digest) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send { ready(Ok(self.referrers.get(subject).cloned().unwrap_or_default())) }

    async fn blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> { Ok(verified(self.get(id)?.open().await?, id.clone()).boxed()) }
}

#[derive(Debug, Clone)]
enum Blob {
    Memory(Bytes),
    File { archive: Arc<TempPath>, offset: u64, size: u64 },
}

impl Blob {
    fn size(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len().try_into().unwrap_or(u64::MAX),
            Self::File { size, .. } => *size,
        }
    }

    async fn open(&self) -> Result<BlobStream, RegistryError> {
        match self {
            Self::Memory(bytes) => Ok(stream::iter([Ok(bytes.clone())]).boxed()),
            Self::File { archive, offset, size } => {
                let mut file = fs_err::tokio::File::open(archive.to_path_buf()).await?;
                file.seek(SeekFrom::Start(*offset)).await?;
                Ok(ReaderStream::with_capacity(file.take(*size), TRANSFER_BUFFER).map_err(RegistryError::from).boxed())
            }
        }
    }
}

struct PackedLayer {
    descriptor: Descriptor,
    unpacked: Digest,
    content: Blob,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(entry: &str) -> RegistryError { RegistryError::Layout { entry: entry.to_owned() } }

// --- [ARCHIVE]

fn members(archive: TempPath) -> io::Result<HashMap<PathBuf, Blob>> {
    let archive = Arc::new(archive);
    let mut members = Archive::new(fs_err::File::open(archive.to_path_buf())?);
    let files = members.entries_with_seek()?.map(|entry| {
        let entry = entry?;
        let path = entry.path()?;
        Ok((path.strip_prefix(".").unwrap_or(&path).to_owned(), Blob::File { archive: Arc::clone(&archive), offset: entry.raw_file_position(), size: entry.size() }))
    });
    files.collect()
}

async fn member(path: String, id: Digest, blob: Blob) -> Result<impl Stream<Item = Result<Bytes, RegistryError>> + Send, RegistryError> {
    let (mut header, size) = (Header::new_gnu(), blob.size());
    header.set_path(path)?;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_cksum();
    let padding = vec![0; usize::try_from(size.next_multiple_of(512) - size).map_err(io::Error::other)?];
    let [header, padding] = [Bytes::copy_from_slice(header.as_bytes()), padding.into()].map(|bytes| stream::iter([Ok(bytes)]));
    Ok(header.chain(verified(blob.open().await?, id)).chain(padding))
}

fn verified(chunks: BlobStream, id: Digest) -> impl Stream<Item = Result<Bytes, RegistryError>> + Send {
    stream::try_unfold((chunks, Sha256::default(), id), async |(mut rest, hash, expected)| match rest.try_next().await? {
        Some(bytes) => {
            let hash = hash.chain(&bytes);
            Ok(Some((bytes, (rest, hash, expected))))
        }
        None => match encoded(hash) {
            found if found == expected => Ok(None),
            found => Err(RegistryError::Content { expected, found }),
        },
    })
}

// --- [LAYERS]

async fn pack_layer(write: impl FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static) -> Result<PackedLayer, RegistryError> {
    let packing = task::spawn_blocking(move || {
        let mut content = HashWriter::<Sha256, _>::new(GzEncoder::new(HashWriter::<Sha256, _>::new(NamedTempFile::new()?), Compression::default()));
        let mut files = Builder::new(&mut content as &mut dyn Write);
        files.mode(HeaderMode::Deterministic);
        write(&mut files)?;
        files.into_inner()?;
        let (unpacked, encoder) = content.into_parts();
        let (hash, mut compressed) = encoder.finish()?.into_parts();
        let size = compressed.stream_position()?;
        let content = Blob::File { archive: Arc::new(compressed.into_temp_path()), offset: 0, size };
        Ok(PackedLayer { descriptor: Descriptor::new(MediaType::ImageLayerGzip, size, encoded(hash)), unpacked: encoded(unpacked), content })
    });
    packing.await.map_err(io::Error::from)?
}

pub(crate) fn files(media_type: &MediaType, mut layer: File) -> io::Result<Files> {
    layer.rewind()?;
    match media_type.as_ref().rsplit(['.', '+']).next() {
        Some("gzip") => Ok(Archive::new(Box::new(MultiGzDecoder::new(layer)))),
        Some("tar") => Ok(Archive::new(Box::new(layer))),
        _ => Err(io::Error::new(ErrorKind::Unsupported, format!("cannot unpack a layer of type {media_type}"))),
    }
}
