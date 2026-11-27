use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{self, Path, PathBuf};

use tempfile::NamedTempFile;
use tokio::task;
use zirbana_types::{Name, read};

use crate::{Record, StoreError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const STORE: &str = "store";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn files(folder: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| folder.join(STORE).join(format!("{backend}.{extension}"))) }

pub fn written<R>(file: &Path, mode: Permissions, mut source: R) -> io::Result<()>
where R: Read {
    let file = path::absolute(file)?;
    let folder = file.parent().unwrap_or(&file);
    created(folder)?;
    let mut staged = NamedTempFile::new_in(folder)?;
    io::copy(&mut source, &mut staged)?;
    staged.as_file().set_permissions(mode)?;
    staged.as_file().sync_all()?;
    staged.persist(&file)?;
    fs_err::File::open(folder)?.sync_all()
}

pub async fn updated<F>(folder: &Path, backend: &Name, change: F) -> Result<Record, StoreError>
where F: FnOnce(&Record) -> Result<Record, StoreError> + Send + 'static {
    let (store, [file, lock]) = (folder.join(STORE), files(folder, backend));
    let kept = task::spawn_blocking(move || {
        created(&store)?;
        let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
        held.lock()?;
        let record = match fs_err::read(&file) {
            Ok(bytes) => read(&bytes).map_err(|source| StoreError::Unread { file: file.clone(), source })?,
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Record::default(),
            Err(source) => return Err(source.into()),
        };
        let next = change(&record)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(io::Error::from)?;
        written(&file, Permissions::from_mode(0o600), bytes.as_slice())?;
        Ok(next)
    });
    kept.await.map_err(io::Error::from)?
}

fn created(folder: &Path) -> io::Result<()> {
    let folder = path::absolute(folder)?;
    let made = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(&folder)?;
    folder.ancestors().skip(1).take(made).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())
}
