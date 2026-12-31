use core::{cmp::Reverse, error::Error, fmt, str::FromStr, time::Duration};
use std::io::{self, Read};
use std::{collections::HashMap, error::Report, path::Path, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::Compression;
use flate2::read::{DeflateDecoder, DeflateEncoder};
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_with::{DeserializeFromStr, SerializeDisplay, hex::Hex, serde_as};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, http::parse};

use crate::errors::RepositoryError;
use crate::stores::{Hold, Object};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD: &str = "archive";
const DESCRIPTION: &str = "description";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Subject {
    pub service: String,
    pub name: String,
}

impl Subject {
    pub(crate) fn object_prefix(&self) -> String { format!("{}/{}/", escape(&self.service), escape(&self.name)) }

    pub(crate) fn from_key(key: &str) -> Option<(Self, Uuid)> {
        let [service, name, id] = key.split('/').collect_array()?;
        let (subject, id) = (Self { service: unescape(service)?, name: unescape(name)? }, id.parse::<Uuid>().ok()?);
        (format!("{}{id}", subject.object_prefix()) == key).then_some((subject, id))
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}/{}", self.service, self.name) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Expiry {
    Scheduled,
    At(#[schemars(with = "String")] Timestamp),
    Never,
}

#[derive(Debug)]
#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every description")]
pub struct Capture<'archive, Description: ?Sized> {
    pub subject: &'archive Subject,
    pub id: Uuid,
    pub captured: Timestamp,
    pub expiry: Expiry,
    pub description: &'archive Description,
    pub file: &'archive Path,
    pub content_type: &'archive str = "application/octet-stream",
    pub retain_until: Option<Timestamp> = None,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub subject: Subject,
    pub id: Uuid,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub expiry: Expiry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub bytes: u64,
    #[schemars(with = "String")]
    #[serde_as(as = "Hex")]
    pub sha256: [u8; 32],
    pub hold: Option<Hold>,
    pub description: Value,
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Record {
    captured: Timestamp,
    expiry: Expiry,
    #[serde_as(as = "Hex")]
    sha256: [u8; 32],
}

impl Archive {
    pub const fn capture_order(&self) -> (Timestamp, Uuid) { (self.captured, self.id) }

    pub fn started(&self) -> Timestamp {
        let stamped = self.id.get_timestamp().and_then(|stamp| {
            let (seconds, nanos) = stamp.to_unix();
            Timestamp::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos)).ok()
        });
        stamped.unwrap_or(self.captured)
    }

    pub fn is_same_copy(&self, other: &Self) -> bool { *self == Self { hold: self.hold, ..other.clone() } }

    pub fn read_description<'archive, Description: Deserialize<'archive>>(&'archive self) -> Result<Description, RepositoryError> {
        serde_path_to_error::deserialize(&self.description).map_err(|source| RepositoryError::Description { subject: self.subject.clone(), id: self.id, source })
    }

    pub(crate) fn metadata(&self) -> io::Result<HashMap<String, String>> {
        let record = Record { captured: self.captured, expiry: self.expiry, sha256: self.sha256 };
        let description = contents(DeflateEncoder::new(&*serde_json::to_vec(&self.description)?, Compression::best()))?;
        Ok(HashMap::from([(RECORD.to_owned(), serde_json::to_string(&record)?), (DESCRIPTION.to_owned(), STANDARD.encode(description))]))
    }

    pub(crate) fn from_object(subject: Subject, id: Uuid, Object { version, bytes, metadata, hold }: Object) -> Result<Self, RepositoryError> {
        let field = |name: &str| metadata.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map_or_default(|(_, text)| text.as_str());
        let decode = || {
            let record = parse::<Record>(field(RECORD).as_bytes())?;
            let description = parse::<Value>(&contents(DeflateDecoder::new(&*STANDARD.decode(field(DESCRIPTION))?))?)?;
            Ok::<_, Box<dyn Error + Send + Sync>>((record, description))
        };
        match decode() {
            Ok((Record { captured, expiry, sha256 }, description)) => Ok(Self { subject, id, captured, expiry, version, bytes, sha256, hold, description }),
            Err(reason) => Err(Unread { subject, id, version, defect: Defect::Malformed { bytes, hold, reason: reason.into() } }.into()),
        }
    }
}

// --- [SELECTION]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String", description = "Archive UUID or UUID@VERSION")]
pub struct ArchiveId {
    pub id: Uuid,
    pub version: Option<String>,
}

impl ArchiveId {
    pub fn selects(&self, archive: &Archive) -> bool { self.overlaps(&archive.into()) }

    pub(crate) fn overlaps(&self, other: &Self) -> bool { self.id == other.id && self.version.as_ref().zip(other.version.as_ref()).is_none_or(|(version, other)| version == other) }
}

impl From<Uuid> for ArchiveId {
    fn from(id: Uuid) -> Self { Self { id, version: None } }
}

impl From<&Archive> for ArchiveId {
    fn from(Archive { id, version, .. }: &Archive) -> Self { Self { id: *id, version: version.clone() } }
}

impl From<&Unread> for ArchiveId {
    fn from(Unread { id, version, .. }: &Unread) -> Self { Self { id: *id, version: version.clone() } }
}

impl fmt::Display for ArchiveId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.id)?;
        self.version.iter().try_for_each(|version| write!(formatter, "@{version}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` names no archive. Expected UUID or UUID@VERSION")]
pub struct InvalidArchiveId(String);

impl FromStr for ArchiveId {
    type Err = InvalidArchiveId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (id, version) = text.split_once('@').map_or((text, None), |(id, version)| (id, Some(version.to_owned())));
        let id = id.parse().ok().filter(|_| version.as_deref() != Some(""));
        id.map(|id| Self { id, version }).ok_or_else(|| InvalidArchiveId(text.to_owned()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String", description = "Archive UUID, UUID@VERSION or latest")]
pub enum Selection {
    #[default]
    Latest,
    Exact(ArchiveId),
}

impl Selection {
    pub fn selects(&self, archive: &Archive) -> bool {
        match self {
            Self::Latest => true,
            Self::Exact(selected) => selected.selects(archive),
        }
    }
}

impl FromStr for Selection {
    type Err = InvalidArchiveId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "latest" => Ok(Self::Latest),
            exact => exact.parse().map(Self::Exact),
        }
    }
}

// --- [LISTINGS]

#[derive(Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Listing {
    pub archives: Vec<Archive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
}

impl Listing {
    pub fn latest(self, eligible: impl Fn(&Archive) -> bool) -> Result<Option<Archive>, RepositoryError> {
        let Self { archives, unread } = self;
        unread.into_iter().next().map_or_else(|| Ok(archives.into_iter().find(eligible)), |unread| Err(unread.into()))
    }
}

impl FromIterator<Result<Archive, Unread>> for Listing {
    fn from_iter<Objects: IntoIterator<Item = Result<Archive, Unread>>>(objects: Objects) -> Self {
        let (mut archives, unread): (Vec<_>, _) = objects.into_iter().partition_result();
        archives.sort_by_key(|archive: &Archive| Reverse(archive.capture_order()));
        Self { archives, unread }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error, schemars::JsonSchema)]
#[error("cannot read the archive for `{subject}` ({id}{}), as {defect}", .version.as_ref().map_or_default(|version| format!("@{version}")))]
pub struct Unread {
    pub subject: Subject,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub defect: Defect,
}

#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Defect {
    #[error("its metadata is missing or in another form: {reason}")]
    Malformed {
        bytes: u64,
        hold: Option<Hold>,
        #[serde(serialize_with = "serialize_error", deserialize_with = "deserialize_error")]
        #[schemars(with = "String")]
        reason: Arc<dyn Error + Send + Sync>,
    },
    #[error("the store refuses to describe it: {}. Check what the login may read, as the archive can be whole", Report::new(.refusal))]
    Undescribed {
        #[serde(serialize_with = "serialize_error", deserialize_with = "deserialize_error")]
        #[schemars(with = "String")]
        refusal: Arc<dyn Error + Send + Sync>,
    },
}

impl Defect {
    pub(crate) fn undescribed(refusal: ProviderError) -> Result<Self, ProviderError> {
        let is_transient = |status: StatusCode| matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS);
        let is_refused = refusal.status().is_some_and(|status| status.is_client_error() && !is_transient(status));
        if is_refused || matches!(refusal, ProviderError::Unusable { .. }) { Ok(Self::Undescribed { refusal: Arc::new(refusal) }) } else { Err(refusal) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn escape(text: &str) -> String {
    const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_');
    utf8_percent_encode(text, ESCAPED).to_string().replace('%', "=")
}

fn unescape(text: &str) -> Option<String> { String::from_utf8(percent_decode_str(&text.replace('=', "%")).collect()).ok() }

fn contents(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    reader.read_to_end(&mut contents).map(|_| contents)
}

fn serialize_error<S: Serializer>(error: &Arc<dyn Error + Send + Sync>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }

fn deserialize_error<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Arc<dyn Error + Send + Sync>, D::Error> {
    String::deserialize(deserializer).map(|message| Box::<dyn Error + Send + Sync>::from(message).into())
}
