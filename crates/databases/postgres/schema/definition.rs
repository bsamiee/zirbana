use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use walkdir::WalkDir;

use super::DefinitionError;
use super::hazards::HazardKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum MisplacedFile {
    #[display("inside a subfolder, which a schema's transaction never runs")]
    Nested,
    #[display("whose `.sql` is written in another case, which a schema's transaction never runs")]
    ExtensionCase,
}

#[derive(Debug, Clone, Copy)]
pub struct DeclaredSchema<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    pub allowed_hazards: &'files BTreeSet<HazardKind>,
}

impl<'files> DeclaredSchema<'files> {
    pub fn ordered(self) -> impl Iterator<Item = Result<(&'files PathBuf, &'files Vec<u8>), (&'files PathBuf, MisplacedFile)>> {
        self.sql().map(|(path, bytes)| match (path.extension(), path.parent()) {
            (Some(extension), Some(parent)) if extension == OsStr::new("sql") && parent == Path::new("") => Ok((path, bytes)),
            (Some(extension), _) if extension == OsStr::new("sql") => Err((path, MisplacedFile::Nested)),
            _ => Err((path, MisplacedFile::ExtensionCase)),
        })
    }

    #[must_use]
    pub fn digest(self) -> String { digest(self.sql().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()])) }

    #[must_use]
    pub fn approval_digest(self) -> String {
        let content = self.digest();
        digest(core::iter::once(content.as_bytes()).chain(self.allowed_hazards.iter().map(|hazard| hazard.as_str().as_bytes())))
    }

    fn sql(self) -> impl Iterator<Item = (&'files PathBuf, &'files Vec<u8>)> { self.files.iter().filter(|(path, _)| is_sql(path)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, DefinitionError> {
    let root = folder.to_owned();
    tokio::task::spawn_blocking(move || {
        WalkDir::new(&root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git")
            .filter_map(|entry| match entry {
                Ok(entry) if entry.depth() == 0 && !entry.file_type().is_dir() => Some(Err(io::Error::new(io::ErrorKind::NotADirectory, root.display().to_string()).into())),
                Ok(entry) if entry.file_type().is_file() && is_sql(entry.path()) => Some(Ok(entry)),
                Ok(_) => None,
                Err(error)
                    if error.depth() > 0
                        && error.io_error().is_some_and(|source| source.kind() == io::ErrorKind::NotFound)
                        && error.path().is_some_and(|path| !is_sql(path) && fs_err::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())) =>
                    None,
                Err(source) => Some(Err(DefinitionError::Folder { folder: root.clone(), source })),
            })
            .map(|entry| {
                let entry = entry?;
                let file = entry.path();
                let relative = file.strip_prefix(&root).map_err(io::Error::other)?.to_path_buf();
                Ok((relative, fs_err::read(file)?))
            })
            .collect()
    })
    .await
    .map_err(io::Error::from)?
}

fn is_sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }

pub(crate) fn digest<'piece>(pieces: impl IntoIterator<Item = &'piece [u8]>) -> String {
    let digest = pieces.into_iter().fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}
