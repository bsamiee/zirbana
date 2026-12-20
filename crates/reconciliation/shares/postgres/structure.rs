use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_document::error::By;

use crate::error::SharesError;

// --- [DECLARATION] ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Declaration<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    pub allow: &'files [String],
}

impl<'files> Declaration<'files> {
    pub fn ordered(self) -> impl Iterator<Item = Result<(&'files PathBuf, &'files Vec<u8>), (&'files PathBuf, By)>> {
        self.files.iter().filter(|(path, _)| sql(path)).map(|(path, bytes)| match (path.extension(), path.parent()) {
            (Some(extension), Some(parent)) if extension == OsStr::new("sql") && parent == Path::new("") => Ok((path, bytes)),
            (Some(extension), _) if extension == OsStr::new("sql") => Err((path, By::Nested)),
            _ => Err((path, By::Cased)),
        })
    }

    #[must_use]
    pub fn digest(self) -> String { structure_hash(self.files.iter().filter(|(path, _)| sql(path)).flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()])) }
}

#[must_use]
pub fn sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }

#[must_use]
pub fn structure_hash<'piece>(pieces: impl IntoIterator<Item = &'piece [u8]>) -> String {
    let digest = pieces.into_iter().fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, SharesError> {
    let root = folder.to_owned();
    let walked = move || {
        ignore::WalkBuilder::new(&root)
            .standard_filters(false)
            .follow_links(true)
            .build()
            .map(|entry| entry.map_err(|source| SharesError::Folder { folder: root.clone(), source }))
            .filter_ok(|entry| entry.file_type().is_some_and(|kind| kind.is_file()) && sql(entry.path()))
            .map(|entry| {
                let entry = entry?;
                let file = entry.path();
                let relative = file.strip_prefix(&root).map_err(io::Error::other)?.to_path_buf();
                Ok((relative, fs_err::read(file)?))
            })
            .collect()
    };
    tokio::task::spawn_blocking(walked).await.map_err(io::Error::from)?
}

// --- [PLAN] ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Structure {
    Declared { files: Vec<(PathBuf, Vec<u8>)>, allow: Vec<String> },
    Planned(Vec<SchemaPlan>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Create,
    Alter,
    Drop,
    Recreate,
    Attach,
    Detach,
    Inherit,
    NoInherit,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Change {
    #[serde(rename = "type", default)]
    object: String,
    operation: Option<Action>,
    #[serde(default)]
    path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, strum::EnumString, strum::Display)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum SchemaRisk {
    DropSchema,
    DropTable,
    DropColumn,
    DropSequence,
    DropType,
    AlterColumnType,
    RestartSequence,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{kind} at {path}")]
pub struct SchemaHazard {
    pub kind: SchemaRisk,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Group {
    steps: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Fingerprint {
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct NativePlan {
    source_fingerprint: Fingerprint,
    groups: Option<Vec<Group>>,
    hazards: Vec<SchemaHazard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaPlan {
    pub schema: String,
    #[serde(flatten)]
    observed: NativePlan,
    #[serde(skip)]
    native: Vec<u8>,
}

impl SchemaPlan {
    pub fn decode(schema: String, native: Vec<u8>) -> Result<Option<Self>, serde_path_to_error::Error<serde_json::Error>> {
        let observed: NativePlan = zirbana_document::wire::read(&native)?;
        Ok(observed.groups.as_ref().is_some_and(|groups| groups.iter().any(|group| !group.steps.is_empty())).then_some(Self { schema, observed, native }))
    }

    #[must_use]
    pub fn native(&self) -> &[u8] { &self.native }

    pub fn hazards(&self) -> impl Iterator<Item = &SchemaHazard> { self.observed.hazards.iter() }

    pub fn removals(&self) -> impl Iterator<Item = &str> {
        let dependent = self
            .observed
            .groups
            .iter()
            .flatten()
            .flat_map(|group| &group.steps)
            .filter(|step| matches!(step.operation, Some(Action::Drop | Action::Recreate)) && matches!(step.object.as_str(), "table" | "view" | "materialized_view" | "sequence"));
        dependent.map(|step| step.path.as_str()).chain(self.hazards().filter(|risk| risk.kind == SchemaRisk::DropColumn).map(|risk| risk.path.as_str()))
    }
}
