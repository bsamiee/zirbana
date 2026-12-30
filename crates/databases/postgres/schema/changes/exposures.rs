use std::collections::BTreeSet;

use itertools::chain;

use super::comparison::Comparison;
use super::{Objects, reach};
use crate::hazards::{Hazard, HazardKind};
use crate::schema::catalog::{Access, Detail, Id, Kind, Object, Policy, Routine, View, ViewSecurity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rights {
    Owner,
    Caller,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Object {
    const fn rights(&self) -> Option<Rights> {
        match self.detail {
            Detail::View(View { security: ViewSecurity { is_invoker: true, .. }, .. }) | Detail::Routine(Routine { is_definer: false, returns_trigger: false, .. }) => Some(Rights::Caller),
            Detail::View(_) | Detail::Routine(Routine { is_definer: true, returns_trigger: false, .. }) => Some(Rights::Owner),
            _ => None,
        }
    }
}

impl<'schema> Comparison<'schema> {
    pub(super) fn exposures(&self) -> Vec<Hazard> {
        let guards = |objects: &'schema Objects, shows: bool| {
            objects.iter().flat_map(move |(id, object)| {
                let (is_permissive, accesses, rows): (bool, &[Access], &str) = match (&object.detail, id.kind) {
                    (Detail::Policy(Policy { is_permissive, accesses, rows }), _) => (*is_permissive, accesses, rows),
                    (_, Kind::RowSecurity | Kind::ForcedRowSecurity) => (false, &[Access::Read], ""),
                    _ => (false, &[], ""),
                };
                let table = object.parent.as_ref().filter(|_| is_permissive == shows);
                table.into_iter().flat_map(move |table| accesses.iter().map(move |&access| (id, (id.kind, table, access, rows))))
            })
        };
        let is_guarded = |table: &Id| self.live.contains_key(&Id { kind: Kind::RowSecurity, path: table.path.clone() });
        let [shown, hidden] = [(self.live, true), (self.declared, false)].map(|(objects, shows)| guards(objects, shows).map(|(_, guard)| guard).collect::<BTreeSet<_>>());
        let revealed = guards(self.live, false).filter(|(_, guard)| is_guarded(guard.1) && self.declared.contains_key(guard.1) && !hidden.contains(guard)).map(|(id, _)| id);
        let opened = guards(self.declared, true).filter(|&(_, (kind, table, access, rows))| {
            let is_shown = [Access::Read, access].into_iter().any(|access| shown.contains(&(kind, table, access, rows)));
            is_guarded(table) && !is_shown
        });
        let opened = opened.map(|(id, _)| id);
        let recalled = self.declared.iter().filter(|(id, object)| {
            let asked = || reach(object.requirements(), |id| self.declared.get(id).into_iter().flat_map(Object::requirements));
            let answers = |id: &&Id| matches!(id.kind, Kind::Routine | Kind::Aggregate | Kind::View | Kind::MaterializedView) && self.fates.contains_key(*id);
            matches!(&object.detail, Detail::Policy(Policy { accesses, .. }) if !accesses.is_empty())
                && self.live.contains_key(*id)
                && object.parent.as_ref().is_some_and(is_guarded)
                && asked().iter().any(answers)
        });

        let [before, after] = [self.showing(|id| self.live.get(id)), self.showing(|id| self.wanted(id))];
        let bypassed = after.into_iter().filter(|id| !before.contains(id) || self.fates.contains_key(id));
        let is_barrier = |object: &Object| matches!(object.detail, Detail::View(View { security: ViewSecurity { is_barrier: true, .. }, .. }));
        let loosened = self.live.iter().filter(|(id, held)| {
            let is_looser = |object: &Object| (held.rights(), object.rights()) == (Some(Rights::Caller), Some(Rights::Owner)) || is_barrier(held) && !is_barrier(object);
            self.wanted(id).is_some_and(is_looser)
        });
        let exposed = chain!(revealed, opened, recalled.map(|(id, _)| id), bypassed, loosened.map(|(id, _)| id));
        exposed.map(|id| Hazard { kind: HazardKind::ExposeRows, path: id.path.clone() }).collect()
    }

    fn showing(&self, objects: impl Fn(&Id) -> Option<&'schema Object>) -> BTreeSet<&'schema Id> {
        let ids = self.live.keys().chain(self.declared.keys()).collect::<BTreeSet<_>>();
        let held = ids.into_iter().filter_map(|id| Some((id, objects(id)?))).collect::<Vec<_>>();
        let protected = held.iter().filter(|(id, _)| id.kind == Kind::RowSecurity).map(|(id, _)| id.path.as_str()).collect::<BTreeSet<_>>();
        let read_by_owner = |id: &'schema Id| {
            let object = objects(id).filter(|object| object.rights() != Some(Rights::Caller) && !matches!(object.detail, Detail::Routine(_)));
            object.into_iter().flat_map(Object::requirements)
        };
        let shows = |object: &'schema Object| {
            let is_opaque = matches!(object.detail, Detail::Routine(Routine { is_opaque: true, .. }));
            is_opaque && !protected.is_empty() || reach(object.requirements(), read_by_owner).iter().any(|need| need.kind == Kind::Table && protected.contains(need.path.as_str()))
        };
        held.iter().filter(|(_, object)| object.rights() == Some(Rights::Owner) && shows(object)).map(|(id, _)| *id).collect()
    }
}
