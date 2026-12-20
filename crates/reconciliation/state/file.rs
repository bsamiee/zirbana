use std::fs::TryLockError;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::Arc;

use atomic_write_file::{AtomicWriteFile, unix};
use secrecy::{ExposeSecret, SecretSlice};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::{self, JoinHandle};
use zirbana_document::names::Name;
use zirbana_document::wire;

use crate::error::{StateFailure, StateLocation, decoded, released};
use crate::record::Record;
use crate::unit::{Holder, Revision};

// --- [CLAIM] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct FileLock {
    file: PathBuf,
    held: Arc<fs_err::File>,
    writing: Option<JoinHandle<io::Result<()>>>,
}

impl FileLock {
    pub(crate) async fn acquire([file, lock]: [PathBuf; 2], holder: Option<&Holder>) -> Result<Self, StateFailure> {
        let holder = holder.map(serde_json::to_vec).transpose()?.unwrap_or_default();
        task::spawn_blocking(move || {
            let (file, lock) = (path::absolute(file)?, path::absolute(lock)?);
            create_directory(&lock)?;
            let mut held = fs_err::File::options().write(true).create(true).truncate(false).open(&lock)?;
            while !granted(&lock, held.try_lock())? {
                granted(&lock, held.try_lock_shared())?.ok_or(&lock).or_else(|at| Err(StateFailure::FileHeld { holder: read_holder(at)?.map(Box::new), at: at.clone() }))?;
                held.unlock()?;
            }
            held.set_len(0)?;
            held.write_all(&holder)?;
            Ok(Self { file, held: Arc::new(held), writing: None })
        })
        .await?
    }

    pub(crate) async fn read<T: DeserializeOwned>(&mut self) -> Result<Option<T>, StateFailure> {
        drop(self.settle().await);
        read_record(&self.file).await
    }

    pub(crate) async fn replace(&mut self, bytes: SecretSlice<u8>, [prior, next]: [Option<Revision>; 2]) -> Result<(), StateFailure> {
        let (file, held) = (self.file.clone(), Arc::clone(&self.held));
        self.writing = Some(task::spawn_blocking(move || {
            let _held = held;
            let archive = |revision, record: &SecretSlice<u8>| write_record(&archived(&file, revision), record);
            prior.map(|revision| archive(revision, &fs_err::read(&file)?.into())).transpose()?;
            next.map(|revision| archive(revision, &bytes)).transpose()?;
            write_record(&file, &bytes)
        }));
        self.settle().await
    }

    pub(crate) async fn release(&mut self) -> Result<(), StateFailure> {
        let written = self.settle().await;
        released(written, self.held.unlock().map_err(StateFailure::from), StateFailure::unreleased)
    }

    async fn settle(&mut self) -> Result<(), StateFailure> {
        match &mut self.writing {
            Some(writing) => {
                let written = writing.await;
                self.writing = None;
                Ok(written??)
            }
            None => Ok(()),
        }
    }
}

// --- [RECORDS] -------------------------------------------------------------------------

#[must_use]
pub fn files(store: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| store.join(format!("{backend}.{extension}"))) }

pub async fn read(store: &Path, backend: &Name) -> Result<Record, StateFailure> {
    let [file, _] = files(store, backend);
    Ok(read_record(&file).await?.unwrap_or_default())
}

pub async fn update<T>(store: &Path, backend: &Name, change: impl FnOnce(Record) -> Result<(Record, T), StateFailure>) -> Result<(Record, T), StateFailure> {
    let mut held = FileLock::acquire(files(store, backend), None).await?;
    let record: Option<Record> = held.read().await?;
    let previous = record.as_ref().map(encode).transpose()?;
    let (next, told) = change(record.unwrap_or_default())?;
    let bytes = encode(&next)?;
    match previous {
        Some(previous) if previous.expose_secret() == bytes.expose_secret() => (),
        Some(_) | None => held.replace(bytes, [None, None]).await?,
    }
    Ok((next, told))
}

pub(crate) fn archived(file: &Path, revision: Revision) -> PathBuf { file.with_extension("history").join(format!("{}.json", revision.id)) }

pub(crate) async fn observed_holder(lock: PathBuf) -> Result<Option<Holder>, StateFailure> {
    task::spawn_blocking(move || match fs_err::File::open(&lock) {
        Ok(file) if granted(&lock, file.try_lock_shared())? => Ok(None),
        Ok(_) => Ok(read_holder(&lock)?),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    })
    .await?
}

pub(crate) async fn read_record<T: DeserializeOwned>(file: &Path) -> Result<Option<T>, StateFailure> {
    match fs_err::tokio::read(file).await {
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        read => decode(|| StateLocation::File(file.to_owned()), Some(read?)),
    }
}

pub(crate) fn decode<T: DeserializeOwned>(at: impl FnOnce() -> StateLocation, bytes: Option<Vec<u8>>) -> Result<Option<T>, StateFailure> {
    let bytes = bytes.map(SecretSlice::from);
    decoded(at, bytes.as_ref().map(ExposeSecret::expose_secret))
}

pub(crate) fn encode(value: &impl Serialize) -> Result<SecretSlice<u8>, StateFailure> { Ok(serde_json::to_vec_pretty(value)?.into()) }

fn granted(lock: &Path, attempt: Result<(), TryLockError>) -> io::Result<bool> {
    match attempt {
        Err(TryLockError::Error(source)) => Err(named(lock, &source)),
        attempt => Ok(attempt.is_ok()),
    }
}

fn read_holder(lock: &Path) -> io::Result<Option<Holder>> { Ok(wire::read(&fs_err::read(lock)?).ok()) }

fn write_record(file: &Path, bytes: &SecretSlice<u8>) -> io::Result<()> {
    create_directory(file)?;
    unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false)
        .mode(0o600)
        .open(file)
        .and_then(|mut staged| staged.write_all(bytes.expose_secret()).and_then(|()| staged.commit()))
        .map_err(|source| named(file, &source))
}

fn create_directory(file: &Path) -> io::Result<()> {
    let folder = file.parent().unwrap_or(file);
    let missing = folder.ancestors().take_while(|ancestor| matches!(fs_err::exists(ancestor), Ok(false))).count();
    fs_err::create_dir_all(folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())
}

fn named(at: &Path, source: &io::Error) -> io::Error { io::Error::new(source.kind(), format!("`{}`: {source}", at.display())) }
