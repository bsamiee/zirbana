use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{self, Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use atomic_write_file::unix::OpenOptionsExt as _;
use tokio::task;
use zirbana_document::{Name, read};

use crate::{Record, StateError, StateLocation};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn files(store: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| store.join(format!("{backend}.{extension}"))) }

pub async fn update<F, T>(store: &Path, backend: &Name, change: F) -> Result<(Record, T), StateError>
where
    F: FnOnce(&Record) -> Result<(Record, T), StateError> + Send + 'static,
    T: Send + 'static,
{
    let created = |folder: &Path| -> io::Result<()> {
        let folder = path::absolute(folder)?;
        let made = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
        fs_err::create_dir_all(&folder)?;
        folder.ancestors().skip(1).take(made).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())
    };
    let (store, [file, lock]) = (store.to_owned(), files(store, backend));
    let kept = task::spawn_blocking(move || {
        created(&store)?;
        let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
        held.lock()?;
        let record = match fs_err::read(&file) {
            Ok(bytes) => read(&bytes).map_err(|source| StateError::Unread { at: StateLocation::File(file.clone()), source })?,
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Record::default(),
            Err(source) => return Err(source.into()),
        };
        let (next, told) = change(&record)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(io::Error::from)?;
        let mut staged = AtomicWriteFile::options().preserve_mode(false).mode(0o600).open(&file)?;
        staged.write_all(&bytes)?;
        staged.commit()?;
        Ok((next, told))
    });
    kept.await.map_err(io::Error::from)?
}
