// --- [MODULES] -------------------------------------------------------------------------

mod synchronization;

use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, BufReader, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use gix::object::tree::EntryKind;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository};
use oci_spec::image::Digest;
use tar::{Archive, Builder, EntryType, Header};
use tempfile::NamedTempFile;
use zirbana_docker::containers::Revision;

use self::synchronization::Synchronization;
use crate::buildkit::Files;
use crate::capture::{Build, Capture};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, Inputs, in_repository, join_within};
use crate::errors::BuildError;
use crate::image::recipe::{DEPENDENCIES, PUBLIC, Program, Purpose, SOURCES, file_server};
use crate::image::{Content, DevelopmentStage, Dockerfile, Image, ImageDefinition, identity};
use crate::source::{Snapshot, SourceError, WorkingTree, entries, permissions};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reaction {
    Restart,
    Reload,
}

#[derive(Debug, Clone)]
pub struct Development {
    digest: Digest,
    image: Capture,
    contents: Contents,
    reading: Option<Reading>,
}

#[derive(Debug, Clone)]
enum Contents {
    Sources { source: Snapshot, places: BTreeMap<String, String>, installation: Option<Box<Installation>> },
    Built { capture: Box<Capture>, files: Files<'static> },
}

#[derive(Debug, Clone)]
struct Installation {
    digest: Digest,
    capture: Capture,
}

impl Installation {
    async fn archive(&self, archives: &Path, build: &Build<'_>) -> Result<PathBuf, BuildError> {
        let Revision { archive, .. } = Revision::new(archives, self.digest.clone());
        if !fs_err::tokio::try_exists(&archive).await? {
            self.capture.files(Files::Difference { from: "sources", to: "installation" }, build, &archive).await?;
        }
        Ok(archive)
    }
}

#[derive(Debug, Clone)]
struct Reading {
    application: Application,
    purpose: Purpose,
    manifests: Arc<BTreeMap<String, Vec<u8>>>,
    inputs: Arc<BuildInputs>,
}

impl Development {
    fn new(image: Capture, contents: Contents, reading: Option<Reading>) -> Self {
        let image_digest = image.definition().digest();
        let digest = match &contents {
            Contents::Sources { source, places, installation } => identity(&(image_digest, source.tree().to_string(), places, installation.as_ref().map(|installation| &installation.digest))),
            Contents::Built { capture, .. } => identity(&(image_digest, capture.definition().digest())),
        };
        Self { digest, image, contents, reading }
    }

    #[must_use]
    pub const fn digest(&self) -> &Digest { &self.digest }

    #[must_use]
    pub const fn image(&self) -> &Capture { &self.image }

    pub fn archives(&self) -> impl Iterator<Item = &Digest> {
        let installation = match &self.contents {
            Contents::Sources { installation, .. } => installation.as_deref(),
            Contents::Built { .. } => None,
        };
        iter::once(&self.digest).chain(installation.map(|installation| &installation.digest))
    }

    pub async fn revision(&self, archives: &Path, build: &Build<'_>) -> Result<Revision, BuildError> {
        let revision = Revision::new(archives, self.digest.clone());
        if !fs_err::tokio::try_exists(&revision.archive).await? {
            match &self.contents {
                Contents::Sources { source, places, installation } => {
                    let installed = OptionFuture::from(installation.as_ref().map(|installation| installation.archive(archives, build))).await.transpose()?;
                    pack(source, places.clone(), installed, revision.archive.clone()).await?;
                }
                Contents::Built { capture, files } => capture.files(*files, build, &revision.archive).await?,
            }
        }
        Ok(revision)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn develop<E>(&self, image: &Image, reaction: Reaction, earlier: Option<&Development>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Development, E>
    where E: From<EcosystemError> + From<SourceError> {
        let (application, folder) = match &image.content {
            Content::Application(application) => (application, None),
            Content::Files { folder, from: Some(application) } => (application, Some(folder.as_path())),
            Content::Files { folder, from: None } => {
                let folder = join_within("", folder)?;
                let source = self.scope(BTreeSet::from([PathBuf::from(&folder)])).await?.with_files(image.generated_files()?).await?;
                let server = Capture::new(ImageDefinition { dockerfile: file_server(None), cross: true, ..image.definition()? }, self.compose(Vec::new()).await?);
                return Ok(Development::new(server, Contents::Sources { source, places: BTreeMap::from([(folder, PUBLIC.to_owned())]), installation: None }, None));
            }
            Content::Dockerfile(dockerfile) => return self.develop_dockerfile(image, dockerfile).await,
        };
        let definition = image.definition()?;
        let purpose = Purpose::Development(folder.map_or(reaction, |_| Reaction::Restart));
        let reading = self.reading(application, purpose, earlier, run).await?;
        let inputs = BuildInputs::clone(&reading.inputs).serving(application, folder)?;
        let [dependencies, sources] = self.contexts(application, &inputs, image.generated_files()?).await?;

        let project = application.ecosystem.place()?;
        let definition = ImageDefinition { cross: inputs.recipe.native, ..definition };
        let base = ImageDefinition { arguments: BTreeMap::new(), ..definition.clone() };
        let whole = self.compose(vec![(DEPENDENCIES, dependencies.clone()), (SOURCES, sources.clone())]).await?;
        let installation = self.installation(&inputs, &definition, &dependencies, &whole).await?;
        let built = |dockerfile, files| Contents::Built { capture: Box::new(Capture::new(ImageDefinition { dockerfile, ..definition }, whole)), files };
        let (image, contents) = match inputs.recipe.program {
            Program::Workspace => {
                let contents = if inputs.recipe.build.is_empty() {
                    Contents::Sources { source: sources, places: BTreeMap::from([(String::new(), in_repository(""))]), installation }
                } else {
                    built(inputs.difference(), Files::Difference { from: "workspace", to: "build" })
                };
                (Capture::new(ImageDefinition { dockerfile: inputs.development(&project), ..base }, self.compose(vec![(DEPENDENCIES, dependencies)]).await?), contents)
            }
            Program::Output | Program::Served => {
                let runtime = ImageDefinition { dockerfile: inputs.base(&project), secrets: BTreeSet::new(), ..base };
                (Capture::new(runtime, self.compose(Vec::new()).await?), built(inputs.output(), Files::Stage))
            }
        };
        Ok(Development::new(image, contents, Some(reading)))
    }

    async fn installation(&self, inputs: &BuildInputs, definition: &ImageDefinition, dependencies: &Snapshot, whole: &Snapshot) -> Result<Option<Box<Installation>>, SourceError> {
        if inputs.recipe.installation.is_empty() {
            return Ok(None);
        }
        let Inputs { paths, texts } = &inputs.installation;
        let read = self.scope(paths.iter().map(PathBuf::from).collect()).await?.with_files(texts.clone()).await?;
        let state = self.compose(vec![(DEPENDENCIES, dependencies.clone()), (SOURCES, read)]).await?;
        let definition = ImageDefinition { dockerfile: inputs.installation(), ..definition.clone() };
        let digest = Capture::new(definition.clone(), state).definition().digest();
        Ok(Some(Box::new(Installation { digest, capture: Capture::new(definition, whole.clone()) })))
    }

    async fn develop_dockerfile<E: From<EcosystemError> + From<SourceError>>(&self, image: &Image, dockerfile: &Dockerfile) -> Result<Development, E> {
        let DevelopmentStage { target, sync } = dockerfile.develop.clone().unwrap_or_default();
        let staged = Dockerfile { target: target.or_else(|| dockerfile.target.clone()), ..dockerfile.clone() };
        let (definition, context) = self.dockerfile_context::<E>(&staged, image.definition()?, image.generated_files()?).await?;
        let (built, source, places) = match &definition.frontend {
            Some(frontend) if !sync.is_empty() => Synchronization::new(&definition.dockerfile, frontend, &sync)?.divide(&context).await?,
            Some(_) | None => (context, self.compose(Vec::new()).await?, BTreeMap::new()),
        };
        Ok(Development::new(Capture::new(definition, built), Contents::Sources { source, places, installation: None }, None))
    }

    async fn reading<E: From<EcosystemError> + From<SourceError>>(
        &self,
        application: &Application,
        purpose: Purpose,
        earlier: Option<&Development>,
        run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
    ) -> Result<Reading, E> {
        let manifests = self.manifests().await?;
        let known = earlier.and_then(|earlier| earlier.reading.as_ref()).filter(|reading| (&reading.application, reading.purpose, &reading.manifests) == (application, purpose, manifests));
        match known {
            Some(reading) => Ok(reading.clone()),
            None => {
                let inputs = Arc::new(application.inputs(purpose, manifests, run).await?);
                Ok(Reading { application: application.clone(), purpose, manifests: Arc::clone(manifests), inputs })
            }
        }
    }
}

// --- [ARCHIVES]

async fn pack(source: &Snapshot, places: BTreeMap<String, String>, installed: Option<PathBuf>, archive: PathBuf) -> Result<(), SourceError> {
    source
        .open(move |repository, tree| {
            let mut packed = NamedTempFile::new_in(archive.parent().unwrap_or(&archive))?;
            let mut files = Builder::new(BufWriter::new(&mut packed));
            let entries = entries(&repository, tree)?;
            let placed = entries.iter().filter_map(|entry| Some((place(entry, &places)?, entry))).collect::<BTreeMap<_, _>>();
            placed.iter().try_for_each(|(path, entry)| write(&repository, path, entry, &mut files))?;
            installed.iter().try_for_each(|installed| append(installed, |path| !placed.contains_key(path), &mut files))?;
            files.into_inner()?.flush()?;
            packed.persist(archive).map(drop).map_err(|refused| refused.error.into())
        })
        .await
}

fn place(entry: &Entry, places: &BTreeMap<String, String>) -> Option<PathBuf> {
    let source = Path::new(OsStr::from_bytes(&entry.filepath));
    places.iter().rev().find_map(|(from, to)| {
        let below = source.strip_prefix(from).ok()?;
        Some(Path::new(to.trim_start_matches('/')).components().chain(below.components()).collect())
    })
}

fn write(repository: &Repository, path: &Path, Entry { mode, oid, .. }: &Entry, files: &mut Builder<impl Write>) -> Result<(), SourceError> {
    let mut header = Header::new_gnu();
    header.set_mtime(modified(*oid));
    header.set_size(0);
    match mode.kind() {
        EntryKind::Tree | EntryKind::Commit => {
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            files.append_data(&mut header, path, io::empty())?;
        }
        EntryKind::Link => {
            header.set_entry_type(EntryType::Symlink);
            header.set_mode(0o777);
            files.append_link(&mut header, path, OsStr::from_bytes(&repository.find_blob(*oid)?.data))?;
        }
        kind @ (EntryKind::Blob | EntryKind::BlobExecutable) => {
            let blob = repository.find_blob(*oid)?;
            header.set_mode(permissions(kind));
            header.set_size(u64::try_from(blob.data.len()).map_err(io::Error::other)?);
            files.append_data(&mut header, path, blob.data.as_slice())?;
        }
    }
    Ok(())
}

fn append(archive: &Path, is_read: impl Fn(&Path) -> bool, files: &mut Builder<impl Write>) -> io::Result<()> {
    Archive::new(BufReader::new(fs_err::File::open(archive)?)).entries()?.try_for_each(|entry| {
        let entry = entry?;
        let path = entry.path()?.into_owned();
        if !is_read(&path) {
            return Ok(());
        }
        let mut header = Header::new_gnu();
        header.set_entry_type(entry.header().entry_type());
        header.set_mode(entry.header().mode()?);
        header.set_mtime(entry.header().mtime()?);
        header.set_size(entry.size());
        let target = entry.link_name()?.map(Cow::into_owned);
        match target {
            Some(target) => files.append_link(&mut header, path, target),
            None => files.append_data(&mut header, path, entry),
        }
    })
}

fn modified(content: ObjectId) -> u64 {
    const RECENT: u64 = 1 << 29;
    content.as_slice().first_chunk().map_or(RECENT, |bytes| u64::from(u32::from_be_bytes(*bytes) >> 4) | RECENT)
}
