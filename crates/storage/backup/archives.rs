use core::fmt;
use std::borrow::Cow;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::http::parse;
use zirbana_object_storage::transfers::DownloadedObject;

use crate::errors::RepositoryError;
use crate::stores::Object;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DIGEST: &str = "sha256";

const ENCODED: char = '=';

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Subject {
    pub service: String,
    pub name: String,
}

impl fmt::Display for Subject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}.{}", self.service, self.name) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub subject: Subject,
    pub id: Uuid,
    pub stored: Timestamp,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFormat {
    pub content_type: &'static str,
    pub metadata_name: &'static str,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subject {
    pub(crate) fn path(&self) -> String { format!("{}/{}/", segment(&self.service), hex::encode(&self.name)) }

    pub(crate) fn from_key(key: &str) -> Option<(Self, Uuid)> {
        let (service, rest) = key.split_once('/')?;
        let (name, id) = rest.split_once('/')?;
        let decoded = |encoded| String::from_utf8(hex::decode(encoded).ok()?).ok();
        let stated = service.strip_prefix(ENCODED).map_or_else(|| Some(service.to_owned()), decoded)?;
        let subject = Self { service: stated, name: decoded(name)? };
        let archive = id.parse::<Uuid>().ok()?;
        (archive.hyphenated().to_string() == id && hex::encode(&subject.name) == name && segment(&subject.service) == service).then_some((subject, archive))
    }
}

fn segment(service: &str) -> Cow<'_, str> {
    let is_plain = !matches!(service, "" | "." | "..") && service.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if is_plain { Cow::Borrowed(service) } else { Cow::Owned(format!("{ENCODED}{}", hex::encode(service))) }
}

impl Archive {
    pub(crate) const fn new(subject: Subject, id: Uuid, object: &Object) -> Self { Self { subject, id, stored: object.stored, bytes: object.bytes } }
}

impl ArchiveFormat {
    pub(crate) fn decode<M: DeserializeOwned>(&self, key: &str, DownloadedObject { content_type, metadata }: &DownloadedObject) -> Result<Option<(M, String)>, RepositoryError> {
        let stated = metadata.get(self.metadata_name).zip(metadata.get(DIGEST)).filter(|_| content_type.as_deref() == Some(self.content_type));
        let Some((text, digest)) = stated else { return Ok(None) };
        parse(text.as_bytes()).map(|decoded| Some((decoded, digest.clone()))).map_err(|source| RepositoryError::Metadata { key: key.to_owned(), source })
    }
}
