use core::fmt::Display;

use super::{Objects, Step};
use crate::hazards::{HazardKind, split_path};
use crate::schema::catalog::{Column, ColumnValue, Detail, Id, Index, IndexedKey, Kind, Object, Origin, Sequence, ViewColumn};
use crate::schema::digest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(super) enum Generation {
    Former,
    Next,
}

impl Generation {
    fn name(self, pieces: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String { format!("\"{self} {:.32}\"", digest(pieces)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind {
    pub(super) const fn is_rebuilt_with_columns(self) -> bool {
        match self {
            Self::Identity
            | Self::Constraint
            | Self::Index
            | Self::Statistics
            | Self::Partition
            | Self::Inheritance
            | Self::Property
            | Self::RowSecurity
            | Self::ForcedRowSecurity
            | Self::Comment
            | Self::SecurityLabel => true,
            Self::Schema
            | Self::Type
            | Self::Domain
            | Self::Attribute
            | Self::Sequence
            | Self::SequenceOwner
            | Self::Table
            | Self::Column
            | Self::Default
            | Self::Policy
            | Self::Routine
            | Self::Aggregate
            | Self::Trigger
            | Self::Rule
            | Self::View
            | Self::MaterializedView
            | Self::External => false,
        }
    }

    pub(super) const fn is_part_of_columns(self) -> bool { matches!(self, Self::Index | Self::Constraint | Self::Statistics | Self::SequenceOwner) }

    pub(super) const fn shares_names(self) -> bool {
        matches!(self, Self::Type | Self::Domain | Self::Sequence | Self::Table | Self::View | Self::MaterializedView | Self::Index | Self::Routine | Self::Aggregate)
    }
}

impl Object {
    pub(super) fn is_declared(&self, declared: &Objects) -> bool {
        match &self.origin {
            Origin::Declared => true,
            Origin::Inherited(links) => !links.is_empty() && !links.iter().any(|link| declared.contains_key(link)),
            Origin::Managed => false,
        }
    }

    pub(super) fn links(&self) -> impl Iterator<Item = &Id> {
        let links = if let Origin::Inherited(links) = &self.origin { Some(links) } else { None };
        links.into_iter().flatten()
    }

    pub(super) const fn is_generated(&self) -> bool { matches!(self.detail, Detail::Column(Column { value: Some(ColumnValue::Stored { .. } | ColumnValue::Virtual), .. })) }

    pub(super) const fn is_stored(&self) -> bool { matches!(self.detail, Detail::Column(Column { value: Some(ColumnValue::Stored { .. }), .. })) }

    pub(crate) fn view_columns(&self) -> &[ViewColumn] { if let Detail::View(view) = &self.detail { &view.columns } else { &[] } }

    pub(super) fn beside(&self, id: &Id) -> Id {
        let [schema, ..] = split_path(&id.path).unwrap_or_default();
        Id { kind: id.kind, path: format!("{schema}.{}", Generation::Next.name([&id.path, &self.definition])) }
    }

    pub(super) fn loss(&self, kind: Kind, wanted: Option<&Self>) -> Option<HazardKind> {
        match kind {
            Kind::Schema => Some(HazardKind::DropSchema),
            Kind::Table => Some(HazardKind::DropTable),
            Kind::Column if self.is_generated() && (!self.is_stored() || wanted.is_some_and(Self::is_generated)) => None,
            Kind::Column | Kind::Attribute => Some(HazardKind::DropColumn),
            Kind::Sequence | Kind::Identity => Some(HazardKind::DropSequence),
            Kind::Type | Kind::Domain => Some(HazardKind::DropType),
            _ => None,
        }
    }

    pub(super) fn part(&self, kind: Kind) -> Option<(Kind, &Id, &str)> {
        match &self.detail {
            Detail::Sequence(Sequence { owner, .. }) if kind == Kind::Sequence => Some((kind, owner.as_ref()?, "")),
            _ => Some((kind, self.parent.as_ref()?, self.definition.as_str())),
        }
    }
}

impl Index {
    pub(super) fn id(&self, name: &str) -> Id { Id { kind: Kind::Index, path: format!("{}.{name}", self.schema) } }

    pub(super) fn definition(&self) -> String { format!("{} {}", self.keyword, self.body) }

    pub(super) fn temporary_name(&self, generation: Generation) -> String { generation.name([&self.name, &self.definition()]) }

    pub(super) fn creation(&self, name: impl Display, relation: &str) -> String { format!("CREATE {} {name} ON {relation} {}", self.keyword, self.body) }

    pub(super) fn renaming(&self, from: &str, to: &str) -> String { format!("ALTER INDEX {}.{from} RENAME TO {to}", self.schema) }

    pub(super) fn removal(&self, name: &str) -> String { format!("DROP INDEX CONCURRENTLY IF EXISTS {}.{name}", self.schema) }

    pub(super) fn build(&self, name: &str, invalid: bool) -> Step {
        Step::ConcurrentIndex { relation: self.relation.clone(), create: self.creation(format_args!("CONCURRENTLY {name}"), &self.relation), discard_invalid: self.removal(name), invalid }
    }
}

impl IndexedKey {
    pub(super) fn attachment(&self, name: &str) -> String {
        let [statement, timing] = &self.attach;
        format!("{statement} {name}{timing}")
    }
}

impl Sequence {
    pub(super) fn passes(&self, declared: &Self) -> bool {
        let [least, most] = declared.bounds;
        self.position.is_some_and(|position| !(least..=most).contains(&position))
    }
}
