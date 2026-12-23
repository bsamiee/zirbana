use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::{kosaraju_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zirbana::catalog::postgres::SchemaRisk;
use zirbana::errors::By;

use crate::errors::ShareFailure;

// --- [DECLARATION] ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Declaration<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    pub allow: &'files BTreeSet<SchemaRisk>,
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
    pub fn digest(self) -> String { digest(self.files.iter().filter(|(path, _)| sql(path)).flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()])) }

    #[must_use]
    pub fn input_digest(self) -> String {
        let content = self.digest();
        digest(core::iter::once(content.as_bytes()).chain(self.allow.iter().map(|risk| risk.as_ref().as_bytes())))
    }
}

fn sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }

pub(super) fn digest<'piece>(pieces: impl IntoIterator<Item = &'piece [u8]>) -> String {
    let digest = pieces.into_iter().fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, ShareFailure> {
    let root = folder.to_owned();
    tokio::task::spawn_blocking(move || {
        WalkDir::new(&root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git")
            .filter_map(|entry| match entry {
                Ok(entry) if entry.depth() == 0 && !entry.file_type().is_dir() => Some(Err(io::Error::new(io::ErrorKind::NotADirectory, root.display().to_string()).into())),
                Ok(entry) if entry.file_type().is_file() && sql(entry.path()) => Some(Ok(entry)),
                Ok(_) => None,
                Err(error)
                    if error.depth() > 0
                        && error.io_error().is_some_and(|source| source.kind() == io::ErrorKind::NotFound)
                        && error.path().is_some_and(|path| !sql(path) && fs_err::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())) =>
                    None,
                Err(source) => Some(Err(ShareFailure::Folder { folder: root.clone(), source })),
            })
            .map(|entry| {
                let entry = entry?;
                let file = entry.path();
                let relative = file.strip_prefix(&root).map_err(io::Error::other)?.to_path_buf();
                Ok((relative, fs_err::read(file)?))
            })
            .collect()
    })
    .await
    .map_err(io::Error::from)?
}

// --- [PLAN] ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Structure {
    Declared { files: Vec<(PathBuf, Vec<u8>)>, allow: BTreeSet<SchemaRisk> },
    Planned(Vec<SchemaPlan>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Drop,
    Recreate,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Change {
    #[serde(rename = "type", default)]
    object: String,
    operation: Option<Action>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    sql: String,
}

impl Change {
    fn removed(&self) -> Option<Object> {
        (matches!(self.operation, Some(Action::Drop | Action::Recreate)) || self.sql.trim_start().starts_with("DROP ")).then_some(())?;
        match self.object.as_str() {
            "table" | "view" | "materialized_view" | "sequence" => Some(Object::Relation),
            "type" | "domain" => Some(Object::Type),
            "function" | "procedure" | "aggregate" => Some(Object::Routine),
            "table.column" => Some(Object::Column),
            "schema" => Some(Object::Schema),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{kind} at {path}")]
pub struct SchemaHazard {
    pub kind: SchemaRisk,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Group {
    steps: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Fingerprint {
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct NativePlan {
    source_fingerprint: Fingerprint,
    groups: Option<Vec<Group>>,
    hazards: Vec<SchemaHazard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaPlan {
    pub schema: String,
    observed: NativePlan,
    native: Vec<u8>,
}

impl SchemaPlan {
    pub fn decode(schema: String, native: Vec<u8>) -> Result<Option<Self>, serde_path_to_error::Error<serde_json::Error>> {
        let observed = zirbana::wire::read(&native)?;
        let plan = Self { schema, observed, native };
        Ok((!plan.observed.hazards.is_empty() || plan.executable()).then_some(plan))
    }

    #[must_use]
    pub fn native(&self) -> &[u8] { &self.native }

    #[must_use]
    pub fn source_fingerprint(&self) -> &str { &self.observed.source_fingerprint.hash }

    pub fn hazards(&self) -> impl Iterator<Item = &SchemaHazard> { self.observed.hazards.iter() }

    fn steps(&self) -> impl Iterator<Item = &Change> { self.observed.groups.iter().flatten().flat_map(|group| &group.steps) }

    #[must_use]
    pub fn executable(&self) -> bool { self.steps().next().is_some() }

    fn removed(&self) -> impl Iterator<Item = (Object, &str, Option<&str>)> {
        let steps = self.steps().filter_map(|step| Some((step.removed()?, step.path.as_str(), Some(step.sql.as_str()))));
        let hazards = self.hazards().filter_map(|hazard| {
            let kind = match hazard.kind {
                SchemaRisk::DropSchema => Object::Schema,
                SchemaRisk::DropType => Object::Type,
                SchemaRisk::DropTable | SchemaRisk::DropSequence => Object::Relation,
                SchemaRisk::DropColumn => Object::Column,
                SchemaRisk::AlterColumnType | SchemaRisk::RestartSequence => return None,
            };
            Some((kind, hazard.path.as_str(), None))
        });
        steps.chain(hazards)
    }

    pub fn removals(&self) -> impl Iterator<Item = &str> { self.removed().map(|(_, path, _)| path).unique() }

    fn affected<'plan>(&'plan self, edge: &Dependency) -> Option<&'plan str> {
        let removed = self.removed().find(|&(kind, path, sql)| match kind {
            Object::Schema => edge.prerequisite == path,
            Object::Column => edge.column.as_deref() == Some(path),
            Object::Relation | Object::Type => edge.kind == kind && edge.object == path,
            Object::Routine =>
                edge.kind == kind
                    && edge.object == path
                    && edge.signature.as_deref().is_none_or(|signature| sql.is_none_or(|statement| statement.is_empty() || statement.trim_end().trim_end_matches(';').ends_with(signature))),
        });
        removed.map(|(_, path, _)| path).or_else(|| {
            let column = edge.column.as_deref()?;
            edge.view.as_ref()?;
            self.hazards().find(|hazard| hazard.kind == SchemaRisk::AlterColumnType && hazard.path == column).map(|hazard| hazard.path.as_str())
        })
    }
}

// --- [DEPENDENCIES] ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Object {
    Relation,
    Column,
    Type,
    Routine,
    Schema,
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Dependency {
    dependent: String,
    prerequisite: String,
    kind: Object,
    object: String,
    signature: Option<String>,
    column: Option<String>,
    view: Option<String>,
    through: Option<String>,
}

impl Dependency {
    fn retained(&self, path: &str, wanted: &Self) -> bool {
        self.dependent == wanted.dependent
            && match &self.through {
                Some(through) => wanted.through.is_none() && self.prerequisite == wanted.prerequisite && self.view == wanted.view && through == &wanted.object,
                None =>
                    self.prerequisite == wanted.prerequisite
                        && self.kind == wanted.kind
                        && self.object == wanted.object
                        && self.signature == wanted.signature
                        && (self.column.as_deref() != Some(path) || self.column == wanted.column),
            }
    }
}

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub names: BTreeSet<String>,
    edges: BTreeSet<Dependency>,
    pub reserved: bool,
    pub unsupported: Vec<String>,
}

impl Catalog {
    pub fn order<'schema>(&'schema self, desired: &'schema Self, database: &str, mut plans: BTreeMap<&'schema str, SchemaPlan>, allow: &BTreeSet<SchemaRisk>) -> Result<Vec<SchemaPlan>, ShareFailure> {
        let denied = plans.values().flat_map(SchemaPlan::hazards).filter(|risk| !allow.contains(&risk.kind)).cloned().collect();
        if let Some(hazards) = NEVec::try_from_vec(denied) {
            return Err(ShareFailure::SchemaHazards { database: database.to_owned(), hazards });
        }
        plans.retain(|_, plan| plan.executable());
        let mut graph = DiGraphMap::<_, ()>::new();
        plans.keys().rev().for_each(|&schema| {
            graph.add_node(schema);
        });
        let changes = desired.edges.iter().filter(|edge| {
            edge.through.is_none()
                && plans.contains_key(edge.dependent.as_str())
                && plans.get(edge.prerequisite.as_str()).is_some_and(|plan| !self.edges.contains(edge) || plan.affected(edge).is_some())
        });
        graph.extend(changes.map(|edge| (edge.prerequisite.as_str(), edge.dependent.as_str())));
        let releases = self.edges.iter().filter_map(|edge| {
            let plan = plans.get(edge.prerequisite.as_str())?;
            let path = plan.affected(edge)?;
            Some((edge, path))
        });
        let mut blocked = BTreeSet::new();
        for (edge, path) in releases {
            if !plans.contains_key(edge.dependent.as_str()) || desired.edges.iter().any(|wanted| edge.retained(path, wanted)) {
                blocked.insert((path, edge.dependent.as_str()));
            } else {
                graph.add_edge(edge.dependent.as_str(), edge.prerequisite.as_str(), ());
            }
        }
        let refusals = blocked.into_iter().map(|(object, dependent)| ShareFailure::SchemaDependency { database: database.to_owned(), object: object.to_owned(), dependent: dependent.to_owned() });
        if let Some(failures) = NEVec::try_from_vec(refusals.collect()) {
            return Err(ShareFailure::independent(failures));
        }
        let order = toposort(&graph, None).map_err(|_| {
            let schemas = kosaraju_scc(&graph)
                .into_iter()
                .filter(|component| component.len() > 1 || component.first().is_some_and(|&node| graph.contains_edge(node, node)))
                .flatten()
                .sorted()
                .map(str::to_owned)
                .collect();
            ShareFailure::SchemaCycle { database: database.to_owned(), schemas }
        })?;
        Ok(order.into_iter().filter_map(|node| plans.remove(node)).collect())
    }
}
