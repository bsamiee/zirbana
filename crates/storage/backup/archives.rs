use core::fmt;
use std::{collections::HashMap, error::Report, path::Path, sync::Arc};

use itertools::Itertools;
use jiff::Timestamp;
use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, http::parse};

use crate::repository::RepositoryError;
use crate::stores::{Hold, ObjectMetadata};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Subject {
    pub service: String,
    pub name: String,
}

impl Subject {
    pub(crate) fn object_prefix(&self) -> String {
        const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_');
        format!("{}/{}/", utf8_percent_encode(&self.service, ESCAPED), utf8_percent_encode(&self.name, ESCAPED)).replace('%', "=")
    }

    pub(crate) fn from_key(key: &str) -> Option<(Self, Uuid)> {
        let [service, name, id] = key.split('/').collect_array()?;
        let decode = |part: &str| String::from_utf8(percent_decode_str(&part.replace('=', "%")).collect()).ok();
        let (subject, id) = (Self { service: decode(service)?, name: decode(name)? }, id.parse::<Uuid>().ok()?);
        (format!("{}{id}", subject.object_prefix()) == key).then_some((subject, id))
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}.{}", self.service, self.name) }
}

#[derive(Debug)]
pub struct Capture<'archive, Description: ?Sized> {
    pub subject: &'archive Subject,
    pub id: Uuid,
    pub captured: Timestamp,
    pub is_scheduled: bool,
    pub description: &'archive Description,
    pub file: &'archive Path,
    pub retain_until: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub subject: Subject,
    pub id: Uuid,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub is_scheduled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub bytes: u64,
    pub sha256: String,
    pub hold: Option<Hold>,
    pub description: Value,
}

impl Archive {
    pub(crate) const fn capture_order(&self) -> (Timestamp, Uuid) { (self.captured, self.id) }

    #[must_use]
    pub fn same_capture(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.id == other.id
            && self.captured == other.captured
            && self.is_scheduled == other.is_scheduled
            && self.sha256 == other.sha256
            && self.bytes == other.bytes
            && self.description == other.description
    }

    pub(crate) fn revision(&self) -> Uuid { Self::version_id(self.id, self.version.as_deref()) }

    pub(crate) fn version_id(id: Uuid, version: Option<&str>) -> Uuid { version.map_or(id, |version| Uuid::new_v5(&id, version.as_bytes())) }

    pub fn read_description<'archive, Description: Deserialize<'archive>>(&'archive self) -> Result<Description, RepositoryError> {
        serde_path_to_error::deserialize(&self.description).map_err(|source| RepositoryError::Description { subject: self.subject.clone(), id: self.id, source })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFormat {
    pub content_type: &'static str,
    pub metadata_name: &'static str,
}

impl ArchiveFormat {
    pub(crate) fn encode_metadata(&self, Archive { captured, is_scheduled, sha256, description, .. }: &Archive) -> [(&'static str, String); 4] {
        const ESCAPED: &AsciiSet = &CONTROLS.add(b'%');
        [
            (self.metadata_name, utf8_percent_encode(&description.to_string(), ESCAPED).to_string()),
            ("sha256", sha256.clone()),
            ("captured", captured.to_string()),
            ("scheduled", is_scheduled.to_string()),
        ]
    }

    pub(crate) fn decode_metadata(&self, subject: &Subject, id: Uuid, ObjectMetadata { version, bytes, content_type, metadata, hold }: ObjectMetadata) -> Result<Archive, RepositoryError> {
        let subject = subject.clone();
        let fields = || {
            (content_type.as_deref() == Some(self.content_type)).ok_or("content-type")?;
            let captured = metadata_field(&metadata, "captured", |text| text.parse().ok())?;
            let is_scheduled = metadata_field(&metadata, "scheduled", |text| text.parse().ok())?;
            let description = metadata_field(&metadata, self.metadata_name, |text| parse(&percent_decode_str(text).collect::<Vec<_>>()).ok())?;
            let sha256 = metadata_field(&metadata, "sha256", |text| (text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase()))?;
            Ok((captured, is_scheduled, sha256, description))
        };
        match fields() {
            Ok((captured, is_scheduled, sha256, description)) => Ok(Archive { subject, id, captured, is_scheduled, version, bytes, sha256, hold, description }),
            Err(field) => Err(RepositoryError::Unread(Box::new(Unread { subject, id, defect: Defect::Field { version, bytes, hold, field } }))),
        }
    }
}

#[derive(Debug, Clone, Serialize, thiserror::Error, schemars::JsonSchema)]
#[error("cannot read the archive for `{subject}` ({id}{}), as {defect}", .defect.version().map_or_default(|version| format!("@{version}")))]
pub struct Unread {
    pub subject: Subject,
    pub id: Uuid,
    #[serde(flatten)]
    pub defect: Defect,
}

#[derive(Debug, Clone, Serialize, thiserror::Error, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Defect {
    #[error("its {field} is missing or in another form")]
    Field {
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        bytes: u64,
        hold: Option<Hold>,
        field: &'static str,
    },
    #[error("the store refuses to describe it: {}. Check what the login may read, as the archive can be whole", Report::new(.refusal))]
    Undescribed {
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(serialize_with = "serialize_refusal")]
        #[schemars(with = "String")]
        refusal: Arc<ProviderError>,
    },
}

impl Defect {
    fn version(&self) -> Option<&str> {
        match self {
            Self::Field { version, .. } | Self::Undescribed { version, .. } => version.as_deref(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn serialize_refusal<S: Serializer>(refusal: &Arc<ProviderError>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(refusal)) }

fn metadata_field<T>(metadata: &HashMap<String, String>, name: &'static str, decode: impl FnOnce(&str) -> Option<T>) -> Result<T, &'static str> {
    metadata.iter().find(|(field, _)| field.eq_ignore_ascii_case(name)).and_then(|(_, text)| decode(text)).ok_or(name)
}
