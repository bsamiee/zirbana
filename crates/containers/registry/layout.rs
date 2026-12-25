use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use bytes::Bytes;
use digest_io::HashWriter;
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, Digest, ImageConfiguration, ImageIndex, ImageManifestBuilder, MediaType, Platform, RootFs, SCHEMA_VERSION, Sha256Digest};
use sha2::Sha256;
use sha2::digest::Update;
use tar::{Archive, Builder, Header, HeaderMode};
use tempfile::{NamedTempFile, TempPath};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::task;
use tokio_util::io::ReaderStream;

use crate::errors::RegistryError;
use crate::index::{Chunks, Content, Document, Manifest, Variant, all, decode_document, encoded, join, select, sha256, variants};

// --- [VALUES] --------------------------------------------------------------------------

const INDEX: &str = "index.json";

const NAME: &str = "io.containerd.image.name";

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
    blobs: Arc<Blobs>,
    root: Document,
    names: Vec<String>,
    variants: Vec<Variant>,
}

impl Layout {
    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> {
        const SUBJECT: &str = "io.containerd.manifest.subject";
        let archive = archive.into_temp_path();
        let blobs = task::spawn_blocking(move || Blobs::list(archive)).await.map_err(io::Error::from)??;
        let listed = blobs.locate(INDEX)?.bytes().await?;
        let index = decode_document::<ImageIndex>(INDEX, &listed)?;
        let annotated = |entry: &Descriptor, name| entry.annotations().as_ref()?.get(name).cloned();
        let names = index.manifests().iter().filter_map(|entry| annotated(entry, NAME)).filter(|name| !name.contains('@')).collect();
        let root = match index.manifests().iter().filter(|entry| annotated(entry, SUBJECT).is_none()).unique_by(|entry| entry.digest().as_ref()).exactly_one() {
            Ok(only) => blobs.manifest(only).await?,
            Err(_) => Document { digest: sha256(&listed), bytes: listed, manifest: Manifest::Index(Box::new(index)) },
        };
        let variants = variants(&blobs, &root).await?;
        Ok(Self { blobs: Arc::new(blobs.with(&root)), root, names, variants })
    }

    pub async fn pack<F>(contents: impl IntoIterator<Item = (Kind, F)>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        let packing = contents.into_iter().map(async |(kind, write)| task::spawn_blocking(move || package(kind, write)).await.map_err(io::Error::from)?).collect::<Vec<_>>();
        match <[_; 1]>::try_from(all(packing).await?) {
            Ok([only]) => Ok(only),
            Err(layouts) => Self::join(layouts, None),
        }
    }

    pub fn join(layouts: Vec<Self>, name: Option<&Reference>) -> Result<Self, RegistryError> {
        let root = join(layouts.iter().map(|layout| (layout.root.clone(), layout.variants.clone())))?;
        let blobs = Blobs(layouts.iter().flat_map(|layout| layout.blobs.0.clone()).collect());
        Ok(Self { blobs: Arc::new(blobs.with(&root)), root, names: name.map(Reference::whole).into_iter().collect(), variants: layouts.into_iter().flat_map(|layout| layout.variants).collect() })
    }

    pub fn archive(&self) -> Result<impl Stream<Item = Result<Bytes, RegistryError>> + Send + use<>, RegistryError> {
        let root = self.root.descriptor()?;
        let named = self.names.iter().map(Some).pad_using(1, |_| None).map(|name| {
            let mut entry = root.clone();
            entry.set_annotations(name.map(|name| HashMap::from([(NAME.to_owned(), name.clone())])));
            entry
        });
        let documents = [("oci-layout", Bytes::from_static(br#"{"imageLayoutVersion":"1.0.0"}"#)), (INDEX, Document::index(named.collect())?.bytes)];
        let documents = documents.map(|(path, bytes)| (path.to_owned(), sha256(&bytes), Blob::Memory(bytes)));
        let blobs = self.blobs.0.iter().filter_map(|(name, blob)| Some((format!("blobs/sha256/{name}"), name.parse::<Sha256Digest>().ok()?.into(), blob.clone())));
        let members = blobs.chain(documents).collect::<Vec<_>>();
        Ok(stream::iter(members).then(|(path, digest, blob)| member(path, digest, blob)).try_flatten().chain(stream::iter([Ok(Bytes::from_static(&[0; 1024]))])))
    }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.root.digest }

    #[must_use]
    pub fn names(&self) -> &[String] { &self.names }

    #[must_use]
    pub fn variants(&self) -> &[Variant] { &self.variants }

    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> { select(&self.variants, platform) }

    pub(crate) const fn root(&self) -> &Document { &self.root }

    pub(crate) const fn content(&self) -> &Arc<Blobs> { &self.blobs }
}

#[derive(Debug, Clone)]
pub(crate) enum Blob {
    Memory(Bytes),
    File { archive: Arc<TempPath>, offset: u64, size: u64 },
}

impl Blob {
    pub(crate) fn size(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len().try_into().unwrap_or(u64::MAX),
            Self::File { size, .. } => *size,
        }
    }

    pub(crate) async fn chunks(&self) -> Result<Chunks, RegistryError> {
        match self {
            Self::Memory(bytes) => Ok(stream::iter([Ok(bytes.clone())]).boxed()),
            Self::File { archive, offset, size } => {
                let mut file = fs_err::tokio::File::open(archive.to_path_buf()).await?;
                file.seek(SeekFrom::Start(*offset)).await?;
                Ok(ReaderStream::with_capacity(file.take(*size), 512 * 1024).map_err(RegistryError::from).boxed())
            }
        }
    }

    async fn bytes(&self) -> Result<Bytes, RegistryError> { self.chunks().await?.map_ok(Vec::<u8>::from).try_concat().await.map(Bytes::from) }
}

#[derive(Debug)]
pub(crate) struct Blobs(HashMap<String, Blob>);

impl Blobs {
    fn list(archive: TempPath) -> io::Result<Self> {
        let archive = Arc::new(archive);
        let mut listed = Archive::new(fs_err::File::open(archive.to_path_buf())?);
        let files = listed.entries_with_seek()?.map(|entry| {
            let entry = entry?;
            let name = entry.path()?.file_name().and_then(OsStr::to_str).unwrap_or_default().to_owned();
            Ok((name, Blob::File { archive: Arc::clone(&archive), offset: entry.raw_file_position(), size: entry.size() }))
        });
        files.collect::<io::Result<_>>().map(Self)
    }

    fn with(mut self, document: &Document) -> Self {
        self.0.insert(document.digest.digest().to_owned(), Blob::Memory(document.bytes.clone()));
        self
    }

    pub(crate) fn locate(&self, name: &str) -> Result<&Blob, RegistryError> { self.0.get(name).ok_or_else(|| RegistryError::Layout { entry: name.to_owned() }) }

    pub(crate) async fn document(&self, id: &Digest) -> Result<Document, RegistryError> {
        let bytes = self.locate(id.digest())?.bytes().await?;
        let found = sha256(&bytes);
        if found == *id { Document::decode(found, bytes) } else { Err(RegistryError::Content { expected: id.clone(), found }) }
    }
}

impl Content for Blobs {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> { self.document(descriptor.digest()).await }

    async fn blob(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> { self.locate(descriptor.digest().digest())?.chunks().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVE]

async fn member(path: String, digest: Digest, blob: Blob) -> Result<impl Stream<Item = Result<Bytes, RegistryError>> + Send, RegistryError> {
    let (mut header, size) = (Header::new_gnu(), blob.size());
    header.set_path(path)?;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_cksum();
    let padding = vec![0; usize::try_from(size.next_multiple_of(512) - size).map_err(io::Error::other)?];
    let verified = stream::try_unfold((blob.chunks().await?, Sha256::default(), digest), async |(mut chunks, hash, expected)| match chunks.try_next().await? {
        Some(bytes) => Ok(Some((bytes.clone(), (chunks, hash.chain(&bytes), expected)))),
        None => match encoded(hash) {
            found if found == expected => Ok(None),
            found => Err(RegistryError::Content { expected, found }),
        },
    });
    let [header, padding] = [Bytes::copy_from_slice(header.as_bytes()), padding.into()].map(|bytes| stream::iter([Ok(bytes)]));
    Ok(header.chain(verified).chain(padding))
}

// --- [LAYERS]

fn package(kind: Kind, write: impl FnOnce(&mut Layer<'_>) -> io::Result<()>) -> Result<Layout, RegistryError> {
    let mut content = HashWriter::<Sha256, _>::new(GzEncoder::new(HashWriter::<Sha256, _>::new(NamedTempFile::new()?), Compression::default()));
    let mut files = Builder::new(&mut content as &mut dyn Write);
    files.mode(HeaderMode::Deterministic);
    write(&mut files)?;
    files.finish()?;
    drop(files);
    let (unpacked, encoder) = content.into_parts();
    let (hash, mut compressed) = encoder.finish()?.into_parts();
    let packed = Descriptor::new(MediaType::ImageLayerGzip, compressed.stream_position()?, encoded(hash));
    let (media_type, configuration, platform) = match kind {
        Kind::Artifact(media_type, configuration) => (media_type, configuration, None),
        Kind::Image(platform, config) => {
            let (mut root, mut configuration) = (RootFs::default(), ImageConfiguration::default());
            root.set_diff_ids(vec![encoded(unpacked).to_string()]);
            configuration
                .set_architecture(platform.architecture().clone())
                .set_os(platform.os().clone())
                .set_variant(platform.variant().clone())
                .set_os_version(platform.os_version().clone())
                .set_os_features(platform.os_features().clone())
                .set_config(Some(*config))
                .set_rootfs(root);
            (MediaType::ImageConfig, serde_jcs::to_vec(&configuration).map_err(io::Error::from)?, Some(platform))
        }
    };
    let layer = Blob::File { archive: Arc::new(compressed.into_temp_path()), offset: 0, size: packed.size() };
    let configuration = Bytes::from(configuration);
    let config = Descriptor::new(media_type, u64::try_from(configuration.len()).map_err(io::Error::other)?, sha256(&configuration));
    let blobs = Blobs(HashMap::from([(packed.digest().digest().to_owned(), layer), (config.digest().digest().to_owned(), Blob::Memory(configuration))]));
    let manifest = ImageManifestBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageManifest).config(config).layers(vec![packed]).build().map_err(io::Error::other)?;
    let root = Document::new(Manifest::Image(Box::new(manifest)))?;
    let variants = platform.map(|platform| Variant { platform, manifest: root.digest.clone() }).into_iter().collect();
    Ok(Layout { blobs: Arc::new(blobs.with(&root)), root, names: Vec::new(), variants })
}

pub(crate) fn files(media_type: &MediaType, mut layer: File) -> io::Result<Files> {
    layer.rewind()?;
    match media_type.as_ref().rsplit(['.', '+']).next() {
        Some("gzip") => Ok(Archive::new(Box::new(MultiGzDecoder::new(layer)))),
        Some("tar") => Ok(Archive::new(Box::new(layer))),
        _ => Err(io::Error::new(io::ErrorKind::Unsupported, format!("cannot unpack a layer of type {media_type}"))),
    }
}
