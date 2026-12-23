use std::fs::TryLockError;
use std::io::{self, Read, Write};
use std::path::{self, Path, PathBuf};
use std::sync::Arc;
use std::thread;

use secrecy::{ExposeSecret, SecretSlice};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::{self, JoinHandle};
use zirbana::decoding;
use zirbana::names::Name;

use crate::errors::{StateFailure, StateLocation, decoded, released};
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
            zirbana_filesystem::directories::create(lock.parent().unwrap_or(&lock))?;
            let mut held = fs_err::os::unix::fs::OpenOptionsExt::mode(fs_err::File::options().read(true).write(true).create(true).truncate(false), 0o600).open(&lock)?;
            while !granted(&lock, held.try_lock())? {
                if !granted(&lock, held.try_lock_shared())? {
                    return Err(StateFailure::FileHeld { holder: read_holder(&mut held)?.map(Box::new), at: lock });
                }
                held.unlock()?;
                thread::yield_now();
            }
            held.set_len(0)?;
            held.write_all(&holder)?;
            Ok(Self { file, held: Arc::new(held), writing: None })
        })
        .await?
    }

    pub(crate) async fn read<T: DeserializeOwned>(&mut self) -> Result<Option<T>, StateFailure> {
        self.settle().await?;
        read_record(&self.file).await
    }

    pub(crate) async fn replace(&mut self, bytes: SecretSlice<u8>, [prior, next]: [Option<Revision>; 2]) -> Result<(), StateFailure> {
        self.settle().await?;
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
        let cleared = self.held.set_len(0);
        let unlocked = self.held.unlock();
        released(written, unlocked.and(cleared).map_err(StateFailure::from), StateFailure::unreleased)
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
    let outcome = async {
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
    .await;
    released(outcome, held.release().await, StateFailure::unreleased)
}

pub(crate) fn archived(file: &Path, revision: Revision) -> PathBuf { file.with_extension("history").join(format!("{}.json", revision.id)) }

pub(crate) async fn observed_holder(lock: PathBuf) -> Result<Option<Holder>, StateFailure> {
    task::spawn_blocking(move || match fs_err::File::open(&lock) {
        Ok(file) if granted(&lock, file.try_lock_shared())? => Ok(None),
        Ok(mut file) => Ok(read_holder(&mut file)?),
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

fn read_holder(lock: &mut fs_err::File) -> io::Result<Option<Holder>> {
    let mut bytes = Vec::new();
    lock.read_to_end(&mut bytes)?;
    Ok(decoding::read(&bytes).ok())
}

fn write_record(file: &Path, bytes: &SecretSlice<u8>) -> io::Result<()> { zirbana_filesystem::replace(file, 0o600, bytes.expose_secret()).map_err(|source| named(file, &source)) }

fn named(at: &Path, source: &io::Error) -> io::Error { io::Error::new(source.kind(), format!("`{}`: {source}", at.display())) }
