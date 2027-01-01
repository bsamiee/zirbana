use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};

use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tar::{Archive, EntryType};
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
    pub fn new(archives: &Path, digest: Digest) -> Self {
        let archive = archives.join(digest.digest()).with_added_extension("tar");
        Self { digest, archive, update: None }
    }

    pub async fn since(&self, current: &Digest) -> io::Result<Option<FileUpdate>> {
        let (from, to) = (self.at(current.clone()).archive, self.archive.clone());
        task::spawn_blocking(move || difference(&from, &to)).await?
    }

    pub(crate) async fn files(&self) -> io::Result<Vec<PathBuf>> {
        let archive = self.archive.clone();
        task::spawn_blocking(move || entries(&archive, |path, _, _| Some(path))).await?
    }

    pub(super) fn at(&self, digest: Digest) -> Self { Self::new(self.archive.parent().unwrap_or(Path::new("")), digest) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn difference(from: &Path, to: &Path) -> io::Result<Option<FileUpdate>> {
    let Some(earlier) = existing(entries(from, |path, mode, bytes| Some((path, (mode, sha256(&bytes))))))? else { return Ok(None) };
    let mut earlier = earlier.into_iter().collect::<BTreeMap<_, _>>();
    let Some(changed) = existing(entries(to, |path, mode, bytes| (earlier.remove(&path) != Some((mode, sha256(&bytes)))).then_some((path, mode, bytes))))? else { return Ok(None) };
    let uploads = changed.into_iter().map(|(path, mode, bytes)| mode.map(|mode| Ok(Upload { path: absolute(&path)?, mode, bytes: bytes.into(), .. })));
    let removed = earlier.into_iter().map(|(path, (mode, _))| mode.map(|_| absolute(&path)));
    let files = uploads.collect::<Option<io::Result<Vec<_>>>>().zip(removed.collect::<Option<io::Result<BTreeSet<_>>>>());
    files.map(|(uploads, removed)| Ok(FileUpdate { uploads: uploads?, removed: removed?, replaces_folders: true })).transpose()
}

fn entries<T>(archive: &Path, mut read: impl FnMut(PathBuf, Option<u32>, Vec<u8>) -> Option<T>) -> io::Result<Vec<T>> {
    let mut archive = Archive::new(BufReader::new(fs_err::File::open(archive)?));
    let entries = archive.entries()?.map(|entry| {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        match entry.header().entry_type() {
            EntryType::Directory => Ok(None),
            EntryType::Symlink | EntryType::Link => Ok(read(path, None, entry.link_name_bytes().unwrap_or_default().into_owned())),
            _ => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                Ok(read(path, Some(entry.header().mode()?), bytes))
            }
        }
    });
    entries.filter_map(Result::transpose).collect()
}

fn absolute(path: &Path) -> io::Result<String> { path.to_str().map(|path| format!("/{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidFilename, path.display().to_string())) }
