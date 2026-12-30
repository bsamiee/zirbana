use std::collections::BTreeSet;

use bytesize::ByteSize;

use super::catalog::{Catalog, Detail, Kind};
use super::changes::{Conflict, Retention};
use super::execution::{Approved, Proposal, Review, Run};
use super::versions::{Records, SCHEMA};
use crate::errors::PostgresError;
use crate::hazards::Hazard;
use crate::server::literal;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Catalog {
    pub(crate) fn comparable(self) -> Self { Self { reserved: Vec::new(), unsupported: Vec::new(), ..self } }

    pub(crate) fn with_external(self, live: &Self) -> Self {
        let external = live.objects.iter().filter(|(id, _)| id.kind == Kind::External).map(|(id, object)| (id.clone(), object.clone()));
        Self { objects: self.objects.into_iter().chain(external).collect(), ..self }
    }

    pub(crate) fn creation(&self) -> Result<Vec<String>, Conflict> {
        let positions = self.objects.values().filter_map(|object| if let Detail::Sequence(sequence) = &object.detail { sequence.position.zip(Some(&sequence.name)) } else { None });
        let positions = positions.map(|(position, name)| format!("SELECT pg_catalog.setval({}, {position})", literal(name)));
        let privileges = self.objects.values().flat_map(|object| object.privileges.iter().chain(object.view_columns().iter().filter_map(|column| column.privileges.as_ref())));
        let created = Self::default().changes(&self.clone().comparable(), &Retention { .. })?;
        Ok(created.statements().chain(privileges).cloned().chain(positions).collect())
    }
}

impl Records {
    pub(crate) fn restoration(&self) -> String {
        let renames = literal(&serde_json::json!(self.renames).to_string());
        format!(
            "INSERT INTO {}.column_rename (relation, former, current, up, down, state) SELECT held.key::regclass, renamed.* FROM jsonb_each({renames}) held
            CROSS JOIN LATERAL jsonb_to_recordset(held.value -> 'columns') renamed(former text, current text, up text, down text, state text)",
            SCHEMA.name
        )
    }
}

impl Proposal {
    fn follow(&self, review: &Review) -> Result<(), PostgresError> {
        let Review::Changes { is_new, steps, effects } = review else { return Ok(()) };
        (*is_new || !self.is_new).ok_or_else(|| self.refused("does not exist any more, and its review changes one that exists"))?;
        let is_continued = steps.before.ends_with(&self.steps.before) && steps.after.ends_with(&self.steps.after);
        is_continued.ok_or_else(|| self.refused("has other renames due than its review says"))?;
        let mut reviewed = effects.iter();
        let is_covered = *is_new || self.extents().all(|extent| reviewed.any(|effect| *effect == extent.effect));
        is_covered.ok_or_else(|| self.refused("blocks other relations than its review says"))
    }

    pub(crate) fn approve(self, run: Run, reviewed: Option<&Review>, allowed: &BTreeSet<Hazard>, free_bytes: Option<u64>) -> Result<Approved, PostgresError> {
        reviewed.map_or(Ok(()), |review| self.follow(review))?;
        let recorded = run.start.records.versions.values().flat_map(|version| &version.approved);
        let unapproved = self.steps.changes.unapproved(&allowed.iter().chain(recorded).cloned().collect());
        unapproved.map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: self.database.clone(), hazards }))?;
        let needed_bytes = self.space().needed_bytes;
        let short = free_bytes.filter(|&free| free < needed_bytes);
        short.map_or(Ok(()), |free| {
            Err(self.refused(format_args!("needs at least {} to change its schema, where {} are free", ByteSize(needed_bytes).display().iec(), ByteSize(free).display().iec())))
        })?;
        Ok(Approved { proposal: self, run })
    }
}
