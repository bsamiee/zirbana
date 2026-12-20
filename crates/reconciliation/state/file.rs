use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::Arc;

use atomic_write_file::{AtomicWriteFile, unix};
use serde::de::DeserializeOwned;
use tokio::task::{self, JoinHandle};
use zirbana_document::names::Name;

use crate::bucket::Revision;
use crate::error::{StateError, StateLocation, decoded};
use crate::record::Record;

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct FileLock {
    file: PathBuf,
    held: Arc<fs_err::File>,
    writing: Option<JoinHandle<Result<(), StateError>>>,
}

impl FileLock {
    pub(crate) async fn load<T: DeserializeOwned + Send + 'static>([file, lock]: [PathBuf; 2]) -> Result<(Self, Option<T>), StateError> {
        task::spawn_blocking(move || {
            let file = path::absolute(file)?;
            let lock = path::absolute(lock)?;
            create_directory(directory(&file))?;
            let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
            held.lock()?;
            let state = read(&file)?;
            Ok((Self { file, held: Arc::new(held), writing: None }, state))
        })
        .await
        .map_err(io::Error::from)?
    }

    pub(crate) fn revision(file: &Path, revision: Revision) -> PathBuf { file.with_extension("history").join(format!("{}.json", revision.id)) }

    pub(crate) async fn replace(&mut self, bytes: Vec<u8>, revision: Option<Revision>) -> Result<(), StateError> {
        self.settle().await?;
        let (file, held) = (self.file.clone(), self.held.clone());
        self.writing = Some(task::spawn_blocking(move || {
            let _held = held;
            revision
                .map(|revision| {
                    let archived = Self::revision(&file, revision);
                    create_directory(directory(&archived))?;
                    write_record(&archived, &bytes)
                })
                .transpose()?;
            Ok(write_record(&file, &bytes)?)
        }));
        self.settle().await
    }

    pub(crate) async fn settle(&mut self) -> Result<(), StateError> {
        match self.writing.as_mut() {
            Some(writing) => {
                let result = writing.await;
                self.writing = None;
                result.map_err(io::Error::from)?
            }
            None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn files(store: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| store.join(format!("{backend}.{extension}"))) }

fn directory(file: &Path) -> &Path { file.parent().unwrap_or(Path::new(".")) }

fn create_directory(folder: &Path) -> io::Result<()> {
    let made = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(folder)?;
    folder.ancestors().skip(1).take(made).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())
}

fn write_record(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(0o600).open(file)?;
    staged.write_all(bytes)?;
    staged.commit()?;
    fs_err::File::open(directory(file))?.sync_all()
}

fn read<T: DeserializeOwned>(file: &Path) -> Result<Option<T>, StateError> {
    match fs_err::read(file) {
        Ok(bytes) => decoded(|| StateLocation::File(file.to_owned()), Some(&bytes)),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    }
}

pub async fn read_file(store: &Path, backend: &Name) -> Result<Record, StateError> {
    let [file, _] = files(store, backend);
    Ok(read_record(file).await?.unwrap_or_default())
}

pub(crate) async fn read_record<T: DeserializeOwned + Send + 'static>(file: PathBuf) -> Result<Option<T>, StateError> { task::spawn_blocking(move || read(&file)).await.map_err(io::Error::from)? }

pub async fn update<T>(store: &Path, backend: &Name, change: impl FnOnce(Record) -> Result<(Record, T), StateError>) -> Result<(Record, T), StateError> {
    let (mut held, record): (_, Option<Record>) = FileLock::load(files(store, backend)).await?;
    let previous = record.as_ref().map(serde_json::to_vec_pretty).transpose().map_err(io::Error::from)?;
    let (next, told) = change(record.unwrap_or_default())?;
    let bytes = serde_json::to_vec_pretty(&next).map_err(io::Error::from)?;
    match previous.as_ref() {
        Some(previous) if previous == &bytes => (),
        _ => held.replace(bytes, None).await?,
    }
    Ok((next, told))
}
