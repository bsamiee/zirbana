use core::fmt;
use core::str::Utf8Error;
use std::io;
use std::path::PathBuf;

use hyper::StatusCode;
use nonempty_collections::NEVec;
use zirbana_types::Name;

use crate::{Holder, Lost, Unit};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(fmt = lost)]
    Lost(NEVec<Lost>),
    #[error("`{}` holds no record this engine reads", file.display())]
    Unread { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(
        "`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}: once that run has ended, `zirbana unlock {unit}` removes its lock",
        .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine
    )]
    Held { backend: Name, unit: Unit, holder: Box<Holder> },
    #[error("the lock of `{unit}` of backend `{backend}` is no longer the one this run wrote or read, so it is left in place")]
    Changed { backend: Name, unit: Unit },
    #[error("`{bucket}` answered {status} to a write under `If-None-Match: *`, so it holds no lock of a unit")]
    Unlocking { bucket: String, status: StatusCode },
    #[error("`{bucket}` answered a write or read of `{object}` with no `ETag` readable as text")]
    Untagged { bucket: String, object: String },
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
    #[error("`{bucket}` answered a listing that is not UTF-8")]
    Unicode { bucket: String, source: Utf8Error },
    #[error("`{bucket}` answered a listing this engine cannot read")]
    Listing { bucket: String, source: instant_xml::Error },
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

fn lost(instances: &NEVec<Lost>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    instances.iter().try_for_each(|Lost { instance, volume }| writeln!(formatter, "the store lacks a secret `{instance}` reads, and its volume `{volume}` may hold data written under it"))
}
