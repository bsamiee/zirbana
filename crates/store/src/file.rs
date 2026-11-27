use core::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use hyper::StatusCode;
use nonempty_collections::NEVec;
use tempfile::NamedTempFile;
use tokio::task;
use zirbana_types::{Name, read};

use crate::{Holder, Lost, Record, Unit};

const STORE: &str = "store";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}", fmt::from_fn(|formatter| .0.iter().try_for_each(|Lost { instance, volume }| {
        writeln!(formatter, "the store lacks a secret `{instance}` reads, and its volume `{volume}` may hold data written under it")
    })))]
    Lost(NEVec<Lost>),
    #[error("`{}` holds no record this engine reads", file.display())]
    Unread { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(
        "`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}",
        .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine
    )]
    Held { backend: Name, unit: Unit, holder: Box<Holder> },
    #[error("`{bucket}` answered {status} to a write under `If-None-Match: *`, so it holds no lock of a unit")]
    Unlocking { bucket: String, status: StatusCode },
    #[error("`{bucket}` answered {status} to `{method} {object}`: {body}")]
    Answered { bucket: String, method: &'static str, object: String, status: StatusCode, body: String },
    #[error("Cloudflare answered {status} to `GET {call}`: {}", .reasons.join("; "))]
    Cloudflare { call: String, status: StatusCode, reasons: Vec<String> },
    #[error("the token reaches {count} accounts of Cloudflare, where the store's bucket sits in the one account it reaches")]
    Accounts { count: usize },
    #[error("`{bucket}` names no bucket this engine reaches")]
    Bucket { bucket: String, source: rusty_s3::BucketError },
    #[error("`{at}` holds nothing this engine reads")]
    Unreadable { at: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{bucket}` answered a listing this engine cannot read")]
    Listing { bucket: String, source: quick_xml::DeError },
    #[error("`{object}` is not sealed to the root key")]
    Sealed { object: String, source: age::DecryptError },
    #[error("could not seal an object to the root key")]
    Seal(#[from] age::EncryptError),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[must_use]
pub fn files(folder: &Path, backend: &Name) -> [PathBuf; 2] { ["json", "lock"].map(|extension| folder.join(STORE).join(format!("{backend}.{extension}"))) }

pub async fn updated<F>(folder: &Path, backend: &Name, change: F) -> Result<Record, StoreError>
where F: FnOnce(&Record) -> Result<Record, StoreError> + Send + 'static {
    let (store, [file, lock]) = (folder.join(STORE), files(folder, backend));
    let kept = task::spawn_blocking(move || {
        let made = store.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).collect::<io::Result<Vec<_>>>()?.len();
        fs_err::create_dir_all(&store)?;
        store.ancestors().skip(1).take(made).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
        let held = fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(lock)?;
        held.lock()?;
        let record = match fs_err::read(&file) {
            Ok(bytes) => read(&bytes).map_err(|source| StoreError::Unread { file: file.clone(), source })?,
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
