use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use self::execution::{Limits, Review};
#[cfg(feature = "docker")]
use crate::docker::Evaluation;
use crate::hazards::{Hazard, Renames};
use crate::installation::QualifiedName;
use crate::partitions::Partitioning;
use crate::{errors::PostgresError, replication};

// --- [MODULES] -------------------------------------------------------------------------

pub mod backfill;
pub mod catalog;
pub mod changes;
pub mod execution;
pub mod installation;
pub mod renames;
pub mod versions;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMAS: [&str; 2] = [versions::SCHEMA.name, replication::SCHEMA.name];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Declaration<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    #[cfg(feature = "docker")]
    pub evaluation: Evaluation<'files>,
    pub allowed_hazards: &'files BTreeSet<Hazard> = const { &BTreeSet::new() },
    pub renames: &'files Renames = const { &Renames::new() },
    pub partitions: &'files BTreeMap<QualifiedName, Partitioning> = const { &BTreeMap::new() },
    pub needed_versions: &'files BTreeSet<String> = const { &BTreeSet::new() },
    pub former_versions: &'files BTreeSet<String> = const { &BTreeSet::new() },
    pub limits: Limits = Limits { .. },
    pub reviewed: Option<&'files Review> = None,
}

#[derive(Debug, Clone, Copy)]
pub enum Desired<'files> {
    Declared(Declaration<'files>),
    Unchanged,
    Restored,
}

impl<'files> Desired<'files> {
    pub(crate) const fn declaration(self) -> Option<Declaration<'files>> {
        match self {
            Self::Declared(declaration) => Some(declaration),
            Self::Unchanged | Self::Restored => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, PostgresError> {
    let root = folder.to_owned();
    tokio::task::spawn_blocking(move || {
        fs_err::read_dir(&root)?;
        WalkDir::new(&root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git")
            .filter(|entry| match entry {
                Ok(entry) => entry.file_type().is_file() && is_sql(entry.path()),
                Err(error) => error.io_error().is_none_or(|source| source.kind() != io::ErrorKind::NotFound) || error.path().is_none_or(is_sql),
            })
            .map(|entry| {
                let entry = entry.map_err(io::Error::from)?;
                let relative = entry.path().strip_prefix(&root).map_err(io::Error::other)?.to_path_buf();
                Ok((relative, fs_err::read(entry.path())?))
            })
            .collect()
    })
    .await
    .map_err(io::Error::from)?
}

pub fn version(files: &BTreeMap<PathBuf, Vec<u8>>) -> String { digest(sql(files).flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes])) }

pub(crate) fn sql(files: &BTreeMap<PathBuf, Vec<u8>>) -> impl Iterator<Item = (&PathBuf, &Vec<u8>)> { files.iter().filter(|(path, _)| is_sql(path)) }

pub(crate) fn digest(pieces: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String {
    let digest = pieces.into_iter().fold(Sha256::new(), |digest, piece| digest.chain_update((piece.as_ref().len() as u64).to_be_bytes()).chain_update(piece));
    hex::encode(digest.finalize())
}

fn is_sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }
