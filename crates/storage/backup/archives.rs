use core::{cmp::Reverse, fmt, str::FromStr, time::Duration};
use std::{error::Report, io, path::Path};

use base64::{engine::general_purpose::STANDARD, read::DecoderReader, write::EncoderStringWriter};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DeserializeFromStr, SerializeDisplay, hex::Hex, serde_as};
use uuid::Uuid;

use crate::errors::RepositoryError;
use crate::stores::{Hold, Object};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Subject {
    pub service: String,
    pub name: String,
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
    pub id: ArchiveId,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub expiry: Expiry,
    pub bytes: u64,
    #[schemars(with = "String")]
    #[serde_as(as = "Hex")]
    pub sha256: [u8; 32],
    pub hold: Option<Hold>,
    pub description: Value,
}

impl Archive {
    pub const fn capture_order(&self) -> (Timestamp, Uuid) { (self.captured, self.id.uuid) }

    pub fn started(&self) -> Timestamp {
        let stamped = self.id.uuid.get_timestamp().and_then(|stamp| {
            let (seconds, nanos) = stamp.to_unix();
            Timestamp::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos)).ok()
        });
        stamped.unwrap_or(self.captured)
    }

    pub fn is_same_copy(&self, other: &Self) -> bool { *self == Self { hold: self.hold, ..other.clone() } }

    pub fn read_description<'archive, Description: Deserialize<'archive>>(&'archive self) -> Result<Description, RepositoryError> {
        serde_path_to_error::deserialize(&self.description).map_err(|source| RepositoryError::Description { subject: self.subject.clone(), id: self.id.uuid, source })
    }

    pub(crate) fn record(&self) -> io::Result<String> {
        let mut record = DeflateEncoder::new(EncoderStringWriter::new(&STANDARD), Compression::best());
        serde_json::to_writer(&mut record, self)?;
        Ok(record.finish()?.into_inner())
    }

    pub(crate) fn from_object(subject: Subject, uuid: Uuid, Object { version, bytes, record, hold }: Object) -> Result<Self, RepositoryError> {
        let (id, record) = (ArchiveId { uuid, version }, record.unwrap_or_default());
        let mut reader = serde_json::Deserializer::from_reader(DeflateDecoder::new(DecoderReader::new(record.as_bytes(), &STANDARD)));
        match serde_path_to_error::deserialize::<_, Self>(&mut reader) {
            Ok(archive) => Ok(Self { subject, id, bytes, hold, ..archive }),
            Err(malformed) => Err(Unread { subject, id, bytes: Some(bytes), hold, reason: format!("its metadata is missing or in another form: {}", Report::new(malformed)) }.into()),
        }
    }
}

// --- [SELECTION]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String", description = "Archive UUID or UUID@VERSION")]
pub struct ArchiveId {
    pub uuid: Uuid,
    pub version: Option<String>,
}

impl ArchiveId {
    pub fn selects(&self, other: &Self) -> bool { self.uuid == other.uuid && self.version.as_ref().zip(other.version.as_ref()).is_none_or(|(version, other)| version == other) }
}

impl From<Uuid> for ArchiveId {
    fn from(uuid: Uuid) -> Self { Self { uuid, version: None } }
}

impl fmt::Display for ArchiveId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.uuid)?;
        self.version.iter().try_for_each(|version| write!(formatter, "@{version}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` names no archive. Expected UUID or UUID@VERSION")]
pub struct InvalidArchiveId(String);

impl FromStr for ArchiveId {
    type Err = InvalidArchiveId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (uuid, version) = text.split_once('@').map_or((text, None), |(uuid, version)| (uuid, Some(version.to_owned())));
        let uuid = uuid.parse().ok().filter(|_| version.as_deref() != Some(""));
        uuid.map(|uuid| Self { uuid, version }).ok_or_else(|| InvalidArchiveId(text.to_owned()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[schemars(with = "String", description = "Archive UUID, UUID@VERSION or latest")]
pub enum Selection {
    #[default]
    #[display("latest")]
    Latest,
    #[from(ArchiveId, Uuid)]
    Exact(ArchiveId),
}

impl Selection {
    pub fn selects(&self, archive: &ArchiveId) -> bool {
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
#[error("cannot read the archive for `{subject}` ({id}), as {reason}")]
pub struct Unread {
    pub subject: Subject,
    pub id: ArchiveId,
    pub bytes: Option<u64>,
    pub hold: Option<Hold>,
    pub reason: String,
}
