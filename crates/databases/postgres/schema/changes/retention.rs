use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;

use super::{Conflict, Disposition, Live, Objects, Retention, reach};
use crate::schema::catalog::{ColumnValue, Id, Kind, Object, RuleClass, lineage};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'schema> Live<'schema> {
    pub(super) fn dispositions(&self, declared: &Objects, retention: &Retention<'_>) -> Result<BTreeMap<&'schema Id, Disposition>, Conflict> {
        let objects = self.objects;
        let is_lacking = |id: &Id, held: &Object| !declared.contains_key(id) && held.is_declared(|link| declared.contains_key(link));
        let lacking = objects.iter().filter(|(id, held)| is_lacking(id, held)).map(|(id, _)| id).collect::<BTreeSet<_>>();
        let next = |id: &'schema Id| {
            let is_part = move |part: &&Id| objects[*part].parent.as_ref() == Some(id) || id.kind == Kind::Column && part.kind.follows_columns();
            objects[id].requirements().chain(objects[id].inherited().map(|(link, _)| link)).chain(self.dependents(id).filter(is_part)).filter(|id| lacking.contains(*id))
        };
        let starting = |is_start: &dyn Fn(&Id) -> bool| reach(lacking.iter().copied().filter(|id| is_start(id)), next);
        let excluded = starting(&|id| lineage(|id| objects.get(id), id).any(|held| retention.excluded.contains(held)));
        let compatible = starting(&|id| retention.renamed.contains(id));
        let versions = retention.versions.iter().flat_map(|(version, interface)| starting(&|id| interface.names(id)).into_iter().map(move |id| (id, version.clone()))).into_group_map();

        let is_relaxed = |id: &Id| {
            let is_open = |column: &Id| versions.contains_key(column) && !compatible.contains(column) && objects[column].parent.as_ref().is_some_and(|table| declared.contains_key(table));
            let is_filled = |column: &Id| objects[column].column().is_some_and(|column| column.value != ColumnValue::Absent);
            let refuses = objects[id].rule().filter(|rule| rule.rejects_null);
            refuses.is_some_and(|rule| objects[id].requirements().any(|need| need.kind == Kind::Column && is_open(need) && !(rule.class == RuleClass::NotNull && is_filled(need))))
        };
        let names = declared.iter().filter_map(|(id, object)| Some((object.name.as_deref()?, id))).collect::<BTreeMap<_, _>>();
        let is_leaving = |id: &Id| lacking.contains(id) && !excluded.contains(id) && !compatible.contains(id);
        let disposed = lacking.iter().map(|&id| {
            let disposition = match versions.get(id).cloned().and_then(NEVec::try_from_vec) {
                _ if excluded.contains(id) => Disposition::Excluded,
                _ if compatible.contains(id) => Disposition::Compatibility,
                Some(_) if is_relaxed(id) => Disposition::Relaxed,
                Some(versions) => match objects[id].name.as_deref().and_then(|name| names.get(name)) {
                    Some(&rival) => return Err(Conflict::Occupied { object: id.clone(), declared: rival.clone(), versions }),
                    None => Disposition::Deferred { versions, hazard: self.loss(id, None, is_leaving) },
                },
                None => Disposition::Dropped,
            };
            Ok((id, disposition))
        });
        disposed.collect()
    }
}
