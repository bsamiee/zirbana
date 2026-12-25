use core::ops::{Bound, Range};
use core::{iter, mem};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufWriter, IntoInnerError, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, TryStreamExt, future};
use hmac_sha256::Hash;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, Digest, ImageConfiguration, ImageIndex, ImageManifestBuilder, MediaType, Platform, RootFs, SCHEMA_VERSION};
use tar::{Archive, Builder, EntryType, Header, HeaderMode};
use tempfile::{NamedTempFile, TempPath};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::task;
use tokio_util::io::ReaderStream;

use crate::errors::RegistryError;
use crate::index::{self, Chunks, Content, Document, Manifest, Variant, all, decode_document, encoded, select, sha256, variants};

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
    digest: Digest,
    names: Vec<String>,
    variants: Vec<Variant>,
}

impl Layout {
    pub async fn open(path: &Path) -> Result<Self, RegistryError> {
        let mut archive = TempPath::try_from_path(path)?;
        archive.disable_cleanup(true);
        Self::list(archive).await
    }

    pub async fn read(archive: NamedTempFile) -> Result<Self, RegistryError> { Self::list(archive.into_temp_path()).await }

    pub async fn pack<F>(contents: impl IntoIterator<Item = (Kind, F)>) -> Result<Self, RegistryError>
    where F: FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + 'static {
        let contents = contents.into_iter().collect::<Vec<_>>();
        let packing = task::spawn_blocking(move || {
            let mut archive = Builder::new(NamedTempFile::new()?);
            let parts = contents.into_iter().map(|(kind, write)| package(&mut archive, kind, write)).collect::<Result<Vec<_>, RegistryError>>()?;
            let root = match <[_; 1]>::try_from(parts) {
                Ok([(only, _)]) => only,
                Err(parts) => index::join(parts.into_iter().map(|(document, held)| Ok((document.entries(&held)?, held))).collect::<Result<Vec<_>, RegistryError>>()?)?,
            };
            seal(archive, &root, None)
        });
        Self::list(packing.await.map_err(io::Error::from)??).await
    }

    pub async fn join(layouts: Vec<Self>, name: &Reference) -> Result<Self, RegistryError> {
        let root = index::join(all(layouts.iter().map(Self::part)).await?)?;
        let name = name.whole();
        let joining = task::spawn_blocking(move || {
            let mut archive = Builder::new(NamedTempFile::new()?);
            let held = layouts.iter().flat_map(|layout| layout.blobs.entries.iter().map(move |(path, span)| (path, (layout, *span)))).filter(|(path, _)| path.starts_with("blobs"));
            held.collect::<BTreeMap<_, _>>().into_iter().try_for_each(|(path, (layout, (offset, size)))| {
                let mut source = layout.archive()?;
                source.seek(SeekFrom::Start(offset))?;
                archive.append_data(&mut header(size), path, source.take(size))
            })?;
            seal(archive, &root, Some(name))
        });
        Self::list(joining.await.map_err(io::Error::from)??).await
    }

    pub async fn save(&self, path: &Path) -> Result<(), RegistryError> {
        let (archive, path) = (self.archive()?, path.to_owned());
        Ok(task::spawn_blocking(move || zirbana_filesystem::replace(&path, 0o644, archive)).await.map_err(io::Error::from)??)
    }

    pub fn archive(&self) -> io::Result<File> { fs_err::File::open(&*self.blobs.archive).map(fs_err::File::into_file) }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.digest }

    #[must_use]
    pub fn names(&self) -> &[String] { &self.names }

    #[must_use]
    pub fn variants(&self) -> &[Variant] { &self.variants }

    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> { select(&self.variants, platform) }

    pub(crate) const fn content(&self) -> &Arc<Blobs> { &self.blobs }

    pub(crate) async fn root(&self) -> Result<Document, RegistryError> {
        let root = self.blobs.document(&self.digest, None).await?;
        self.blobs.whole(&root).await.map(|()| root)
    }

    async fn part(&self) -> Result<(Vec<Descriptor>, Vec<Variant>), RegistryError> {
        let held = self.blobs.held(self.blobs.document(&self.digest, None).await?).await?;
        let entries = held.entries(&self.variants)?;
        if self.variants.is_empty() { Err(RegistryError::Unrunnable { image: held.digest }) } else { Ok((entries, self.variants.clone())) }
    }

    async fn list(archive: TempPath) -> Result<Self, RegistryError> {
        let mut blobs = task::spawn_blocking(move || Blobs::list(archive)).await.map_err(io::Error::from)??;
        let (root, names) = blobs.root().await?;
        let held = blobs.held(root).await?;
        let variants = variants(&blobs, &held, None).await?;
        Ok(Self { blobs: Arc::new(blobs), digest: held.digest, names, variants })
    }
}

#[derive(Debug)]
pub(crate) struct Blobs {
    archive: TempPath,
    entries: BTreeMap<PathBuf, (u64, u64)>,
}

impl Blobs {
    fn list(archive: TempPath) -> io::Result<Self> {
        let file = fs_err::File::open(&*archive)?;
        let length = file.metadata()?.len();
        let entries = Archive::new(file)
            .entries_with_seek()?
            .filter_map_ok(|entry| {
                let (offset, size) = (entry.raw_file_position(), entry.size());
                let is_whole = entry.header().entry_type().is_file() && offset <= length.saturating_sub(size);
                is_whole.then(|| entry.path().map(|path| (relative(&path), (offset, size))))
            })
            .map(Result::flatten)
            .collect::<io::Result<_>>()?;
        Ok(Self { archive, entries })
    }

    async fn root(&mut self) -> Result<(Document, Vec<String>), RegistryError> {
        const SUBJECT: &str = "io.containerd.manifest.subject";
        let span = self.locate(Path::new(INDEX), None)?;
        let listed = self.read(span).await?;
        let index = decode_document::<ImageIndex>(INDEX, &listed)?;
        let names = index.manifests().iter().filter_map(|entry| entry.annotations().as_ref()?.get(NAME).filter(|name| !name.contains('@')).cloned()).collect();
        let refers = |entry: &&Descriptor| entry.annotations().as_ref().is_some_and(|stated| stated.contains_key(SUBJECT));
        let root = match index.manifests().iter().filter(|entry| !refers(entry)).unique_by(|entry| entry.digest().as_ref()).exactly_one() {
            Ok(only) => self.manifest(only).await?,
            Err(_) => {
                let digest = sha256(&listed);
                self.entries.insert(address(&digest), span);
                Document { digest, bytes: listed.into(), manifest: Manifest::Index(Box::new(index)) }
            }
        };
        Ok((root, names))
    }

    async fn held(&self, mut root: Document) -> Result<Document, RegistryError> {
        match &mut root.manifest {
            Manifest::Image(_) => self.whole(&root).await?,
            Manifest::Index(index) => {
                let checked = future::join_all(index.manifests().iter().map(async |child| self.whole(&self.manifest(child).await?).await.map(|()| child.clone()))).await;
                let (held, lacking): (Vec<_>, Vec<_>) = checked.into_iter().partition_result();
                let refused = lacking.into_iter().find(|error| held.is_empty() || !matches!(error, RegistryError::Layout { .. } | RegistryError::Decode { .. }));
                refused.map_or(Ok(()), Err)?;
                index.set_manifests(held);
            }
        }
        Ok(root)
    }

    fn whole<'read>(&'read self, document: &'read Document) -> BoxFuture<'read, Result<(), RegistryError>> {
        async move {
            match &document.manifest {
                Manifest::Image(image) => {
                    let local = image.layers().iter().filter(|layer| layer.urls().as_ref().is_none_or(Vec::is_empty));
                    let parts = iter::chain([image.config()], local).map(async |part| match part.data() {
                        Some(_) => self.blob(part).await.map(drop),
                        None => self.locate(&address(part.digest()), Some(part.size())).map(drop),
                    });
                    all(parts).await.map(drop)
                }
                Manifest::Index(index) => all(index.manifests().iter().map(async |child| self.whole(&self.manifest(child).await?).await)).await.map(drop),
            }
        }
        .boxed()
    }

    fn locate(&self, entry: &Path, size: Option<u64>) -> Result<(u64, u64), RegistryError> {
        let held = self.entries.get(entry).copied().filter(|(_, held)| size.is_none_or(|size| size == *held));
        held.ok_or_else(|| RegistryError::Layout { path: self.archive.to_path_buf(), entry: entry.to_owned() })
    }

    async fn read(&self, span: (u64, u64)) -> Result<Vec<u8>, RegistryError> { self.chunks(span).await?.map_ok(Vec::<u8>::from).try_concat().await }

    pub(crate) fn span(&self, id: &Digest) -> Result<(u64, u64), RegistryError> { self.locate(&address(id), None) }

    pub(crate) async fn chunks(&self, (offset, size): (u64, u64)) -> Result<Chunks, RegistryError> {
        let mut file = fs_err::tokio::File::open(&*self.archive).await?;
        file.seek(SeekFrom::Start(offset)).await?;
        Ok(ReaderStream::with_capacity(file.take(size), 512 * 1024).map_err(RegistryError::from).boxed())
    }

    pub(crate) async fn document(&self, id: &Digest, size: Option<u64>) -> Result<Document, RegistryError> {
        let bytes = self.read(self.locate(&address(id), size)?).await?;
        let found = sha256(&bytes);
        if found == *id { Document::decode(found, bytes.into()) } else { Err(RegistryError::Content { expected: id.clone(), found }) }
    }
}

impl Content for Blobs {
    async fn stored(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> { self.document(descriptor.digest(), Some(descriptor.size())).await }

    async fn stream(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> { self.chunks(self.locate(&address(descriptor.digest()), Some(descriptor.size()))?).await }
}

struct Member {
    layer: Arc<File>,
    path: PathBuf,
    kind: EntryType,
    bytes: Range<u64>,
}

struct Digesting<W> {
    inner: W,
    hash: Hash,
}

impl<W: Write> Digesting<W> {
    fn new(inner: W) -> Self { Self { inner, hash: Hash::new() } }
}

impl<W: Write> Write for Digesting<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hash.update(bytes.get(..written).unwrap_or(bytes));
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> { self.inner.flush() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVE]

fn package(archive: &mut Builder<NamedTempFile>, kind: Kind, write: impl FnOnce(&mut Layer<'_>) -> io::Result<()>) -> Result<(Document, Vec<Variant>), RegistryError> {
    let mut written = BufWriter::new(tempfile::tempfile()?);
    let mut layer = Builder::new(&mut written as &mut dyn Write);
    layer.mode(HeaderMode::Deterministic);
    layer.sparse(false);
    write(&mut layer)?;
    layer.finish()?;
    drop(layer);
    let written = Arc::new(written.into_inner().map_err(IntoInnerError::into_error)?);
    let mut content = Digesting::new(GzEncoder::new(Digesting::new(tempfile::tempfile()?), Compression::default()));
    assemble(members(&written)?, &mut content)?;
    let Digesting { inner: encoder, hash: unpacked } = content;
    let Digesting { inner: mut compressed, hash } = encoder.finish()?;
    let packed = Descriptor::new(MediaType::ImageLayerGzip, compressed.stream_position()?, encoded(hash.finalize()));
    compressed.rewind()?;
    archive.append_data(&mut header(packed.size()), address(packed.digest()), compressed)?;
    let (media_type, configuration, platform) = match kind {
        Kind::Artifact(media_type, configuration) => (media_type, configuration, None),
        Kind::Image(platform, config) => {
            let (mut root, mut configuration) = (RootFs::default(), ImageConfiguration::default());
            root.set_diff_ids(vec![encoded(unpacked.finalize()).to_string()]);
            configuration.set_architecture(platform.architecture().clone()).set_os(platform.os().clone()).set_variant(platform.variant().clone()).set_config(Some(*config)).set_rootfs(root);
            (MediaType::ImageConfig, serde_jcs::to_vec(&configuration).map_err(io::Error::from)?, Some(platform))
        }
    };
    let config = Descriptor::new(media_type, u64::try_from(configuration.len()).map_err(io::Error::other)?, sha256(&configuration));
    append(archive, &address(config.digest()), &configuration)?;
    let manifest = ImageManifestBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageManifest).config(config.clone()).layers(vec![packed]).build().map_err(io::Error::other)?;
    let document = Document::new(Manifest::Image(Box::new(manifest)))?;
    let variant = platform.map(|platform| Variant { platform, manifest: document.digest.clone(), config: config.digest().clone() });
    append(archive, &address(&document.digest), &document.bytes)?;
    Ok((document, variant.into_iter().collect()))
}

fn seal(mut archive: Builder<NamedTempFile>, root: &Document, name: Option<String>) -> Result<TempPath, RegistryError> {
    let (mut entry, mut index) = (root.descriptor()?, ImageIndex::default());
    entry.set_annotations(name.map(|name| HashMap::from([(NAME.to_owned(), name)])));
    index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(vec![entry]);
    append(&mut archive, &address(&root.digest), &root.bytes)?;
    append(&mut archive, Path::new("oci-layout"), br#"{"imageLayoutVersion":"1.0.0"}"#)?;
    append(&mut archive, Path::new(INDEX), &Document::new(Manifest::Index(Box::new(index)))?.bytes)?;
    Ok(archive.into_inner()?.into_temp_path())
}

fn append(archive: &mut Builder<NamedTempFile>, path: &Path, bytes: &[u8]) -> io::Result<()> { archive.append_data(&mut header(u64::try_from(bytes.len()).map_err(io::Error::other)?), path, bytes) }

fn header(size: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_size(size);
    header.set_mode(0o644);
    header
}

fn address(digest: &Digest) -> PathBuf { Path::new("blobs").join(digest.algorithm().to_string()).join(digest.digest()) }

fn relative(path: &Path) -> PathBuf { path.strip_prefix(".").unwrap_or(path).to_owned() }

// --- [LAYERS]

pub(crate) fn files(layers: Vec<(MediaType, File)>) -> io::Result<Files> {
    let contents = layers.into_iter().map(unpacked).collect::<io::Result<Vec<_>>>()?;
    let content: Box<dyn Read + Send> = match <[_; 1]>::try_from(contents) {
        Ok([only]) => only,
        Err(contents) => Box::new(overlaid(contents)?),
    };
    Ok(Archive::new(content))
}

fn unpacked((media_type, mut layer): (MediaType, File)) -> io::Result<Box<dyn Read + Send>> {
    layer.rewind()?;
    match media_type.as_ref().rsplit(['.', '+']).next() {
        Some("gzip") => Ok(Box::new(MultiGzDecoder::new(layer))),
        Some("tar") => Ok(Box::new(layer)),
        _ => Err(io::Error::new(io::ErrorKind::Unsupported, format!("cannot unpack a layer of type {media_type}"))),
    }
}

fn overlaid(layers: Vec<Box<dyn Read + Send>>) -> io::Result<File> {
    let mut held = BTreeMap::<PathBuf, Member>::new();
    for mut content in layers {
        let mut layer = tempfile::tempfile()?;
        io::copy(&mut content, &mut layer)?;
        let layer = Arc::new(layer);
        for member in members(&layer)? {
            let deleted = member.path.file_name().and_then(OsStr::to_str).and_then(|name| name.strip_prefix(".wh."));
            match (deleted, member.path.parent().unwrap_or(&member.path)) {
                (Some(".wh..opq"), folder) => hide(&mut held, &layer, folder),
                (Some(name), folder) => hide(&mut held, &layer, &folder.join(name)),
                (None, _) => {
                    if !member.kind.is_dir() {
                        hide(&mut held, &layer, &member.path);
                    }
                    held.insert(member.path.clone(), member);
                }
            }
        }
    }
    let mut merged = BufWriter::new(tempfile::tempfile()?);
    assemble(held.into_values().collect(), &mut merged)?;
    let mut merged = merged.into_inner().map_err(IntoInnerError::into_error)?;
    merged.rewind()?;
    Ok(merged)
}

fn hide(held: &mut BTreeMap<PathBuf, Member>, layer: &Arc<File>, path: &Path) {
    let within = held.range::<Path, _>((Bound::Included(path), Bound::Unbounded)).take_while(|(found, _)| found.starts_with(path));
    let below = within.filter(|(_, member)| !Arc::ptr_eq(&member.layer, layer)).map(|(found, _)| found.clone()).collect::<Vec<_>>();
    below.iter().for_each(|found| drop(held.remove(found)));
}

fn members(layer: &Arc<File>) -> io::Result<Vec<Member>> {
    let mut cursor = &**layer;
    cursor.rewind()?;
    let mut archive = Archive::new(cursor);
    let listed = archive.entries_with_seek()?.scan(0, |start, entry| {
        let member = entry.and_then(|entry| {
            let kind = entry.header().entry_type();
            let size = if kind.is_gnu_sparse() { entry.header().entry_size()? } else { entry.size() };
            let end = cursor.stream_position()? + size.next_multiple_of(512);
            Ok(Member { layer: Arc::clone(layer), path: relative(&entry.path()?), kind, bytes: mem::replace(start, end)..end })
        });
        Some(member)
    });
    listed.collect()
}

fn assemble(mut members: Vec<Member>, output: &mut impl Write) -> io::Result<()> {
    members.sort_by(|one, other| (one.kind.is_hard_link(), &one.path).cmp(&(other.kind.is_hard_link(), &other.path)));
    members.iter().try_for_each(|Member { layer, bytes, .. }| {
        let mut source = &**layer;
        source.seek(SeekFrom::Start(bytes.start))?;
        io::copy(&mut source.take(bytes.end - bytes.start), output).map(drop)
    })?;
    output.write_all(&[0; 1024])
}
