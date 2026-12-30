use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::join_all;
use gix::traverse::tree::recorder::Entry;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use tar::{Archive, Builder};
use tokio::task::spawn_blocking;
use zirbana_docker::containers::Revision;
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock, LockFile};

use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError, append, entries, path_from_bytes};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "image";

const BUILD: &str = "build";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Archives {
    folder: PathBuf,
}

impl Archives {
    #[must_use]
    pub const fn new(folder: PathBuf) -> Self { Self { folder } }

    pub(super) fn revision(&self, digest: &Digest) -> Revision { Revision::new(&self.folder, digest.clone()) }

    pub(super) async fn find(&self, digest: &Digest) -> io::Result<Option<Lock>> { existing(LockFile::existing(self.revision(digest).archive).lock_async(Access::Shared).await) }

    pub(super) async fn find_or_write<Writing>(&self, digest: &Digest, write: impl Fn(File) -> Writing) -> Result<Lock, BuildError>
    where Writing: Future<Output = Result<(), BuildError>> {
        loop {
            if let Some(archive) = self.find(digest).await? {
                break Ok(archive);
            }
            fs_err::tokio::create_dir_all(&self.folder).await?;
            let staged = tempfile::Builder::new().suffix(".tar").tempfile_in(&self.folder)?;
            let Some(lock) = existing(LockFile::existing(staged.path()).lock(Access::Shared))? else { continue };
            write(staged.reopen()?).await?;
            let archive = self.revision(digest).archive;
            let publishing = spawn_blocking(move || staged.as_file().sync_all().and_then(|()| staged.persist_noclobber(archive).map_err(io::Error::from)));
            match publishing.await.map_err(io::Error::from)? {
                Ok(_) => break Ok(lock),
                Err(present) if present.kind() == ErrorKind::AlreadyExists => {}
                Err(refused) => break Err(refused.into()),
            }
        }
    }

    pub async fn retain<'digest>(&self, needed: impl IntoIterator<Item = &'digest Digest>) -> io::Result<()> {
        let needed = needed.into_iter().map(|digest| self.revision(digest).archive).collect::<BTreeSet<_>>();
        let archives = zirbana_filesystem::entries(self.folder.clone()).await?.into_iter().map(|(archive, _)| archive);
        let unneeded = archives.filter(|archive| match archive.extension().and_then(OsStr::to_str) {
            Some("tar") => !needed.contains(archive),
            kind => kind.is_some_and(|kind| [IMAGE, BUILD].contains(&kind)),
        });
        let removing = unneeded.map(async |archive| {
            let Some(_lock) = existing(LockFile::existing(&archive).try_lock(Access::Exclusive))?.flatten() else { return Ok(()) };
            existing(fs_err::tokio::remove_file(&archive).await).map(drop)
        });
        join_all(removing).await.into_iter().collect()
    }

    // --- [IMAGES]

    fn image(&self, image: &Reference, kind: &str) -> LockFile {
        let app = image.repository().rsplit('/').next().unwrap_or_default();
        LockFile::new(self.folder.join([app, image.tag().unwrap_or_default(), kind].join(".")))
    }

    pub async fn hold_image<T, E: From<io::Error>>(&self, image: &Reference, build: impl AsyncFnOnce() -> Result<T, E>) -> Result<(T, Lock), E> {
        let held = self.image(image, IMAGE).lock_async(Access::Shared).await?;
        let _turn = self.image(image, BUILD).lock_async(Access::Exclusive).await?;
        Ok((build().await?, held))
    }

    pub fn release_image(&self, image: &Reference) -> io::Result<Option<Lock>> { self.image(image, IMAGE).try_lock(Access::Exclusive) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn reader(archive: &Lock) -> io::Result<impl Read> {
    let mut file = archive.file();
    file.rewind()?;
    Ok(BufReader::new(file))
}

pub(super) async fn pack(files: &Snapshot, places: BTreeMap<String, String>, installation: Option<Arc<Lock>>, archive: File) -> Result<(), SourceError> {
    let packing = files.open(move |repository, tree| {
        let entries = entries(&repository, tree)?;
        let placed = entries.iter().flat_map(|entry| placements(entry, &places).map(move |path| (path, entry))).collect::<BTreeMap<_, _>>();
        let mut packed = Builder::new(BufWriter::new(archive));
        placed.iter().try_for_each(|(path, entry)| append(&repository, path, entry, &mut packed))?;
        installation.iter().try_for_each(|installed| copy(reader(installed)?, |path| !placed.contains_key(path), &mut packed))?;
        Ok(packed.into_inner()?.flush()?)
    });
    packing.await
}

fn placements(entry: &Entry, places: &BTreeMap<String, String>) -> impl Iterator<Item = PathBuf> {
    let source = path_from_bytes(&entry.filepath);
    let placed = places.iter().filter_map(move |(from, to)| Some(Path::new(to.trim_start_matches('/')).components().chain(source.strip_prefix(from).ok()?.components()).collect::<PathBuf>()));
    placed.filter(|path| !path.as_os_str().is_empty())
}

fn copy(archive: impl Read, is_absent: impl Fn(&Path) -> bool, packed: &mut Builder<impl Write>) -> io::Result<()> {
    Archive::new(archive).entries()?.try_for_each(|entry| {
        let entry = entry?;
        let (path, target) = (entry.path()?.into_owned(), entry.link_name()?.map(Cow::into_owned));
        let mut header = entry.header().clone();
        match target {
            _ if !is_absent(&path) => Ok(()),
            Some(target) => packed.append_link(&mut header, path, target),
            None => packed.append_data(&mut header, path, entry),
        }
    })
}
