use core::fmt;
use std::collections::HashMap;

use aws_sdk_s3::primitives::DateTime;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_path_to_error::Track;
use uuid::Uuid;

use crate::errors::RepositoryError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DIGEST: &str = "sha256";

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
pub struct Archive<S = Subject> {
    pub subject: S,
    pub id: Uuid,
    pub stored: Timestamp,
    pub bytes: u64,
}

impl<S> Archive<S> {
    pub fn map<T>(self, describe: impl FnOnce(S) -> T) -> Archive<T> {
        let Self { subject, id, stored, bytes } = self;
        Archive { subject: describe(subject), id, stored, bytes }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFormat {
    pub content_type: &'static str,
    pub metadata_name: &'static str,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subject {
    pub(crate) fn path(&self) -> String { format!("{}/{}/", self.service, hex::encode(&self.name)) }

    pub(crate) fn from_key(key: &str) -> Option<(Self, Uuid)> {
        let (service, rest) = key.split_once('/')?;
        let (name, id) = rest.split_once('/')?;
        let subject = Self { service: service.to_owned(), name: String::from_utf8(hex::decode(name).ok()?).ok()? };
        let archive = id.parse::<Uuid>().ok()?;
        (archive.hyphenated().to_string() == id && hex::encode(&subject.name) == name).then_some((subject, archive))
    }
}

impl Archive {
    pub(crate) fn new(subject: &Subject, id: Uuid, modified: Option<&DateTime>, bytes: Option<i64>) -> Result<Self, RepositoryError> {
        modified
            .and_then(timestamp)
            .zip(bytes.and_then(|bytes| u64::try_from(bytes).ok()))
            .map(|(stored, bytes)| Self { subject: subject.clone(), id, stored, bytes })
            .ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id })
    }
}

pub(crate) fn timestamp(date: &DateTime) -> Option<Timestamp> { Timestamp::new(date.secs(), date.subsec_nanos().cast_signed()).ok() }

impl ArchiveFormat {
    pub(crate) fn decode<M: DeserializeOwned>(&self, key: &str, content_type: Option<&str>, fields: Option<&HashMap<String, String>>) -> Result<Option<(M, String)>, RepositoryError> {
        let stated = fields.filter(|_| content_type == Some(self.content_type)).and_then(|fields| fields.get(self.metadata_name).zip(fields.get(DIGEST)));
        let Some((text, digest)) = stated else { return Ok(None) };
        let failed = |source| RepositoryError::Metadata { key: key.to_owned(), source };
        let mut json = serde_json::Deserializer::from_str(text);
        let decoded = serde_path_to_error::deserialize(&mut json).map_err(failed)?;
        json.end().map_err(|source| failed(serde_path_to_error::Error::new(Track::new().path(), source)))?;
        Ok(Some((decoded, digest.clone())))
    }
}
