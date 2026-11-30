use core::fmt;
use core::str::Utf8Error;
use std::io;
use std::path::PathBuf;

use hyper::StatusCode;
use hyper::header::InvalidHeaderValue;
use nonempty_collections::NEVec;
use zirbana_document::Name;
use zirbana_plan::StateUnit;

use crate::{Exchange, Holder, Lost};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Stored {
    #[display("`{}`", _0.display())]
    File(PathBuf),
    #[display("`{object}` of `{bucket}`")]
    Object { bucket: String, object: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(fmt = lost)]
    Lost(NEVec<Lost>),
    #[error("{at} holds no record this engine reads")]
    Unread { at: Stored, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}", .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine)]
    Held { backend: Name, unit: StateUnit, holder: Box<Holder> },
    #[error("the lock of `{unit}` of backend `{backend}` is no longer the one this run wrote or read, so it is left in place")]
    Changed { backend: Name, unit: StateUnit },
    #[error("`{bucket}` answered 501 to a write under `If-None-Match: *`, so it holds no lock of a unit")]
    Unconditional { bucket: String },
    #[error("`{bucket}` answered a write or read of `{object}` with no `ETag` readable as text")]
    Untagged { bucket: String, object: String },
    #[error("`{bucket}` answered {status} to `{method} {object}`: {body}")]
    Answered { bucket: String, method: &'static str, object: String, status: StatusCode, body: String },
    #[error("`{method} {object}` of `{bucket}` failed")]
    Exchanged { bucket: String, method: &'static str, object: String, source: Exchange },
    #[error("the Cloudflare token is no text an `Authorization` header holds")]
    Token(#[source] InvalidHeaderValue),
    #[error("Cloudflare's `GET {call}` failed")]
    Called { call: String, source: Exchange },
    #[error("Cloudflare answered {status} to `GET {call}`: {}", .reasons.join("; "))]
    Cloudflare { call: String, status: StatusCode, reasons: Vec<String> },
    #[error("Cloudflare answered `GET {call}` with nothing this engine reads")]
    Undecoded { call: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the token reaches {count} accounts of Cloudflare, where the store's bucket sits in the one account it reaches")]
    Accounts { count: usize },
    #[error("`{bucket}` names no bucket this engine reaches")]
    Bucket { bucket: String, source: rusty_s3::BucketError },
    #[error("`{bucket}` answered a listing that is not UTF-8")]
    Unicode { bucket: String, source: Utf8Error },
    #[error("`{bucket}` answered a listing this engine cannot read")]
    Listing { bucket: String, source: instant_xml::Error },
    #[error("`{object}` is not sealed to the root key")]
    Sealed { object: String, source: age::DecryptError },
    #[error("could not seal an object to the root key")]
    Seal(#[from] age::EncryptError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn lost(instances: &NEVec<Lost>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    instances.iter().try_for_each(|Lost { instance, volume }| writeln!(formatter, "the store lacks a secret `{instance}` reads, and its volume `{volume}` may hold data written under it"))
}
