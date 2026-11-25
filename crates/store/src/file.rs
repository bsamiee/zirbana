//! The file form: one record per backend in the engine's folder, written by rename at mode 0600 while a lock is held (decisions 366 and 455).

use core::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use tempfile::NamedTempFile;
use tokio::task;
use zirbana_types::Name;

use crate::{Lost, Record, decoded};

/// The folder of the engine's folder that holds every record and its lock.
const STORE: &str = "store";

/// What keeping a record fails at.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}", fmt::from_fn(|formatter| .0.iter().try_for_each(|Lost { instance, volume }| {
        writeln!(formatter, "the store holds no record of `{instance}`, whose volume `{volume}` holds the password its part was made with")
    })))]
    Lost(NEVec<Lost>),
    #[error("`{}` holds no record this engine reads", file.display())]
    Unread { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The record of `backend` and its lock, `store/<backend>.json` and `store/<backend>.lock` of the engine's folder (decision 455).
#[must_use]
pub fn files(folder: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| folder.join(STORE).join(format!("{backend}.{extension}"))) }

/// Reads the record of `backend`, applies `change` to it, and writes what `change` gives by rename at mode 0600 (decisions 366 and 455).
///
/// The lock of `backend` is held across all three on a blocking task, so a second command waits and wakes at its release to read what the
/// first wrote. A record no file holds reads as the empty record, and a refused change writes nothing. The staged file reaches the disk before
/// its rename and the rename before the lock's release, since `persist` syncs neither (tempfile 3.27.0 `src/file/mod.rs:738-741`), and a crash
/// between the two would otherwise leave an empty record under the old one's name.
pub async fn updated<F>(folder: &Path, backend: &Name, change: F) -> Result<Record, StoreError>
where F: FnOnce(&Record) -> Result<Record, StoreError> + Send + 'static {
    let (store, [file, lock]) = (folder.join(STORE), files(folder, backend));
    let kept = task::spawn_blocking(move || {
        fs_err::create_dir_all(&store)?;
        let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
        held.lock()?;
        let record = match fs_err::read(&file) {
            Ok(bytes) => decoded(&bytes).map_err(|source| StoreError::Unread { file: file.clone(), source })?,
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Record::default(),
            Err(source) => return Err(source.into()),
        };
        let next = change(&record)?;
        let mut staged = NamedTempFile::new_in(&store)?;
        staged.write_all(&serde_json::to_vec_pretty(&next).map_err(io::Error::from)?)?;
        staged.as_file().sync_all()?;
        staged.persist(&file).map_err(|refused| refused.error)?;
        fs_err::File::open(&store)?.sync_all()?;
        Ok(next)
    });
    kept.await.map_err(io::Error::from)?
}
