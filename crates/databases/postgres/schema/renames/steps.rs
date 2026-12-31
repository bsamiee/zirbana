use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};

use super::columns::{Link, Table, joined};
use super::{Limitation, Transition, column_id, copied_privileges, definitions};
use crate::hazards::split_path;
use crate::schema::catalog::{Catalog, Column, ColumnValue, Id, Kind, Object, Rule, RuleClass, Work, lineage};
use crate::schema::changes::{Effect, Mode, Step};
use crate::schema::versions::{ColumnRename, RenamedColumns};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Catalog {
    fn own_default(&self, id: &Id) -> Option<&str> {
        self.held(Kind::Default, &id.path)?;
        if let ColumnValue::Default { expression, .. } = &self.get(id)?.column()?.value { Some(expression) } else { None }
    }

    fn rules(&self, table: &str) -> impl Iterator<Item = (&Id, &Rule, &Object)> {
        let is_part = move |id: &Id| lineage(|id| self.objects.get(id), id).any(|held| held.kind == Kind::Table && held.path == table);
        self.objects.iter().filter_map(|(id, object)| Some((id, object.rule()?, object))).filter(move |(id, ..)| is_part(id))
    }

    fn constraints(&self, table: &str) -> impl Iterator<Item = (&Id, &Rule, &Object)> {
        self.rules(table).filter(|(_, rule, _)| matches!(rule.class, RuleClass::NotNull | RuleClass::Check | RuleClass::Key | RuleClass::Exclusion | RuleClass::ForeignKey))
    }
}

impl Table<'_> {
    fn removal(&self, constraint: &Id) -> String {
        let ([schema, ..], [_, name, _]) = (split_path(self.path).unwrap_or_default(), split_path(&constraint.path).unwrap_or_default());
        if constraint.kind == Kind::Index { format!("DROP INDEX {schema}.{name}") } else { format!("ALTER TABLE {} DROP CONSTRAINT {name}", self.path) }
    }

    fn altered(&self, actions: &[String]) -> Option<String> { (!actions.is_empty()).then(|| format!("ALTER TABLE {} {}", self.path, actions.join(", "))) }
}

impl<'schema> Transition<'schema> {
    // --- [STEPS]

    pub(super) fn steps(&self, table: &Table<'schema>, relaxed: Vec<String>) -> (Vec<Step>, Option<Step>) {
        let filled = table.links.iter().map(|link| Link { is_filled: link.is_filled || !table.leaves(&link.current), ..link.clone() }).collect_vec();
        let remaining = filled.iter().filter(|link| table.is_shared(link)).cloned().collect_vec();
        let [opened, filled, remaining] = [&table.links, &filled, &remaining].map(|links| RenamedColumns::new(links));

        let expansion = self.expansion(table, &opened);
        let held = if expansion.is_some() { &opened } else { &table.recorded };
        let synchronized = definitions(chain!((*held != filled).then(|| filled.statement(table.path)), self.defaults(table), relaxed).collect());

        let fills = filled.columns.difference(&opened.columns).map(ColumnRename::fill).collect_vec();
        let effects = |work| vec![Effect { relation: table.path.to_owned(), work, .. }];
        let analyzed = (!fills.is_empty()).then(|| Step {
            mode: Mode::Alone,
            statements: vec![format!("ANALYZE {} ({})", table.path, fills.iter().map(|fill| &fill.column).format(", "))],
            effects: effects(Work::Scan),
        });
        let backfill = (!fills.is_empty()).then(|| Step { mode: Mode::Backfill { relation: table.path.to_owned(), columns: fills }, effects: effects(Work::Backfill), .. });

        let dropped = table.names().filter(|name| table.leaves(name)).map(|name| format!("DROP COLUMN {}", name.as_str())).collect_vec();
        let closing = definitions(chain!((remaining != filled).then(|| remaining.statement(table.path)), table.altered(&dropped)).collect());
        (chain!(expansion, backfill, synchronized, analyzed).collect(), closing)
    }

    fn expansion(&self, table: &Table<'schema>, opened: &RenamedColumns) -> Option<Step> {
        let Table { id, path, links, recorded, .. } = table;
        let added = links.iter().filter(|link| !link.current.columns.has_left() && !link.is_computed()).collect_vec();
        let is_lost = opened.body.is_some() && recorded.body.is_none();
        if added.is_empty() && !is_lost && opened.columns == recorded.columns {
            return None;
        }
        let refills = |rule: &Rule| links.iter().any(|link| !link.is_filled && link.current.columns.has_left() && rule.columns.contains(link.current.as_str()));
        let freed = self.live.constraints(&id.path).filter(|(_, rule, _)| refills(rule)).map(|(id, ..)| table.removal(id));
        let altered = added.iter().flat_map(|link| {
            let Column { name, data_type, value, .. } = link.current.column();
            let is_volatile = matches!(value, ColumnValue::Default { is_volatile: true, .. });
            let given =
                self.declared.own_default(&column_id(path, name)).map(|default| if is_volatile { format!(", ALTER COLUMN {name} SET DEFAULT {default}") } else { format!(" DEFAULT {default}") });
            let retyped = self.live.held_column(&id.path, name).map(|_| format!("DROP COLUMN {name}"));
            chain!(retyped, [format!("ADD COLUMN {name} {data_type}{}", given.unwrap_or_default())])
        });
        let altered = altered.collect_vec();
        let copied = added.iter().map(|link| (link.current.as_str(), link.former.as_str())).collect_vec();
        let copied = (!copied.is_empty()).then(|| copied_privileges(path, path, &copied));
        let work = added.iter().filter_map(|link| self.declared.get(&column_id(path, link.current.as_str()))).map(|object| object.work).max();
        let statements = chain!(freed, table.altered(&altered), copied, [opened.statement(path)]).collect();
        Some(Step { mode: Mode::Transaction(work.unwrap_or_default()), statements, .. })
    }

    fn defaults(&self, table: &Table<'schema>) -> Option<String> {
        let changed = table.names().filter(|name| !name.column().is_computed() && name.settled().value != name.column().value).map(|name| {
            let default = self.declared.own_default(&column_id(table.path, name.as_str())).map_or_else(|| "DROP DEFAULT".to_owned(), |default| format!("SET DEFAULT {default}"));
            format!("ALTER COLUMN {} {default}", name.as_str())
        });
        table.altered(&changed.collect_vec())
    }

    // --- [LIMITATIONS]

    pub(super) fn limitations(&self, table: &Table<'schema>) -> impl Iterator<Item = Limitation> {
        let names = table.declared_names();
        let silent = names.into_iter().flat_map(move |(kept, declared)| {
            let triggers = self.declared.rules(table.path).filter(move |(_, rule, _)| rule.class == RuleClass::Trigger && rule.columns.contains(declared));
            triggers.map(move |(id, ..)| Limitation::Trigger { trigger: id.clone(), column: declared.to_owned(), other: kept.to_owned() })
        });
        let diverged = table.links.iter().filter(move |link| table.recorded.body.is_none() && link.is_filled && !link.is_computed()).map(move |link| {
            let [former, current] = link.ends().map(|name| name.as_str().to_owned());
            Limitation::Diverged { table: table.id.clone(), former, current }
        });
        chain!(silent, diverged)
    }

    pub(super) fn constraints(&self, table: &Table<'schema>) -> (Vec<String>, Vec<Limitation>) {
        let names = table.declared_names();
        let converted = table.links.iter().filter(|link| link.conversion.is_some()).flat_map(|link| joined(&table.links, link.former.as_str(), None)).collect::<BTreeSet<_>>();
        let is_converted = |rule: &Rule| rule.columns.iter().any(|column| converted.contains(column.as_str()));
        let judges = |rule: &Rule| rule.class != RuleClass::NotNull && is_converted(rule);
        let held = self.live.constraints(&table.id.path).filter(|(_, rule, _)| names.keys().any(|kept| rule.columns.contains(*kept))).collect_vec();
        let declared = self.declared.constraints(table.path).filter(|(_, rule, _)| names.values().any(|declared| rule.columns.contains(*declared))).collect_vec();
        let is_same = |(_, rule, former): &(&Id, &Rule, &Object), (_, other, next): &(&Id, &Rule, &Object)| rule.class == other.class && is_renamed(&former.definition, &next.definition, &names);

        let relaxed = held.iter().filter(|constraint| !judges(constraint.1) && !declared.iter().any(|next| is_same(constraint, next)));
        let judging = held.iter().filter(|(_, rule, _)| judges(rule));
        let judging = judging.flat_map(|&(id, rule, _)| names.iter().filter(move |(kept, _)| rule.columns.contains(**kept)).map(move |(_, declared)| (id, *declared)));
        let judged = declared.iter().filter(|constraint| judges(constraint.1) || !held.iter().any(|former| is_same(former, constraint)));
        let judged = judged.flat_map(|&(id, rule, _)| names.iter().filter(move |(_, declared)| rule.columns.contains(**declared)).map(move |(kept, _)| (id, *kept)));
        let limited = chain!(judging, judged).map(|(id, column)| Limitation::Constraint { constraint: id.clone(), column: column.to_owned() });

        let is_unique = |(_, rule, _): &&(&Id, &Rule, &Object)| rule.class == RuleClass::Key;
        let concerns_key = |rule: &Rule| !rule.is_total || rule.keys.iter().any(|column| names.contains_key(column.as_str()));
        let watched = held.iter().filter(is_unique).filter(|(_, rule, _)| concerns_key(rule));
        let unique = watched.cartesian_product(declared.iter().filter(is_unique)).filter(|(former, current)| {
            let renamed = former.1.keys.iter().map(|column| names.get(column.as_str()).copied().unwrap_or(column.as_str())).collect::<BTreeSet<_>>();
            is_same(former, current) || is_converted(former.1) && !renamed.is_empty() && current.1.keys.iter().map(String::as_str).eq(renamed)
        });
        let unique = unique.map(|((former, ..), (current, ..))| Limitation::Uniqueness { former: (*former).clone(), current: (*current).clone() });
        (relaxed.map(|(id, ..)| table.removal(id)).collect(), chain!(limited, unique).collect())
    }
}

fn words(definition: &str) -> impl Iterator<Item = (&str, &str)> {
    let is_part = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$' | '"' | '\'');
    let mut quote = None;
    let pieces = definition.split_inclusive(move |character| {
        quote = match quote {
            None => matches!(character, '"' | '\'').then_some(character),
            Some(open) => (open != character).then_some(open),
        };
        quote.is_none() && !is_part(character)
    });
    pieces.map(move |piece| piece.split_at(piece.trim_end_matches(|character| !is_part(character)).len()))
}

fn is_renamed(definition: &str, declared: &str, names: &BTreeMap<&str, &str>) -> bool {
    let is_same = |((word, end), (other, next)): ((&str, &str), (&str, &str))| end == next && (word == other || names.get(word) == Some(&other));
    words(definition).zip_longest(words(declared)).all(|pair| pair.both().is_some_and(is_same))
}
