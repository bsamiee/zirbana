use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Either, Itertools, chain};

use super::columns::{Held, Renaming};
use super::objects::{Move, current_path};
use super::pairs::{Arrival, Closing, Conversion, Leaving, Pair, trigger_body};
use super::{Due, Judgement, Limitation, TRIGGER, Transition, column_id, definitions, renamed_objects, trigger_function};
use crate::hazards::split_path;
use crate::schema::catalog::{Catalog, Column, ColumnValue, Id, Kind, Object, Rule, RuleClass, Work};
use crate::schema::changes::{Effect, Mode, Step};
use crate::schema::digest;
use crate::schema::versions::{ColumnRename, SCHEMA, State};
use crate::server::literal;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Table<'schema> {
    pub(super) id: &'schema Id,
    pub(super) path: &'schema str,
    is_leaving: bool,
    function: String,
    installed: Option<&'schema str>,
    pub(super) in_place: Vec<(&'schema str, &'schema str)>,
    computed: Vec<&'schema str>,
    pub(super) pairs: Vec<Pair<'schema>>,
    closings: Vec<Closing<'schema>>,
}

impl<'schema> Table<'schema> {
    pub(super) fn names(&self) -> impl Iterator<Item = &'schema str> {
        chain!(self.pairs.iter().flat_map(|pair| [pair.former.name(), pair.current.name()]), self.closings.iter().filter_map(|closing| closing.dropped), self.computed.iter().copied())
    }

    fn diverged(&self) -> Vec<Limitation> {
        let lost = self.pairs.iter().filter(|pair| self.installed.is_none() && pair.arrival.is_none() && pair.state == State::Synchronized);
        lost.map(|pair| Limitation::Diverged { table: self.id.clone(), former: pair.former.name().to_owned(), current: pair.current.name().to_owned() }).collect()
    }

    fn removal(&self, constraint: &Id) -> String {
        let ([schema, ..], [_, name, _]) = (split_path(self.path).unwrap_or_default(), split_path(&constraint.path).unwrap_or_default());
        if constraint.kind == Kind::Index { format!("DROP INDEX {schema}.{name}") } else { format!("ALTER TABLE {} DROP CONSTRAINT {name}", self.path) }
    }

    fn recorded_state(&self, pairs: &[&Pair<'_>], state: State) -> Option<String> {
        let names = pairs.iter().map(|pair| literal(pair.current.name())).join(", ");
        (!pairs.is_empty()).then(|| format!("UPDATE {}.column_rename SET state = '{state}' WHERE relation = {}::regclass AND current IN ({names})", SCHEMA.name, literal(self.path)))
    }

    fn forgotten_positions(&self) -> String {
        let table = literal(self.path);
        format!("DELETE FROM {}.backfill WHERE relation = {table}::regclass OR relation IN (SELECT relid FROM pg_partition_tree({table}::regclass))", SCHEMA.name)
    }

    fn closing(&self) -> Option<Step> {
        let Self { path, function, is_leaving, pairs, closings, .. } = self;
        let dropped = closings.iter().filter(|_| !is_leaving).filter_map(|closing| closing.dropped).unique().map(|column| format!("DROP COLUMN {column}")).collect_vec();
        let altered = (!dropped.is_empty()).then(|| format!("ALTER TABLE {path} {}", dropped.iter().format(", ")));
        let records = closings.iter().map(|closing| literal(closing.record)).join(", ");
        let forgotten = [format!("DELETE FROM {}.column_rename WHERE relation = {}::regclass AND current IN ({records})", SCHEMA.name, literal(path)), self.forgotten_positions()];
        let remaining = pairs.iter().copied().filter(Pair::is_shared).map(Pair::filled).collect_vec();
        let statements = match remaining.as_slice() {
            [] => chain!([format!("DROP TRIGGER IF EXISTS {TRIGGER} ON {path}")], altered, [format!("DROP FUNCTION IF EXISTS {function}()")], forgotten).collect(),
            remaining => chain!([trigger_function(function, &trigger_body(remaining.iter().copied()))], altered, forgotten).collect(),
        };
        (!closings.is_empty()).then_some(Step { mode: Mode::Transaction(Work::Definition), statements, .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

impl<'schema> Transition<'schema> {
    pub(super) fn tables(&self, moves: &[Move<'schema>], mut renamings: HashMap<&'schema Id, Vec<Renaming<'schema>>>) -> BTreeMap<&'schema Id, Table<'schema>> {
        let recorded = self.records.renames.keys().filter_map(|path| Some(self.live.held(Kind::Table, path)?.0));
        let ids = recorded.chain(renamings.keys().copied()).collect::<BTreeSet<_>>();
        ids.into_iter().map(|id| (id, self.table(id, current_path(moves, id), &renamings.remove(id).unwrap_or_default()))).collect()
    }

    fn table(&self, id: &'schema Id, path: &'schema str, renamings: &[Renaming<'schema>]) -> Table<'schema> {
        let trigger = self.records.renames.get(&id.path).and_then(|renamed| renamed.trigger.as_ref());
        let installed = trigger.filter(|trigger| trigger.is_enabled).map(|trigger| trigger.body.as_str());
        let others = self.records.renames.iter().filter(|(table, _)| **table != id.path).filter_map(|(_, renamed)| Some(renamed.trigger.as_ref()?.function.as_str())).collect_vec();
        let named = |seed: &str| format!("{}.columns_{:.16}", SCHEMA.name, digest([seed]));
        let free = || iter::successors(Some(named(path)), |taken| Some(named(taken))).find(|name| !others.contains(&name.as_str())).unwrap_or_default();
        let names = self.former_views().filter(|view| view.base == id).map(|view| view.id.clone()).chain([id.clone()]).collect_vec();
        let is_leaving = self.declared.held(Kind::Table, path).is_none() && self.versions_naming(&names).is_empty();

        let opened = renamings.iter().filter_map(|renaming| if let Renaming::Opened(pair) = renaming { Some(*pair) } else { None }).collect_vec();
        let joined =
            self.records.columns(id).iter().map(|rename| (rename.former.as_str(), rename.current.as_str())).chain(opened.iter().map(|pair| (pair.former.name(), pair.current.name()))).collect_vec();
        let recorded = self.records.columns(id).iter().filter(|rename| !opened.iter().any(|pair| pair.current.name() == rename.current));
        let (open, closed): (Vec<_>, Vec<_>) = recorded.partition_map(|rename| self.open(id, path, rename, installed.is_some(), &joined));
        let pairs = chain!(open, opened).sorted_by_key(|pair| (pair.former.name(), pair.current.name())).collect_vec();
        let retired =
            renamings.iter().filter_map(|renaming| if let &Renaming::Computed { former, is_used: false } = renaming { Some(Closing { record: former, dropped: Some(former) }) } else { None });
        let closings = chain!(closed, pairs.iter().filter_map(Pair::closing), retired).collect();
        Table {
            id,
            path,
            is_leaving,
            function: trigger.map_or_else(free, |trigger| trigger.function.clone()),
            installed,
            in_place: renamings.iter().filter_map(|renaming| if let Renaming::InPlace { former, current } = renaming { Some((*former, *current)) } else { None }).collect(),
            computed: renamings.iter().filter_map(|renaming| if let Renaming::Computed { former, .. } = renaming { Some(*former) } else { None }).collect(),
            pairs,
            closings,
        }
    }

    fn open(&self, table: &'schema Id, path: &str, rename: &'schema ColumnRename, is_installed: bool, joined: &[(&str, &str)]) -> Either<Pair<'schema>, Closing<'schema>> {
        let closing = |dropped: Option<&Held<'schema>>| Either::Right(Closing { record: &rename.current, dropped: dropped.map(|held| held.side.name()) });
        let (former, current) = match [&rename.former, &rename.current].map(|name| self.held(table, path, name)) {
            [Some(former), Some(current)] => (former, current),
            [former, _] => return closing(former.as_ref().filter(|former| !former.is_used())),
        };
        let is_wanted = |name: &str| self.declared.held_column(path, name).is_some() || self.held(table, path, name).is_some_and(|held| held.is_used());
        let feeds = |held: &Held<'schema>| joined.iter().any(|&(former, current)| former == held.side.name() && current != rename.current && is_wanted(current));
        let leaving = match [&former, &current].map(|held| held.is_used() || feeds(held)) {
            [true, true] if former.side.declared.is_some() && current.side.declared.is_some() => Leaving::Trigger,
            [true, true] => Leaving::Nothing,
            [true, false] => Leaving::Current,
            [false, true] => Leaving::Former,
            [false, false] => return closing(Some(&former)),
        };
        let is_written = || self.records.versions.values().any(|version| current.names.iter().any(|id| version.interface.names(id)));
        let state = if is_installed || is_written() { rename.state } else { State::Filling };
        Either::Left(Pair { former: former.side, current: current.side, conversion: rename.conversion(), state, arrival: None, leaving })
    }

    // --- [STEPS]

    pub(super) fn changes(&self, table: &Table<'schema>) -> Due {
        if table.is_leaving {
            return Due { before: table.closing().into_iter().collect(), ..Due::default() };
        }
        let expansion = self.expansion(table);
        let (relaxed, judging) = self.constraints(table);
        let filled = trigger_body(table.pairs.iter().copied().map(Pair::filled));
        let installed = if expansion.is_some() { Some(trigger_body(table.pairs.iter().copied())) } else { table.installed.map(str::to_owned) };
        let replaced = installed.filter(|body| *body != filled).map(|_| trigger_function(&table.function, &filled));
        let unfilled = table.pairs.iter().filter(|pair| pair.is_unfilled()).collect_vec();
        let fills = unfilled.iter().map(|pair| pair.fill()).collect_vec();
        let finished = table.recorded_state(&unfilled, State::Synchronized).into_iter().flat_map(|recorded| [recorded, table.forgotten_positions()]);
        let synchronized = definitions(chain!(replaced, self.defaults(table), relaxed, finished).collect());
        let effects = |work| vec![Effect { relation: table.path.to_owned(), work, .. }];
        let analyzed = (!fills.is_empty()).then(|| Step {
            mode: Mode::Alone,
            statements: vec![format!("ANALYZE {} ({})", table.path, fills.iter().map(|fill| &fill.column).format(", "))],
            effects: effects(Work::Scan),
        });
        let backfill = (!fills.is_empty()).then(|| Step { mode: Mode::Backfill { relation: table.path.to_owned(), columns: fills }, effects: effects(Work::Backfill), .. });
        let judgements = table.pairs.iter().map(|pair| Judgement { column: column_id(table.path, pair.former.name()), statements: pair.judged() });
        Due {
            before: chain!(expansion, backfill, synchronized, analyzed).collect(),
            after: table.closing().into_iter().collect(),
            renamed: renamed_objects(table.path, table.names()),
            judgements: judgements.filter(|judgement| !judgement.statements.is_empty()).collect(),
            limitations: chain!(self.silent_triggers(table), table.diverged(), judging).collect(),
        }
    }

    fn expansion(&self, table: &Table<'schema>) -> Option<Step> {
        let Table { id, path, function, pairs, installed, .. } = table;
        let openings = pairs.iter().filter_map(|pair| Some((pair, pair.arrival?))).collect_vec();
        if openings.is_empty() && (installed.is_some() || pairs.is_empty()) {
            return None;
        }
        let altered = openings.iter().filter(|(_, arrival)| arrival.is_added()).flat_map(|(pair, arrival)| {
            let Column { name, data_type, value, .. } = pair.current.column;
            let default = self.declared.own_default(&column_id(path, name));
            let is_volatile = matches!(value, ColumnValue::Default { is_volatile: true, .. });
            let given = default.filter(|_| !is_volatile).map_or_default(|default| format!(" DEFAULT {default}"));
            let following = default.filter(|_| is_volatile).map(|default| format!("ALTER COLUMN {name} SET DEFAULT {default}"));
            chain!((*arrival == Arrival::Retyped).then(|| format!("DROP COLUMN {name}")), [format!("ADD COLUMN {name} {data_type}{given}")], following)
        });
        let altered = altered.collect_vec();
        let refilled = openings.iter().filter(|(_, arrival)| !arrival.is_added()).map(|(pair, _)| pair.current.name()).collect::<BTreeSet<_>>();
        let freed = self.live.constraints(&id.path).filter(|(_, rule, _)| rule.columns.iter().any(|column| refilled.contains(column.as_str()))).map(|(id, ..)| table.removal(id));
        let rows = openings.iter().map(|(pair, _)| {
            let [up, down] = pair.conversion.map_or_else(|| ["NULL"; 2].map(str::to_owned), |Conversion { up, down }| [up, down].map(literal));
            format!("({}::regclass, {}, {}, {up}, {down})", literal(path), literal(pair.former.name()), literal(pair.current.name()))
        });
        let recorded = (!openings.is_empty()).then(|| {
            format!(
                "INSERT INTO {}.column_rename (relation, former, current, up, down) VALUES {} \
                 ON CONFLICT (relation, current) DO UPDATE SET (up, down, state) = ROW(excluded.up, excluded.down, excluded.state)",
                SCHEMA.name,
                rows.format(", ")
            )
        });
        let copied = openings.iter().map(|(pair, _)| format!("CALL {}.copy_privileges({}::regclass, {}, {})", SCHEMA.name, literal(path), literal(pair.former.name()), literal(pair.current.name())));
        let lost = pairs.iter().filter(|pair| installed.is_none() && pair.arrival.is_none() && pair.state == State::Filling).collect_vec();
        let statements = chain!(
            freed,
            table.recorded_state(&lost, State::Filling),
            recorded,
            [table.forgotten_positions(), trigger_function(function, &trigger_body(pairs.iter().copied()))],
            (!altered.is_empty()).then(|| format!("ALTER TABLE {path} {}", altered.iter().format(", "))),
            copied,
            [
                format!("CREATE OR REPLACE TRIGGER {TRIGGER} BEFORE INSERT OR UPDATE ON {path} FOR EACH ROW EXECUTE FUNCTION {function}()"),
                format!("ALTER TABLE {path} ENABLE ALWAYS TRIGGER {TRIGGER}"),
            ],
        );
        let work = openings.iter().filter(|(_, arrival)| arrival.is_added()).filter_map(|(pair, _)| self.declared.get(&column_id(path, pair.current.name()))).map(|object| object.work).max();
        Some(Step { mode: Mode::Transaction(work.unwrap_or_default()), statements: statements.collect(), .. })
    }

    fn defaults(&self, table: &Table<'schema>) -> Option<String> {
        let held = table.pairs.iter().flat_map(|pair| [Some(pair.former), (!pair.arrival.is_some_and(Arrival::is_added)).then_some(pair.current)]).flatten();
        let changed = held.filter(|side| side.declared.is_some()).filter_map(|side| {
            let [(id, declared), (_, live)] = [self.declared.held_column(table.path, side.name())?, self.live.held_column(&table.id.path, side.name())?];
            let default = self.declared.own_default(id).map_or_else(|| "DROP DEFAULT".to_owned(), |default| format!("SET DEFAULT {default}"));
            (declared.value != live.value).then(|| format!("ALTER COLUMN {} {default}", declared.name))
        });
        let changed = changed.unique().collect_vec();
        (!changed.is_empty()).then(|| format!("ALTER TABLE {} {}", table.path, changed.iter().format(", ")))
    }

    // --- [LIMITATIONS]

    fn constraints(&self, table: &Table<'schema>) -> (Vec<String>, Vec<Limitation>) {
        let pairs = table.pairs.iter().filter(|pair| pair.is_shared()).filter_map(|pair| Some((pair.by_declaration()?, pair.conversion.is_some()))).collect_vec();
        let names = pairs.iter().map(|([kept, declared], _)| (kept.name(), declared.name())).collect::<BTreeMap<_, _>>();
        let inverse = names.iter().map(|(&kept, &declared)| (declared, kept)).collect::<BTreeMap<_, _>>();
        let converted = pairs.iter().filter(|(_, is_converted)| *is_converted).flat_map(|(sides, _)| sides.map(|side| side.name())).collect::<BTreeSet<_>>();
        let is_converted = |rule: &Rule| rule.columns.iter().any(|column| converted.contains(column.as_str()));
        let concerned = |catalog: &'schema Catalog, path: &str, names: &BTreeMap<&str, &str>| {
            catalog.constraints(path).filter(|(_, rule, _)| rule.columns.iter().any(|column| names.contains_key(column.as_str()))).collect_vec()
        };
        let (held, declared) = (concerned(self.live, &table.id.path, &names), concerned(self.declared, table.path, &inverse));
        let is_kept = |(_, rule, object): &(&Id, &Rule, &Object)| declared.iter().any(|(_, other, next)| rule.class == other.class && is_renamed(&object.definition, &next.definition, &names));
        let is_held = |(_, rule, object): &(&Id, &Rule, &Object)| held.iter().any(|(_, other, former)| rule.class == other.class && is_renamed(&former.definition, &object.definition, &names));

        let relaxed = held.iter().filter(|constraint| !is_kept(constraint) && (constraint.1.class == RuleClass::NotNull || !is_converted(constraint.1)));
        let judging = held.iter().filter(|(_, rule, _)| rule.class != RuleClass::NotNull && is_converted(rule)).map(|constraint| (constraint, &names));
        let judged = declared.iter().filter(|constraint| constraint.1.class != RuleClass::NotNull && is_converted(constraint.1) || !is_held(constraint)).map(|constraint| (constraint, &inverse));
        let limited = chain!(judging, judged).flat_map(|((id, rule, _), names)| {
            let columns = rule.columns.iter().filter_map(|column| names.get(column.as_str()));
            columns.map(|column| Limitation::Constraint { constraint: (*id).clone(), column: (*column).to_owned() }).collect_vec()
        });
        let is_unique = |(_, rule, _): &&(&Id, &Rule, &Object)| rule.class == RuleClass::Key;
        let concerns_key = |rule: &Rule| !rule.is_total || rule.keys.iter().any(|column| names.contains_key(column.as_str()));
        let staying = held.iter().filter(is_unique).filter(|constraint| concerns_key(constraint.1) && (is_converted(constraint.1) || is_kept(constraint)));
        let unique = staying.cartesian_product(declared.iter().filter(is_unique)).filter(|((_, rule, former), (_, other, current))| {
            let keys = rule.keys.iter().map(|column| names.get(column.as_str()).copied().unwrap_or(column.as_str())).collect::<BTreeSet<_>>();
            is_renamed(&former.definition, &current.definition, &names) || !keys.is_empty() && other.keys.iter().map(String::as_str).eq(keys)
        });
        let unique = unique.map(|((former, ..), (current, ..))| Limitation::Uniqueness { former: (*former).clone(), current: (*current).clone() });
        (relaxed.map(|(id, ..)| table.removal(id)).collect(), chain!(limited, unique).collect())
    }

    fn silent_triggers(&self, table: &Table<'schema>) -> Vec<Limitation> {
        let sides = table.pairs.iter().filter(|pair| pair.is_shared()).filter_map(Pair::by_declaration);
        let triggers = sides.flat_map(|[kept, declared]| {
            let triggers = self.declared.rules(table.path).filter(move |(_, rule, _)| rule.class == RuleClass::Trigger && rule.columns.contains(declared.name()));
            triggers.map(move |(id, ..)| Limitation::Trigger { trigger: id.clone(), column: declared.name().to_owned(), other: kept.name().to_owned() })
        });
        triggers.collect()
    }
}
