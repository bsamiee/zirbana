use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::Arc;

use atomic_write_file::{AtomicWriteFile, unix};
use serde::de::DeserializeOwned;
use tokio::task;
use zirbana_document::Name;

use crate::{Record, StateError, StateLocation, decoded};

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct FileLock {
    file: PathBuf,
    _held: Arc<fs_err::File>,
}

impl FileLock {
    pub(crate) async fn load<T: Default + DeserializeOwned + Send + 'static>([file, lock]: [PathBuf; 2]) -> Result<(Self, Option<Vec<u8>>, T), StateError> {
        task::spawn_blocking(move || {
            let folder = path::absolute(file.parent().unwrap_or(Path::new(".")))?;
            let made = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
            fs_err::create_dir_all(&folder)?;
            folder.ancestors().skip(1).take(made).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
            let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
            held.lock()?;
            let bytes = received(&file)?;
            let state = decoded(StateLocation::File(file.clone()), bytes.as_deref())?;
            Ok((Self { file, _held: Arc::new(held) }, bytes, state))
        })
        .await
        .map_err(io::Error::from)?
    }

    pub(crate) fn replace(&self, bytes: &[u8]) -> io::Result<()> {
        let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(0o600).open(&self.file)?;
        staged.write_all(bytes)?;
        staged.commit()?;
        fs_err::File::open(self.file.parent().unwrap_or(Path::new(".")))?.sync_all()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn files(store: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| store.join(format!("{backend}.{extension}"))) }

pub(crate) fn received(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs_err::read(file) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source),
    }
}

pub async fn read_file(store: &Path, backend: &Name) -> Result<Record, StateError> {
    let [file, _] = files(store, backend);
    task::spawn_blocking(move || decoded(StateLocation::File(file.clone()), received(&file)?.as_deref())).await.map_err(io::Error::from)?
}

pub async fn update<T>(store: &Path, backend: &Name, change: impl FnOnce(Record) -> Result<(Record, T), StateError>) -> Result<(Record, T), StateError> {
    let (held, previous, record) = FileLock::load(files(store, backend)).await?;
    let (next, told) = change(record)?;
    let next = task::spawn_blocking(move || {
        let bytes = serde_json::to_vec_pretty(&next).map_err(io::Error::from)?;
        if previous.as_ref() != Some(&bytes) {
            held.replace(&bytes)?;
        }
        Ok::<_, io::Error>(next)
    })
    .await
    .map_err(io::Error::from)??;
    Ok((next, told))
}
