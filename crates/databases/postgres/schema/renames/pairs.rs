use itertools::{Itertools, chain};

use crate::schema::catalog::{Column, ColumnValue, Id};
use crate::schema::changes::Fill;
use crate::schema::versions::State;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COLUMNS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Conversion<'schema> {
    pub(super) up: &'schema str,
    pub(super) down: &'schema str,
}

impl Conversion<'_> {
    pub(super) const fn inverted(self) -> Self { Self { up: self.down, down: self.up } }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Source<'schema> {
    pub(super) column: &'schema Column,
    pub(super) declared: Option<&'schema Column>,
}

impl<'schema> Source<'schema> {
    fn settled(&self) -> &'schema Column { self.declared.unwrap_or(self.column) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Omitted<'schema> {
    Refused,
    Null,
    Stable(&'schema str),
    Volatile,
}

impl<'schema> Omitted<'schema> {
    const fn new(column: &'schema Column, refuses_null: bool) -> Self {
        match &column.value {
            Some(ColumnValue::Default { is_volatile: true, .. }) => Self::Volatile,
            Some(ColumnValue::Default { expression, is_volatile: false }) => Self::Stable(expression.as_str()),
            Some(ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault | ColumnValue::Stored { .. } | ColumnValue::Virtual) | None if refuses_null => Self::Refused,
            Some(ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault | ColumnValue::Stored { .. } | ColumnValue::Virtual) | None => Self::Null,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Side<'schema> {
    pub(super) name: &'schema str,
    pub(super) is_declared: bool,
    data_type: &'schema str,
    omitted: Omitted<'schema>,
}

impl<'schema> Side<'schema> {
    fn new(source: Source<'schema>, other: Source<'schema>) -> Self {
        let (Column { name, data_type, .. }, is_declared) = (source.column, source.declared.is_some());
        let keeps_not_null = is_declared || other.settled().is_not_null;
        Self { name, is_declared, data_type, omitted: Omitted::new(source.settled(), source.settled().is_not_null && keeps_not_null) }
    }

    fn quoted(&self) -> String { if self.name.starts_with('"') { self.name.to_owned() } else { format!("\"{}\"", self.name) } }

    fn cast(&self, expression: &str) -> String { format!("CAST({expression} AS {})", self.data_type.split_once(" COLLATE ").map_or(self.data_type, |(data_type, _)| data_type)) }

    fn is_default(&self) -> String {
        let written = format!("new.{}", self.quoted());
        match self.omitted {
            Omitted::Stable(default) => is_equal(&written, &self.cast(default)),
            Omitted::Refused | Omitted::Null | Omitted::Volatile => format!("{written} IS NULL"),
        }
    }

    fn is_unchanged(&self) -> String { is_equal(&format!("new.{}", self.quoted()), &format!("old.{}", self.quoted())) }

    fn declaration(&self) -> String { format!("DECLARE {name} {} := new.{name}; BEGIN", self.data_type, name = self.quoted()) }

    fn assignment(&self, source: &Self, expression: Option<&str>) -> String {
        match expression {
            None => format!("new.{} := new.{};", self.quoted(), source.quoted()),
            Some(expression) => format!("{} new.{} := {expression}; END;", source.declaration(), self.quoted()),
        }
    }
}

// --- [PAIRS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leaving {
    Nothing,
    Trigger,
    Former,
    Current,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Closing<'schema> {
    pub(super) record: &'schema str,
    pub(super) dropped: Option<&'schema str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Arrival {
    Added,
    Retyped,
    Refilled,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Opening<'schema> {
    pub(super) id: &'schema Id,
    pub(super) column: &'schema Column,
    pub(super) arrival: Arrival,
}

impl Opening<'_> {
    pub(super) const fn is_added(&self) -> bool { matches!(self.arrival, Arrival::Added | Arrival::Retyped) }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Pair<'schema> {
    pub(super) former: Side<'schema>,
    pub(super) current: Side<'schema>,
    pub(super) conversion: Option<Conversion<'schema>>,
    pub(super) state: State,
    pub(super) opening: Option<Opening<'schema>>,
    pub(super) leaving: Leaving,
}

impl<'schema> Pair<'schema> {
    pub(super) fn new([former, current]: [Source<'schema>; 2], conversion: Option<Conversion<'schema>>, state: State, leaving: Leaving) -> Self {
        Self { former: Side::new(former, current), current: Side::new(current, former), conversion, state, opening: None, leaving }
    }

    pub(super) const fn is_shared(&self) -> bool { matches!(self.leaving, Leaving::Nothing) }

    pub(super) fn is_unfilled(&self) -> bool { self.state == State::Filling && self.leaving != Leaving::Current }

    pub(super) fn filled(self) -> Self { Self { state: if self.is_unfilled() { State::Synchronized } else { self.state }, ..self } }

    pub(super) fn fill(&self) -> Fill { Fill { column: self.current.name.to_owned(), expression: self.conversion.map_or(self.former.name, |conversion| conversion.up).to_owned() } }

    pub(super) const fn closing(&self) -> Option<Closing<'schema>> {
        let dropped = match self.leaving {
            Leaving::Nothing => return None,
            Leaving::Trigger => None,
            Leaving::Former => Some(self.former.name),
            Leaving::Current => Some(self.current.name),
        };
        Some(Closing { record: self.current.name, dropped })
    }

    pub(super) const fn by_declaration(&self) -> Option<[Side<'schema>; 2]> {
        match (self.former.is_declared, self.current.is_declared) {
            (false, true) => Some([self.former, self.current]),
            (true, false) => Some([self.current, self.former]),
            (true, true) | (false, false) => None,
        }
    }

    // --- [TRIGGER]

    fn body(&self) -> String {
        let Self { former, current, conversion, state, .. } = self;
        let (up, down) = (conversion.map(|conversion| conversion.up), conversion.map(|conversion| conversion.down));
        match state {
            State::Filling => format!("    {}", current.assignment(former, up)),
            State::Synchronized => {
                let label = current.quoted();
                let is_consistent = down.map_or_default(|down| {
                    let is_equal = is_equal(&format!("new.{}", former.quoted()), &former.cast(down));
                    format!("\n        {} EXIT {label} WHEN {label} IS NOT NULL AND {is_equal}; END;", current.declaration())
                });
                let is_former = match (former.omitted, current.omitted) {
                    (_, Omitted::Refused) => format!("new.{label} IS NULL"),
                    (Omitted::Refused, _) => format!("new.{} IS NOT NULL", former.quoted()),
                    _ => format!("{} OR NOT {}", current.is_default(), former.is_default()),
                };
                format!(
                    "    <<{label}>>
    DECLARE
        is_former constant boolean := CASE tg_op WHEN 'INSERT' THEN {is_former} ELSE NOT {} END;
    BEGIN
        EXIT {label} WHEN tg_op = 'UPDATE' AND NOT is_former AND {};{is_consistent}
        IF is_former THEN {} ELSE {} END IF;
    END;",
                    former.is_unchanged(),
                    current.is_unchanged(),
                    current.assignment(former, up),
                    former.assignment(current, down),
                )
            }
        }
    }

    // --- [JUDGEMENTS]

    pub(super) fn differing_defaults(&self) -> Option<String> {
        let differs = match (self.former.omitted, self.current.omitted) {
            (Omitted::Refused, _) | (_, Omitted::Refused) => false,
            (Omitted::Volatile, _) | (_, Omitted::Volatile) => true,
            (former, current) => self.conversion.is_none() && former != current,
        };
        let [former, current] = [self.former, self.current].map(|side| side.name);
        (self.is_shared() && differs)
            .then(|| format!("gives `{former}` and `{current}` defaults that do not correspond, so an insert that names neither shows no release. Change the default in the release after this rename"))
    }

    pub(super) fn judged(&self) -> Vec<String> {
        let Self { former, current, conversion, .. } = self;
        let nulls = [self.is_shared().then_some(former), Some(current)].into_iter().flatten().filter(|side| matches!(side.omitted, Omitted::Refused | Omitted::Null));
        let nulls = nulls.map(|side| format!("SELECT {}", side.cast("NULL"))).unique();
        let table = |name: &str, source: &Side<'_>, target: &Side<'_>, expression: &str| {
            let default = if let Omitted::Stable(default) = source.omitted { format!(" DEFAULT {default}") } else { String::new() };
            format!("CREATE TEMPORARY TABLE {name} ({} {}{default}, {} {} GENERATED ALWAYS AS ({expression}) STORED)", source.name, source.data_type, target.name, target.data_type)
        };
        let expressions = conversion.map(|Conversion { up, down }| [table("upward", former, current, up), table("downward", current, former, down)]);
        let is_ambiguous = self.is_shared() && ![former, current].map(|side| side.omitted).contains(&Omitted::Refused);
        let defaults = conversion.filter(|_| is_ambiguous).map(|_| {
            let [upward, downward] = [current, former].map(|side| is_equal(&format!("upward.{}", side.name), &format!("downward.{}", side.name)));
            [
                "INSERT INTO upward DEFAULT VALUES".to_owned(),
                "INSERT INTO downward DEFAULT VALUES".to_owned(),
                format!("DO $$ BEGIN ASSERT (SELECT {upward} OR downward.{} IS NOT NULL AND {downward} FROM upward, downward), 'the defaults of both columns do not correspond'; END $$", current.name),
            ]
        });
        chain!(nulls, expressions.into_iter().flatten(), defaults.into_iter().flatten()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_equal(left: &str, right: &str) -> String { format!("record_image_eq(ROW({left}), ROW({right}))") }

pub(super) fn trigger_body<'schema>(pairs: impl IntoIterator<Item = Pair<'schema>>) -> String {
    format!("\n#variable_conflict use_variable\nBEGIN\n{}    RETURN new;\nEND\n", pairs.into_iter().format_with("", |pair, out| out(&format_args!("{}\n", pair.body()))))
}
