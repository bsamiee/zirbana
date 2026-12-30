use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};

use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tar::{Archive, Entry, EntryType};
use tokio::task;
use zirbana_filesystem::existing;
use zirbana_registry::sha256;

use super::files::{FileUpdate, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Revision {
    pub digest: Digest,
    pub archive: PathBuf,
    #[serde(skip)]
    pub update: Option<(Digest, FileUpdate)>,
}

impl Revision {
    #[must_use]
    pub fn new(archives: &Path, digest: Digest) -> Self {
        let archive = archives.join(digest.digest()).with_added_extension("tar");
        Self { digest, archive, update: None }
    }

    pub(super) fn at(&self, digest: Digest) -> Self {
        let archive = self.archive.with_file_name(digest.digest()).with_added_extension("tar");
        Self { digest, archive, update: None }
    }

    pub async fn since(&self, current: &Digest) -> io::Result<Option<FileUpdate>> {
        let (from, to) = (self.at(current.clone()).archive, self.archive.clone());
        task::spawn_blocking(move || difference(&from, &to)).await?
    }

    pub(crate) async fn files(&self) -> io::Result<Vec<PathBuf>> {
        let archive = self.archive.clone();
        let listing = move || {
            let mut archive = open(&archive)?;
            let files = archive.entries()?.map(|entry| entry.and_then(|entry| Ok((entry.header().entry_type() != EntryType::Directory).then_some(entry.path()?.into_owned()))));
            files.filter_map(Result::transpose).collect()
        };
        task::spawn_blocking(listing).await?
    }
}

#[derive(PartialEq, Eq)]
enum Item {
    File { mode: u32, content: Digest },
    Link(Vec<u8>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn difference(from: &Path, to: &Path) -> io::Result<Option<FileUpdate>> {
    let (Some(earlier), Some(current)) = (existing(items(from))?, existing(items(to))?) else { return Ok(None) };
    let removed = earlier.iter().filter(|(path, _)| !current.contains_key(*path));
    let changed = current.iter().filter(|(path, item)| earlier.get(*path) != Some(*item));
    if removed.clone().chain(changed.clone()).any(|(_, item)| matches!(item, Item::Link(_))) {
        return Ok(None);
    }
    let changed = changed.map(|(path, _)| path.as_path()).collect::<BTreeSet<_>>();
    let upload = |entry: io::Result<Entry<'_, _>>| {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !changed.contains(path.as_path()) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        Ok(Some(Upload { path: absolute(&path)?, mode: entry.header().mode()?, bytes: bytes.into(), .. }))
    };
    let uploads = open(to)?.entries()?.map(upload).filter_map(Result::transpose).collect::<io::Result<_>>()?;
    Ok(Some(FileUpdate { uploads, removed: removed.map(|(path, _)| absolute(path)).collect::<Result<_, _>>()?, replaces_folders: true }))
}

fn open(archive: &Path) -> io::Result<Archive<BufReader<fs_err::File>>> { Ok(Archive::new(BufReader::new(fs_err::File::open(archive)?))) }

fn items(archive: &Path) -> io::Result<BTreeMap<PathBuf, Item>> {
    let read = |entry: io::Result<Entry<'_, _>>| {
        let mut entry = entry?;
        let item = match entry.header().entry_type() {
            EntryType::Directory => return Ok(None),
            EntryType::Symlink | EntryType::Link => Item::Link(entry.link_name_bytes().unwrap_or_default().into_owned()),
            _ => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                Item::File { mode: entry.header().mode()?, content: sha256(&bytes) }
            }
        };
        Ok(Some((entry.path()?.into_owned(), item)))
    };
    open(archive)?.entries()?.map(read).filter_map(Result::transpose).collect()
}

fn absolute(path: &Path) -> io::Result<String> { path.to_str().map(|path| format!("/{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidFilename, path.display().to_string())) }
