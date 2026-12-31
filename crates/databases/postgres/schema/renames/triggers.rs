use core::iter;

use itertools::{Itertools, chain};

use super::column_id;
use super::columns::{Link, Name, Table, depth, joined, side};
use crate::schema::catalog::{ColumnValue, Id};
use crate::schema::versions::RenamedColumns;
use crate::server::literal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Omitted<'schema> {
    Refused,
    Null,
    Stable(&'schema str),
    Volatile,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_equal(left: &str, right: &str) -> String { format!("record_image_eq(ROW({left}), ROW({right}))") }

impl<'schema> Name<'schema> {
    fn omitted(&self, links: &[Link<'schema>]) -> Omitted<'schema> {
        let column = self.settled();
        let refuses_null = || column.is_not_null && (self.is_declared() || side(links, self.as_str(), None).all(|name| name.settled().is_not_null));
        match &column.value {
            ColumnValue::Default { is_volatile: true, .. } => Omitted::Volatile,
            ColumnValue::Default { expression, is_volatile: false } => Omitted::Stable(expression.as_str()),
            ColumnValue::Absent | ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault | ColumnValue::Stored | ColumnValue::Virtual if refuses_null() => Omitted::Refused,
            ColumnValue::Absent | ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault | ColumnValue::Stored | ColumnValue::Virtual => Omitted::Null,
        }
    }

    // --- [EXPRESSIONS]

    fn quoted(&self) -> String { if self.as_str().starts_with('"') { self.as_str().to_owned() } else { format!("\"{}\"", self.as_str()) } }

    fn written(&self) -> String { format!("new.{}", self.quoted()) }

    fn cast(&self, expression: &str) -> String {
        let data_type = self.column().data_type.as_str();
        format!("CAST({expression} AS {})", data_type.split_once(" COLLATE ").map_or(data_type, |(data_type, _)| data_type))
    }

    fn is_unchanged(&self) -> String { is_equal(&self.written(), &format!("old.{}", self.quoted())) }

    fn is_given(&self, omitted: Omitted<'_>) -> String {
        match omitted {
            Omitted::Stable(default) => format!("NOT {}", is_equal(&self.written(), &self.cast(default))),
            Omitted::Refused | Omitted::Null | Omitted::Volatile => format!("{} IS NOT NULL", self.written()),
        }
    }

    fn with_variable(&self, statement: &str) -> String { format!("DECLARE {} {} := {}; BEGIN {statement} END;", self.quoted(), self.column().data_type, self.written()) }

    fn assigned(&self, source: &Self, expression: Option<&str>) -> String {
        expression.map_or_else(|| format!("{} := {};", self.written(), source.written()), |expression| source.with_variable(&format!("{} := {expression};", self.written())))
    }
}

// --- [TRIGGER]

impl RenamedColumns {
    pub(super) fn new(links: &[Link<'_>]) -> Self {
        let links = links.iter().sorted_by_cached_key(|link| (depth(links, link.former.as_str()), link.ends().map(Name::as_str))).cloned().collect_vec();
        let roots = links.iter().filter(|link| !link.is_computed()).map(|link| &link.former).unique_by(|name| name.as_str()).filter(|name| depth(&links, name.as_str()) == 1);
        let propagations = roots.map(|root| propagation(root, &links)).collect_vec();
        let body = (!propagations.is_empty()).then(|| format!("\n#variable_conflict use_variable\nBEGIN\n{}\n    RETURN new;\nEND\n", propagations.join("\n")));
        Self { body, columns: links.iter().map(Link::rename).collect() }
    }
}

fn propagation<'schema>(root: &Name<'schema>, links: &[Link<'schema>]) -> String {
    let names = joined(links, root.as_str(), None);
    let (filled, filling): (Vec<_>, Vec<_>) = links.iter().filter(|link| names.contains(link.former.as_str())).partition(|link| link.is_filled);
    let passed = filling.into_iter().map(|link| format!("    {}", link.current.assigned(&link.former, link.up()))).collect_vec();
    if filled.is_empty() {
        return passed.join("\n");
    }

    let written = chain!([root], filled.iter().map(|link| &link.current)).collect_vec();
    let given = written.iter().sorted_by_key(|name| name.omitted(links) == Omitted::Volatile);
    let given = given.map(|name| format!("WHEN {} THEN {}", name.is_given(name.omitted(links)), literal(name.as_str()))).join(" ");
    let left_out = literal(written.iter().find(|name| name.omitted(links) != Omitted::Refused).unwrap_or(&root).as_str());
    let changed = written.iter().map(|name| format!("WHEN NOT {} THEN {}", name.is_unchanged(), literal(name.as_str()))).join(" ");
    let beyond = |link: &Link<'_>| joined(links, link.current.as_str(), Some(link.former.as_str())).into_iter().map(literal).join(", ");
    let upward = filled.iter().rev().map(|link| format!("        IF source IN ({}) THEN {} END IF;", beyond(link), link.former.assigned(&link.current, link.down())));
    let downward = filled.iter().map(|link| {
        let Link { former, current, .. } = link;
        let assigned = current.assigned(former, link.up());
        let assigned = match link.down() {
            None => assigned,
            Some(down) => current.with_variable(&format!("IF {} IS NULL OR NOT {} THEN {assigned} END IF;", current.quoted(), is_equal(&former.written(), &former.cast(down)))),
        };
        format!("        IF source NOT IN ({}) THEN {assigned} END IF;", beyond(link))
    });
    let block = format!(
        "    DECLARE
        source constant text := CASE tg_op WHEN 'INSERT' THEN CASE {given} ELSE {left_out} END ELSE CASE {changed} END END;
    BEGIN
{}
    END;",
        chain!(upward, downward).join("\n")
    );
    chain!([block], passed).join("\n")
}

// --- [JUDGEMENTS]

impl<'schema> Table<'schema> {
    pub(super) fn differing(&self, link: &Link<'schema>) -> Option<String> {
        let [former, current] = link.ends();
        let differs = former.settled().is_computed() != current.settled().is_computed()
            || match link.ends().map(|name| name.omitted(&self.links)) {
                [Omitted::Refused, _] | [_, Omitted::Refused] => false,
                [Omitted::Volatile, _] | [_, Omitted::Volatile] => true,
                [former, current] => link.conversion.is_none() && former != current,
            };
        (differs && self.is_shared(link)).then(|| {
            format!(
                "gives `{}` and `{}` defaults that do not correspond, so an insert that names neither shows no release. Change the default in the release after this rename",
                former.as_str(),
                current.as_str()
            )
        })
    }

    pub(super) fn judgements(&self) -> impl Iterator<Item = (Id, Vec<String>)> {
        let kept_equal = self.links.iter().filter(|link| !link.is_computed());
        kept_equal.map(|link| (column_id(self.path, link.current.as_str()), self.judged(link))).filter(|(_, statements)| !statements.is_empty())
    }

    fn judged(&self, link: &Link<'schema>) -> Vec<String> {
        let Link { former, current, conversion, .. } = link;
        let (is_shared, omitted) = (self.is_shared(link), link.ends().map(|name| name.omitted(&self.links)));
        let [held, given] = omitted;
        let nulls = iter::zip(link.ends(), omitted).skip(usize::from(!is_shared)).filter(|(_, omitted)| matches!(omitted, Omitted::Refused | Omitted::Null));
        let nulls = nulls.map(|(name, _)| format!("SELECT {}", name.cast("NULL"))).unique();
        let table = |name: &str, [source, target]: [&Name<'_>; 2], omitted: Omitted<'_>, expression: &str| {
            let default = if let Omitted::Stable(default) = omitted { format!(" DEFAULT {default}") } else { String::new() };
            let [source, target] = [source, target].map(|name| format!("{} {}", name.as_str(), name.column().data_type));
            format!("CREATE TEMPORARY TABLE {name} ({source}{default}, {target} GENERATED ALWAYS AS ({expression}) STORED)")
        };
        let expressions = conversion.iter().flat_map(|conversion| [table("upward", [former, current], held, &conversion.up), table("downward", [current, former], given, &conversion.down)]);
        let is_ambiguous = conversion.is_some() && is_shared && !omitted.contains(&Omitted::Refused);
        let defaults = is_ambiguous.then(|| {
            let [upward, downward] = [current, former].map(|name| is_equal(&format!("upward.{}", name.as_str()), &format!("downward.{}", name.as_str())));
            [
                "INSERT INTO upward DEFAULT VALUES".to_owned(),
                "INSERT INTO downward DEFAULT VALUES".to_owned(),
                format!(
                    "DO $$ BEGIN ASSERT (SELECT {upward} OR downward.{} IS NOT NULL AND {downward} FROM upward, downward), 'the defaults of both columns do not correspond'; END $$",
                    current.as_str()
                ),
            ]
        });
        chain!(nulls, expressions, defaults.into_iter().flatten()).collect()
    }
}
