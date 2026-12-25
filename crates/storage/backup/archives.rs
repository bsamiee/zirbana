use core::fmt::{self, Write};
use std::borrow::Cow;
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use itertools::Either;
use jiff::Timestamp;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::http::parse;

use crate::errors::RepositoryError;
use crate::stores::{Hold, Object};

// --- [VALUES] --------------------------------------------------------------------------

const DIGEST: &str = "sha256";

const CAPTURED: &str = "captured";

const SCHEDULED: &str = "scheduled";

const CONTENT_TYPE: &str = "content-type";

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub subject: Subject,
    pub id: Uuid,
    pub captured: Timestamp,
    pub is_scheduled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub bytes: u64,
    pub sha256: String,
    pub hold: Option<Hold>,
    pub description: Value,
}

#[derive(Debug, Clone, Serialize, thiserror::Error)]
#[error("cannot read the archive for `{subject}` ({id}), as {defect}")]
pub struct Unread {
    pub subject: Subject,
    pub id: Uuid,
    #[serde(flatten)]
    pub defect: Defect,
}

#[derive(Debug, Clone, Serialize, thiserror::Error)]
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
        #[serde(serialize_with = "reported")]
        refusal: Arc<ProviderError>,
    },
}

fn reported<S: Serializer>(refusal: &Arc<ProviderError>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(refusal)) }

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
        let (subject, id) = (Self { service: stated, name: decoded(name)? }, id.parse::<Uuid>().ok()?);
        (format!("{}{id}", subject.path()) == key).then_some((subject, id))
    }
}

fn segment(service: &str) -> Cow<'_, str> {
    let is_plain = !matches!(service, "" | "." | "..") && service.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if is_plain { Cow::Borrowed(service) } else { Cow::Owned(format!("{ENCODED}{}", hex::encode(service))) }
}

impl Archive {
    pub(crate) const fn order(&self) -> (Timestamp, Uuid) { (self.captured, self.id) }

    pub fn read_description<'archive, Description: Deserialize<'archive>>(&'archive self) -> Result<Description, RepositoryError> {
        serde_path_to_error::deserialize(&self.description).map_err(|source| RepositoryError::Description { subject: self.subject.clone(), id: self.id, source })
    }
}

impl ArchiveFormat {
    pub(crate) fn fields(&self, Archive { captured, is_scheduled, sha256, .. }: &Archive, description: String) -> [(&'static str, String); 4] {
        [(self.metadata_name, description), (DIGEST, sha256.clone()), (CAPTURED, captured.to_string()), (SCHEDULED, is_scheduled.to_string())]
    }

    pub(crate) fn read(&self, subject: &Subject, id: Uuid, Object { version, bytes, content_type, metadata, hold }: Object) -> Either<Archive, Unread> {
        let subject = subject.clone();
        let stated = |name: &str| metadata.iter().find(|(held, _)| held.eq_ignore_ascii_case(name)).map(|(_, value)| value);
        let fields = || {
            (content_type.as_deref() == Some(self.content_type)).ok_or(CONTENT_TYPE)?;
            let captured = stated(CAPTURED).and_then(|text| text.parse().ok()).ok_or(CAPTURED)?;
            let is_scheduled = stated(SCHEDULED).and_then(|text| text.parse().ok()).ok_or(SCHEDULED)?;
            let description = stated(self.metadata_name).and_then(|text| parse(text.as_bytes()).ok()).ok_or(self.metadata_name)?;
            Ok((captured, is_scheduled, stated(DIGEST).cloned().ok_or(DIGEST)?, description))
        };
        match fields() {
            Ok((captured, is_scheduled, sha256, description)) => Either::Left(Archive { subject, id, captured, is_scheduled, version, bytes, sha256, hold, description }),
            Err(field) => Either::Right(Unread { subject, id, defect: Defect::Field { version, bytes, hold, field } }),
        }
    }
}

pub(crate) fn encode(description: &(impl Serialize + ?Sized)) -> Result<(String, Value), serde_path_to_error::Error<serde_json::Error>> {
    let json = serde_path_to_error::serialize(description, serde_json::value::Serializer)?.to_string();
    let ascii = fmt::from_fn(|line| {
        json.chars().try_for_each(|character| match character {
            ' '..='~' => line.write_char(character),
            _ => character.encode_utf16(&mut [0; 2]).iter().try_for_each(|unit| write!(line, "\\u{unit:04x}")),
        })
    });
    let text = ascii.to_string();
    parse(text.as_bytes()).map(|stated| (text, stated))
}
