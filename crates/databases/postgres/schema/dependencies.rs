use std::collections::{BTreeMap, BTreeSet};

use itertools::{EitherOrBoth, Itertools};
use nonempty_collections::NEVec;
use petgraph::algo::{kosaraju_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::Deserialize;

use super::hazards::{HazardKind, SchemaPlan};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ObjectKind {
    Relation,
    Column,
    Type,
    Routine,
    Schema,
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Dependency {
    pub(super) dependent: String,
    pub(super) prerequisite: String,
    pub(super) kind: ObjectKind,
    pub(super) object: String,
    pub(super) signature: Option<String>,
    pub(super) column: Option<String>,
    pub(super) view: Option<String>,
    through: Option<String>,
    retained: bool,
}

impl Dependency {
    fn is_retained_by(&self, path: &str, wanted: &Self) -> bool {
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
pub struct SchemaCatalog {
    pub names: BTreeSet<String>,
    pub tables: BTreeMap<String, BTreeSet<String>>,
    pub extension_tables: BTreeMap<String, BTreeSet<String>>,
    pub retained_tables: BTreeMap<String, BTreeSet<String>>,
    edges: BTreeSet<Dependency>,
    pub options: BTreeMap<String, (String, Option<String>)>,
    pub reserved: Vec<String>,
    pub unsupported: Vec<String>,
}

impl SchemaCatalog {
    pub fn require_supported(&self, database: &str) -> Result<(), PostgresError> {
        let refusals = [("reserved", &self.reserved), ("unsupported", &self.unsupported)].into_iter().filter(|(_, objects)| !objects.is_empty());
        let refusal = refusals.map(|(kind, objects)| format!("declares {kind} {}", objects.iter().format(", "))).join(", ");
        refusal.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), refusal))
    }

    #[must_use]
    pub fn option_changes(&self, desired: &BTreeMap<String, (String, Option<String>)>) -> Vec<String> {
        let changes = self.options.iter().merge_join_by(desired, |(held, _), (wanted, _)| held.cmp(wanted)).filter_map(|option| match option {
            EitherOrBoth::Left((_, (_, reset))) => reset.as_ref(),
            EitherOrBoth::Right((_, (set, _))) => Some(set),
            EitherOrBoth::Both((_, (held, _)), (_, (wanted, _))) => (held != wanted).then_some(wanted),
        });
        changes.cloned().collect()
    }

    #[must_use]
    pub fn ignored_tables(&self, desired: &Self, schema: &str) -> Vec<String> {
        let declared = desired.tables.get(schema);
        self.extension_tables.get(schema).into_iter().flatten().filter(|name| declared.is_none_or(|tables| !tables.contains(*name))).cloned().collect()
    }

    pub fn order<'schema>(
        &'schema self,
        desired: &'schema Self,
        database: &str,
        mut plans: BTreeMap<&'schema str, SchemaPlan>,
        allowed: &BTreeSet<HazardKind>,
    ) -> Result<Vec<SchemaPlan>, PostgresError> {
        let refused = |reason: String| PostgresError::refused(format_args!("database `{database}`"), reason);
        let retained = plans.iter().filter_map(|(&schema, plan)| plan.removes_retained(self.retained_tables.get(schema)?)).unique().join(", ");
        retained.is_empty().ok_or_else(|| refused(format!("cannot remove {retained} while extensions manage its tables or partitions")))?;
        let denied = plans.values().flat_map(SchemaPlan::hazards).filter(|hazard| !allowed.contains(&hazard.kind)).cloned().collect();
        NEVec::try_from_vec(denied).map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: database.to_owned(), hazards }))?;
        plans.retain(|_, plan| plan.is_executable());
        let mut graph = DiGraphMap::<_, ()>::new();
        plans.keys().rev().for_each(|&schema| {
            graph.add_node(schema);
        });
        let changes = desired.edges.iter().filter(|edge| {
            !edge.retained
                && edge.through.is_none()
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
            if edge.retained || !plans.contains_key(edge.dependent.as_str()) || desired.edges.iter().any(|wanted| edge.is_retained_by(path, wanted)) {
                blocked.insert((path, edge.dependent.as_str()));
            } else {
                graph.add_edge(edge.dependent.as_str(), edge.prerequisite.as_str(), ());
            }
        }
        let dependents = blocked.iter().map(|(object, schema)| format!("{object} while schema {schema} depends on it")).join(", ");
        dependents.is_empty().ok_or_else(|| refused(format!("cannot change {dependents}")))?;
        let order = toposort(&graph, None).map_err(|_| {
            let schemas =
                kosaraju_scc(&graph).into_iter().filter(|component| component.len() > 1 || component.first().is_some_and(|&node| graph.contains_edge(node, node))).flatten().sorted().join(", ");
            refused(format!("changes mutually dependent schemas: {schemas}"))
        })?;
        Ok(order.into_iter().filter_map(|node| plans.remove(node)).collect())
    }
}
