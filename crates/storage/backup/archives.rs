use core::fmt;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_path_to_error::Track;
use uuid::Uuid;
use zirbana_object_storage::transfers::DownloadedObject;

use crate::errors::RepositoryError;
use crate::stores::Object;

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
    pub(crate) const fn new(subject: Subject, id: Uuid, object: &Object) -> Self { Self { subject, id, stored: object.stored, bytes: object.bytes } }
}

impl ArchiveFormat {
    pub(crate) fn decode<M: DeserializeOwned>(&self, key: &str, DownloadedObject { content_type, metadata }: &DownloadedObject) -> Result<Option<(M, String)>, RepositoryError> {
        let stated = metadata.get(self.metadata_name).zip(metadata.get(DIGEST)).filter(|_| content_type.as_deref() == Some(self.content_type));
        let Some((text, digest)) = stated else { return Ok(None) };
        let failed = |source| RepositoryError::Metadata { key: key.to_owned(), source };
        let mut json = serde_json::Deserializer::from_str(text);
        let decoded = serde_path_to_error::deserialize(&mut json).map_err(failed)?;
        json.end().map_err(|source| failed(serde_path_to_error::Error::new(Track::new().path(), source)))?;
        Ok(Some((decoded, digest.clone())))
    }
}
