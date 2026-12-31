use super::catalog::{Catalog, Detail, Kind, Origin, Work};
use super::changes::{Step, names::renames};
use super::execution::Space;
use super::versions::Records;
use crate::server::literal;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Catalog {
    pub(crate) fn comparable(&self) -> Self { Self { objects: self.objects.clone(), ..Self::default() } }

    pub(crate) fn inherited_names(&self, copy: &Self) -> impl Iterator<Item = String> {
        renames(&copy.objects, &self.objects, |object| matches!(object.origin, Origin::Inherited(_))).into_iter().map(|rename| rename.statement)
    }

    pub(crate) fn with_external(self, live: &Self) -> Self {
        let external = live.objects.iter().filter(|(id, _)| id.kind == Kind::External).map(|(id, object)| (id.clone(), object.clone()));
        Self { objects: self.objects.into_iter().chain(external).collect(), ..self }
    }

    pub(crate) fn restoration(&self) -> impl Iterator<Item = String> {
        let positions = self.objects.values().filter_map(|object| if let Detail::Sequence(sequence) = &object.detail { sequence.position.zip(object.name.as_ref()) } else { None });
        let positions = positions.map(|(position, name)| format!("SELECT pg_catalog.setval({}, {position})", literal(name)));
        let privileges = self.objects.values().flat_map(|object| object.privileges.iter().chain(object.view_columns().iter().filter_map(|column| column.privileges.as_ref())));
        privileges.cloned().chain(positions)
    }
}

impl Records {
    pub(crate) fn restoration(&self) -> impl Iterator<Item = String> { self.renames.iter().map(|(table, renamed)| renamed.statement(table)) }
}

impl Space {
    pub(crate) fn new<'step>(steps: impl Iterator<Item = &'step Step> + Clone) -> Self {
        let written = |step: &Step, work| step.effects.iter().filter(|effect| effect.work == work).filter_map(|effect| effect.bytes).sum::<u64>();
        let (_, needed_bytes) = steps.clone().fold((0, 0), |(kept, peak), step| {
            let kept = kept + written(step, Work::Backfill);
            (kept, peak.max(kept + written(step, Work::Rewrite)))
        });
        let built = steps.flat_map(|step| &step.effects).filter(|effect| effect.work == Work::Build);
        Self { needed_bytes, unmeasured: built.map(|effect| effect.relation.clone()).collect() }
    }
}
