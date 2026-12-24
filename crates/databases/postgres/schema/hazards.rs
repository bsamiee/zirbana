use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::dependencies::{Dependency, ObjectKind};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum HazardKind {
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
pub struct Hazard {
    pub kind: HazardKind,
    pub path: String,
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
struct Step {
    #[serde(rename = "type", default)]
    object: String,
    operation: Option<Action>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    sql: String,
}

impl Step {
    fn removed(&self) -> Option<ObjectKind> {
        (matches!(self.operation, Some(Action::Drop | Action::Recreate)) || self.sql.trim_start().starts_with("DROP ")).then_some(())?;
        match self.object.as_str() {
            "table" | "view" | "materialized_view" | "sequence" => Some(ObjectKind::Relation),
            "type" | "domain" => Some(ObjectKind::Type),
            "function" | "procedure" | "aggregate" => Some(ObjectKind::Routine),
            "table.column" => Some(ObjectKind::Column),
            "schema" => Some(ObjectKind::Schema),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct StepGroup {
    steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct NativePlan {
    groups: Option<Vec<StepGroup>>,
    hazards: Vec<Hazard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaPlan {
    pub schema: String,
    observed: NativePlan,
    pub(crate) native: Vec<u8>,
    pub(crate) ignored_tables: Vec<String>,
}

impl SchemaPlan {
    pub fn decode(schema: String, native: Vec<u8>, ignored_tables: Vec<String>) -> Result<Option<Self>, PostgresError> {
        let observed = PostgresError::decode("pgschema", &native)?;
        let plan = Self { schema, observed, native, ignored_tables };
        Ok((!plan.observed.hazards.is_empty() || plan.is_executable()).then_some(plan))
    }

    pub fn hazards(&self) -> impl Iterator<Item = &Hazard> { self.observed.hazards.iter() }

    fn steps(&self) -> impl Iterator<Item = &Step> { self.observed.groups.iter().flatten().flat_map(|group| &group.steps) }

    #[must_use]
    pub fn is_executable(&self) -> bool { self.steps().next().is_some() }

    fn removed(&self) -> impl Iterator<Item = (ObjectKind, &str, Option<&str>)> {
        let steps = self.steps().filter_map(|step| Some((step.removed()?, step.path.as_str(), Some(step.sql.as_str()))));
        let hazards = self.hazards().filter_map(|hazard| {
            let kind = match hazard.kind {
                HazardKind::DropSchema => ObjectKind::Schema,
                HazardKind::DropType => ObjectKind::Type,
                HazardKind::DropTable | HazardKind::DropSequence => ObjectKind::Relation,
                HazardKind::DropColumn => ObjectKind::Column,
                HazardKind::AlterColumnType | HazardKind::RestartSequence => return None,
            };
            Some((kind, hazard.path.as_str(), None))
        });
        steps.chain(hazards)
    }

    pub(super) fn removes_retained(&self, retained: &BTreeSet<String>) -> Option<&str> {
        self.removed().find_map(|(kind, path, _)| match kind {
            ObjectKind::Schema if !retained.is_empty() => Some(path),
            ObjectKind::Relation if path.strip_prefix(self.schema.as_str()).and_then(|name| name.strip_prefix('.')).is_some_and(|name| retained.contains(name)) => Some(path),
            _ => None,
        })
    }

    pub(super) fn affected<'plan>(&'plan self, edge: &Dependency) -> Option<&'plan str> {
        let removed = self.removed().find(|&(kind, path, sql)| match kind {
            ObjectKind::Schema => edge.prerequisite == path,
            ObjectKind::Column => edge.column.as_deref() == Some(path),
            ObjectKind::Relation | ObjectKind::Type => edge.kind == kind && edge.object == path,
            ObjectKind::Routine =>
                edge.kind == kind
                    && edge.object == path
                    && edge.signature.as_deref().is_none_or(|signature| sql.is_none_or(|statement| statement.is_empty() || statement.trim_end().trim_end_matches(';').ends_with(signature))),
        });
        removed.map(|(_, path, _)| path).or_else(|| {
            let column = edge.column.as_deref()?;
            edge.view.as_ref()?;
            self.hazards().find(|hazard| hazard.kind == HazardKind::AlterColumnType && hazard.path == column).map(|hazard| hazard.path.as_str())
        })
    }
}
