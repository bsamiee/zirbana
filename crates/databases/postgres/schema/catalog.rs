use core::{fmt::Display, iter, str::FromStr};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::{Connection, PgConnection, types::Json};

use super::{SCHEMAS, changes::Step, digest};
use crate::hazards::{HazardKind, split_path};
use crate::server::{execute, literal, rolled_back};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumString, SerializeDisplay, DeserializeFromStr)]
#[strum(serialize_all = "kebab-case")]
pub enum Kind {
    Schema,
    Type,
    Domain,
    Attribute,
    Sequence,
    SequenceOwner,
    Table,
    Column,
    Default,
    Identity,
    Constraint,
    Index,
    Statistics,
    Partition,
    Inheritance,
    Property,
    RowSecurity,
    ForcedRowSecurity,
    Policy,
    Routine,
    Aggregate,
    Trigger,
    Rule,
    View,
    MaterializedView,
    Comment,
    SecurityLabel,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display, SerializeDisplay, DeserializeFromStr)]
#[display("{kind} {path}")]
pub struct Id {
    pub kind: Kind,
    pub path: String,
}

impl Id {
    fn column(&self, name: &str) -> Self { Self { kind: Kind::Column, path: format!("{}.{name}", self.path) } }
}

impl FromStr for Id {
    type Err = strum::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (kind, path) = text.split_once(' ').ok_or(strum::ParseError::VariantNotFound)?;
        Ok(Self { kind: kind.parse()?, path: path.to_owned() })
    }
}

// --- [OBJECTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    #[default]
    #[display("briefly")]
    Definition,
    #[display("while its rows are read")]
    Scan,
    #[display("while it is built")]
    Build,
    #[display("while it is rewritten")]
    Rewrite,
    #[display("while its rows are filled")]
    Backfill,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Origin {
    #[default]
    Declared,
    Inherited(BTreeMap<Id, Id>),
    Managed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Object {
    pub(crate) parent: Option<Id>,
    #[serde(default)]
    pub(crate) needs: BTreeSet<Id>,
    #[serde(default)]
    pub(crate) origin: Origin,
    #[serde(default)]
    pub(crate) is_inline: bool,
    #[serde(default)]
    pub(crate) is_unfinished: bool,
    #[serde(default)]
    pub(crate) is_reset: bool,
    #[serde(default)]
    pub(crate) ordinal: i16,
    pub(crate) name: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) loss: Option<HazardKind>,
    pub(crate) definition: String,
    pub(crate) create: Option<String>,
    #[serde(default)]
    pub(crate) work: Work,
    pub(crate) following: Option<Alteration>,
    pub(crate) online: Option<Step>,
    pub(crate) completion: Option<Step>,
    pub(crate) beside: Option<Beside>,
    pub(crate) retirement: Option<Retirement>,
    pub(crate) privileges: Option<String>,
    pub(crate) alter: Option<Alteration>,
    pub(crate) drop: Option<String>,
    pub(crate) rename: Option<Rename>,
    #[serde(skip)]
    pub(crate) renaming: Option<String>,
    pub(crate) rights: Option<Rights>,
    #[serde(default)]
    pub(crate) opens: BTreeSet<String>,
    #[serde(default)]
    pub(crate) hides: BTreeSet<String>,
    #[serde(default)]
    pub(crate) detail: Detail,
}

impl Object {
    pub(crate) fn requirements(&self) -> impl Iterator<Item = &Id> { self.needs.iter().chain(&self.parent) }
    pub(crate) const fn column(&self) -> Option<&Column> { if let Detail::Column(column) = &self.detail { Some(column) } else { None } }
    pub(crate) const fn rule(&self) -> Option<&Rule> { if let Detail::Rule(rule) = &self.detail { Some(rule) } else { None } }
    pub(crate) fn view_columns(&self) -> &[ViewColumn] { if let Detail::View(view) = &self.detail { &view.columns } else { &[] } }

    fn signature(&self, id: &Id) -> String { format!("{id}\0{}\0{}", self.definition, self.is_unfinished) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Alteration {
    #[serde(default)]
    pub(crate) within: Vec<String>,
    pub(crate) statement: String,
    #[serde(default)]
    pub(crate) work: Work,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Beside {
    pub(crate) place: Id,
    pub(crate) definition: String,
    pub(crate) build: Step,
    pub(crate) install: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Retirement {
    pub(crate) rename: String,
    pub(crate) former: Step,
    pub(crate) drop: Step,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Rename {
    pub(crate) name: String,
    pub(crate) statement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Rights {
    Owner,
    Caller,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RuleClass {
    NotNull,
    Check,
    Key,
    Exclusion,
    ForeignKey,
    Trigger,
    Rewrite,
    RowSecurity,
    Permissive,
    Restrictive,
}

impl RuleClass {
    const fn reasons(self) -> [Option<Reason>; 2] {
        match self {
            Self::NotNull | Self::Check | Self::Key | Self::Exclusion | Self::ForeignKey => [Some(Reason::Restricts), Some(Reason::Widens)],
            Self::Trigger | Self::Rewrite | Self::RowSecurity | Self::Restrictive => [Some(Reason::Restricts), None],
            Self::Permissive => [None, Some(Reason::Restricts)],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Rule {
    pub(crate) class: RuleClass,
    #[serde(default)]
    is_deferrable: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) columns: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) keys: BTreeSet<String>,
    #[serde(default)]
    pub(crate) is_total: bool,
    #[serde(default)]
    pub(crate) rejects_null: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) references: Option<Reference>,
}

impl Rule {
    fn refuses(&self) -> &BTreeSet<ReferencedChange> { self.references.as_ref().map_or(const { &BTreeSet::new() }, |reference| &reference.refuses) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Reference {
    pub(crate) table: Id,
    refuses: BTreeSet<ReferencedChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ReferencedChange {
    Delete,
    Update,
}

// --- [DETAILS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Detail {
    #[default]
    Plain,
    Table {
        has_children: bool,
    },
    Column(Column),
    Routine(Routine),
    Rule(Rule),
    Sequence(Sequence),
    Type(Type),
    View(View),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Column {
    pub(crate) name: String,
    pub(crate) data_type: String,
    pub(crate) is_not_null: bool,
    #[serde(default, skip_serializing)]
    is_typed_not_null: bool,
    #[serde(default)]
    pub(crate) value: ColumnValue,
    #[serde(default, skip_serializing)]
    pub(crate) keys: BTreeSet<Key>,
}

impl Column {
    pub(crate) const fn is_computed(&self) -> bool { matches!(self.value, ColumnValue::Stored | ColumnValue::Virtual) }

    fn reason(&self, current: &Self) -> Option<Reason> {
        let is_generated = |column: &Self| column.is_computed() || column.value == ColumnValue::IdentityAlways;
        let is_refused = is_generated(current) && !is_generated(self);
        let is_withdrawn = current.is_not_null && current.value == ColumnValue::Absent && self.value != ColumnValue::Absent;
        let value = || (is_refused || is_withdrawn).then(|| Reason::changed(&self.value, &current.value)).flatten();
        Reason::changed(&self.data_type, &current.data_type).or_else(value).or(match (self.is_not_null, current.is_not_null) {
            (false, true) => Some(Reason::Restricts),
            (true, false) => Some(Reason::Widens),
            (true, true) | (false, false) => None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ColumnValue {
    #[default]
    #[display("without a default")]
    Absent,
    #[display("with a default")]
    Default { expression: String, is_volatile: bool },
    #[display("an identity that takes values")]
    IdentityByDefault,
    #[display("generated always")]
    IdentityAlways,
    #[display("generated always")]
    Stored,
    #[display("generated always")]
    Virtual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Key {
    Primary,
    Partition,
    Referenced,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Routine {
    #[serde(flatten)]
    pub(crate) call: Call,
    pub(crate) is_opaque: bool,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Call {
    signature: String,
    pub(crate) defaults: i16,
}

impl Call {
    fn reason(&self, current: &Self) -> Option<Reason> {
        let omissible = |call: &Self| format!("with {} defaults", call.defaults);
        Reason::changed(&self.signature, &current.signature).or_else(|| (current.defaults < self.defaults).then(|| Reason::Changed { from: omissible(self), to: omissible(current) }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Sequence {
    #[serde(default)]
    pub(crate) is_unused: bool,
    pub(crate) position: Option<i64>,
    pub(crate) bounds: [i64; 2],
    pub(crate) owner: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Type {
    #[display("{}", _0.iter().format(", "))]
    Enum(Vec<String>),
    Composed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct View {
    #[serde(default)]
    pub(crate) columns: Vec<ViewColumn>,
    pub(crate) is_updatable: bool,
    pub(crate) is_populated: bool,
    pub(crate) base: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ViewColumn {
    pub(crate) name: String,
    pub(crate) data_type: String,
    pub(crate) base: Option<String>,
    pub(crate) privileges: Option<String>,
}

// --- [CATALOG]

#[derive(Debug, Clone, Copy)]
pub struct Scope<'scope> {
    pub reserved: &'scope [&'scope str] = &[],
    pub schema: Option<&'scope str> = None,
    pub partitioned: &'scope [&'scope str] = &[],
}

impl Scope<'_> {
    pub(crate) fn settings(&self) -> String {
        const FORMATS: &str = "SET LOCAL search_path = ''; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; SET LOCAL intervalstyle = 'postgres'; \
            SET LOCAL bytea_output = 'hex'; SET LOCAL extra_float_digits = 1";
        let Self { reserved, schema, partitioned } = self;
        let own = SCHEMAS.iter().filter(|_| schema.is_none());
        let scope = serde_json::json!({ "reserved": own.chain(*reserved).collect_vec(), "schema": schema, "partitioned": partitioned });
        format!("{FORMATS}; SET LOCAL catalog.scope = {}", literal(&scope.to_string()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Catalog {
    pub(super) objects: BTreeMap<Id, Object>,
    pub reserved: Vec<String>,
    pub unsupported: Vec<String>,
}

impl Catalog {
    pub(crate) const QUERY: &str = include_str!("catalog.sql");

    pub async fn read(connection: &mut PgConnection, scope: &Scope<'_>) -> Result<Self, sqlx::Error> { Self::read_within(connection, scope.settings()).await }

    pub fn is_empty(&self) -> bool { self.objects.iter().all(|(id, object)| id.kind == Kind::External || object.parent.as_ref().is_some_and(|parent| parent.kind == Kind::Schema)) }
    pub fn ids(&self) -> impl Iterator<Item = &Id> { self.objects.keys() }
    pub fn digest(&self) -> String { digest(self.definitions()) }
    pub fn interface(&self) -> Interface { Interface::new(self.objects.iter()) }

    pub(crate) fn get(&self, id: &Id) -> Option<&Object> { self.objects.get(id) }
    pub(crate) fn unusable_indexes(&self) -> impl Iterator<Item = &Id> { self.objects.iter().filter(|(id, object)| id.kind == Kind::Index && object.is_unfinished).map(|(id, _)| id) }

    pub(crate) fn columns<'catalog>(&'catalog self, relation: &'catalog Id) -> impl Iterator<Item = (&'catalog Id, &'catalog Column)> {
        let columns = self.objects.iter().filter(move |(_, object)| object.parent.as_ref() == Some(relation)).filter_map(|(id, object)| Some((object.ordinal, id, object.column()?)));
        columns.sorted_unstable_by_key(|(ordinal, ..)| *ordinal).map(|(_, id, column)| (id, column))
    }

    pub(crate) fn stage(&self, excluded: &BTreeSet<Id>) -> String {
        let is_ours = |id: &Id| !lineage(|id| self.objects.get(id), id).any(|held| excluded.contains(held));
        let is_reached = |id: &Id, object: &Object| object.origin == Origin::Declared && (id.kind != Kind::Index || !object.is_unfinished) && is_ours(id);
        digest(self.objects.iter().filter(|(id, object)| is_reached(id, object)).map(|(id, object)| object.signature(id)))
    }

    pub(super) async fn read_within(connection: &mut PgConnection, scope: String) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        let reading = async {
            execute(&mut transaction, scope).await?;
            sqlx::query_scalar(Self::QUERY).fetch_one(&mut *transaction).await.map(|Json(catalog)| catalog)
        };
        let catalog = reading.await;
        rolled_back(transaction, catalog).await
    }

    pub(super) fn definitions(&self) -> impl Iterator<Item = String> { self.objects.iter().filter(|(_, object)| object.origin != Origin::Managed).map(|(id, object)| object.signature(id)) }
}

// --- [COMPATIBILITY]

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("is missing")]
    Missing,
    #[display("was {from} and is {to}")]
    Changed { from: String, to: String },
    #[display("can refuse a write")]
    Restricts,
    #[display("can hold a value nobody declared")]
    Widens,
}

impl Reason {
    fn changed(from: &(impl Display + PartialEq), to: &(impl Display + PartialEq)) -> Option<Self> {
        let (from, to) = (from.to_string(), to.to_string());
        (from != to).then_some(Self::Changed { from, to })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, derive_more::Display)]
#[display("{object} {reason}")]
pub struct Obstacle {
    pub object: Id,
    pub reason: Reason,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compatibility {
    Compatible { widened: Vec<Obstacle> },
    Incompatible(NEVec<Obstacle>),
    Unrecorded,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Interface(BTreeMap<Id, Term>);

impl Interface {
    pub fn names(&self, id: &Id) -> bool { self.entry(id).is_some_and(|(_, term)| !matches!(term, Term::Rule { .. } | Term::Sequence { is_owned: true })) }

    pub fn compatibility(&self, database: &Self, renamed: &BTreeSet<Id>) -> Compatibility {
        let reached = self.0.keys().filter_map(|id| database.entry(id)).flat_map(|(id, term)| iter::once(id.clone()).chain(term.source())).collect::<BTreeSet<_>>();
        let is_held = |id: &Id| id.kind != Kind::Column || split_path(&id.path).is_some_and(|[relation, ..]| database.entry(&Id { kind: Kind::Table, path: relation.to_owned() }).is_some());
        let changed = self.0.iter().filter(|(id, _)| is_held(id)).filter_map(|(id, known)| Some((id, known.reason(database.entry(id).map(|(_, term)| term))?)));

        let (former, current) = (self.judgements(database, renamed), database.judgements(database, renamed));
        let is_omitted = |id: &Id| !reached.contains(id) && matches!(database.0.get(id), Some(Term::Column { column: Column { is_not_null: false, value: ColumnValue::Absent, .. }, .. }));
        let added = lacking(&current, &former).filter_map(|(table, &Judgement { id, rule, .. })| {
            let is_concerned = rule.columns.is_empty() && reached.contains(table) || rule.columns.iter().any(|column| reached.contains(&table.column(column)));
            let passes = !rule.rejects_null && rule.keys.iter().any(|column| is_omitted(&table.column(column)));
            let refers = rule.references.as_ref().is_some_and(|reference| reached.contains(&reference.table));
            let [reason, _] = rule.class.reasons();
            Some((id, reason.filter(|_| is_concerned && !passes).or_else(|| refers.then_some(Reason::Widens))?))
        });
        let withdrawn = lacking(&former, &current).filter_map(|(table, &Judgement { id, rule, .. })| {
            let is_missed = rule.class != RuleClass::Permissive || database.0.contains_key(&Id { kind: Kind::RowSecurity, path: table.path.clone() });
            let [_, reason] = rule.class.reasons();
            Some((id, reason.filter(|_| is_missed)?))
        });
        let required = database.0.iter().filter_map(|(id, term)| {
            let Term::Column { table, column: Column { name, is_not_null: true, value: ColumnValue::Absent, .. } } = term else { return None };
            (*id == table.column(name) && reached.contains(table) && !reached.contains(id)).then_some((id, Reason::Restricts))
        });

        let obstacles = chain!(changed, added, withdrawn, required).filter(|(object, _)| !renamed.contains(*object)).sorted_by_key(|(object, _)| *object);
        let obstacles = obstacles.map(|(object, reason)| Obstacle { object: object.clone(), reason });
        let is_widened = |Obstacle { object, reason }: &Obstacle| *reason == Reason::Widens || self.0.get(object) == Some(&Term::Sequence { is_owned: true });
        let (widened, blocking) = obstacles.partition::<Vec<_>, _>(is_widened);
        NEVec::try_from_vec(blocking).map_or(Compatibility::Compatible { widened }, Compatibility::Incompatible)
    }

    pub(super) fn new<'schema>(objects: impl Iterator<Item = (&'schema Id, &'schema Object)>) -> Self {
        let objects = objects.filter(|(_, object)| object.origin != Origin::Managed).collect::<BTreeMap<_, _>>();
        let refusing = objects.values().filter(|object| object.rule().is_some_and(|rule| rule.class == RuleClass::NotNull)).filter_map(|object| object.parent.as_ref()).collect::<BTreeSet<_>>();
        let column = |id: &Id| {
            let column = objects.get(id)?.column()?;
            Some(Column { is_not_null: column.is_typed_not_null || refusing.contains(id), ..column.clone() })
        };
        let shown = |view: &Id, base: Option<&Id>, ViewColumn { name, data_type, base: source, .. }: &ViewColumn| {
            let source = base.zip(source.as_ref()).and_then(|(table, source)| Some(Term::Column { table: table.clone(), column: column(&table.column(source))? }));
            let computed = || Column { name: name.clone(), data_type: data_type.clone(), is_not_null: false, is_typed_not_null: false, value: ColumnValue::Virtual, keys: BTreeSet::new() };
            (view.column(name), source.unwrap_or_else(|| Term::Column { table: view.clone(), column: computed() }))
        };
        let terms = objects.iter().flat_map(|(&id, &object)| {
            let base = if let Detail::View(view) = &object.detail { view.base.as_ref() } else { None };
            let term = match &object.detail {
                Detail::Table { .. } => Some(Term::Relation { table: id.clone(), is_updatable: true }),
                Detail::View(view) => Some(Term::Relation { table: base.unwrap_or(id).clone(), is_updatable: view.is_updatable }),
                Detail::Column(_) => object.parent.clone().zip(column(id)).map(|(table, column)| Term::Column { table, column }),
                Detail::Routine(routine) => Some(Term::Routine(routine.call.clone())),
                Detail::Sequence(sequence) => (id.kind == Kind::Sequence).then_some(Term::Sequence { is_owned: sequence.owner.is_some() }),
                Detail::Type(form) => Some(Term::Type(form.clone())),
                Detail::Rule(Rule { class: RuleClass::NotNull, columns, .. }) if !columns.is_empty() => None,
                Detail::Rule(rule) => object.parent.clone().map(|table| Term::Rule { table, definition: object.definition.clone(), rule: rule.clone() }),
                Detail::Plain => None,
            };
            chain!(term.map(|term| (id.clone(), term)), object.view_columns().iter().map(move |column| shown(id, base, column)))
        });
        Self(terms.collect())
    }

    pub(super) fn holds(&self, id: &Id) -> bool { self.0.contains_key(id) }

    fn entry(&self, id: &Id) -> Option<(&Id, &Term)> {
        const RELATIONS: [Kind; 3] = [Kind::Table, Kind::View, Kind::MaterializedView];
        let others = RELATIONS.into_iter().filter(|_| RELATIONS.contains(&id.kind));
        iter::once(id.kind).chain(others).find_map(|kind| self.0.get_key_value(&Id { kind, path: id.path.clone() }))
    }

    fn judgements<'schema>(&'schema self, database: &Self, renamed: &BTreeSet<Id>) -> HashMap<Id, Vec<Judgement<'schema>>> {
        let source = |column: &Id| {
            let Some(Term::Column { table, column }) = database.0.get(column) else { return None };
            let source = table.column(&column.name);
            Some(if renamed.contains(&source) { table.clone() } else { source })
        };
        let judgements = self.0.iter().filter_map(|(id, term)| {
            let Term::Rule { table, definition, rule } = term else { return None };
            let sources = |names: &BTreeSet<String>| names.iter().map(|name| source(&table.column(name))).collect::<Option<BTreeSet<_>>>();
            let (columns, keys) = (sources(&rule.columns)?, sources(&rule.keys)?);
            let (held, current) = database.entry(table)?;
            let table = if held == table { table.clone() } else { current.source()? };
            let is_literal = rule.class != RuleClass::ForeignKey && rule.columns.iter().all(|name| columns.contains(&table.column(name)));
            Some((table, Judgement { id, rule, definition: is_literal.then_some(definition), columns, keys }))
        });
        judgements.into_group_map()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Term {
    Relation { table: Id, is_updatable: bool },
    Column { table: Id, column: Column },
    Rule { table: Id, definition: String, rule: Rule },
    Routine(Call),
    Sequence { is_owned: bool },
    Type(Type),
}

impl Term {
    fn source(&self) -> Option<Id> {
        match self {
            Self::Relation { table, .. } => Some(table.clone()),
            Self::Column { table, column } => Some(table.column(&column.name)),
            Self::Rule { .. } | Self::Routine(_) | Self::Sequence { .. } | Self::Type(_) => None,
        }
    }

    fn reason(&self, current: Option<&Self>) -> Option<Reason> {
        match (self, current) {
            (Self::Relation { is_updatable: true, .. }, Some(Self::Relation { is_updatable: false, .. })) => Some(Reason::Changed { from: "updatable".to_owned(), to: "read-only".to_owned() }),
            (Self::Relation { .. }, Some(Self::Relation { .. })) | (Self::Sequence { .. }, Some(Self::Sequence { .. })) | (Self::Rule { .. }, _) => None,
            (Self::Column { column, .. }, Some(Self::Column { column: current, .. })) => column.reason(current),
            (Self::Routine(known), Some(Self::Routine(current))) => known.reason(current),
            (Self::Type(Type::Enum(known)), Some(Self::Type(Type::Enum(labels)))) if known.iter().all(|label| labels.contains(label)) => (labels.len() > known.len()).then_some(Reason::Widens),
            (Self::Type(known), Some(Self::Type(current))) => Reason::changed(known, current),
            (Self::Relation { .. } | Self::Column { .. } | Self::Routine(_) | Self::Sequence { .. } | Self::Type(_), _) => Some(Reason::Missing),
        }
    }
}

struct Judgement<'schema> {
    id: &'schema Id,
    rule: &'schema Rule,
    definition: Option<&'schema String>,
    columns: BTreeSet<Id>,
    keys: BTreeSet<Id>,
}

impl Judgement<'_> {
    fn covers(&self, other: &Self) -> bool {
        let is_same = || self.columns == other.columns && self.definition.zip(other.definition).is_none_or(|(one, other)| one == other) && self.rule.refuses().is_superset(other.rule.refuses());
        let is_stricter = || self.rule.class == RuleClass::Key && self.rule.is_total && self.keys.is_subset(&other.keys) && (self.rule.rejects_null || !other.rule.rejects_null);
        self.rule.class == other.rule.class && (!self.rule.is_deferrable || other.rule.is_deferrable) && (is_same() || is_stricter())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn lineage<'schema>(object: impl Fn(&Id) -> Option<&'schema Object>, id: &'schema Id) -> impl Iterator<Item = &'schema Id> {
    iter::successors(Some(id), move |held| object(held)?.parent.as_ref())
}

fn lacking<'rules, 'schema>(
    rules: &'rules HashMap<Id, Vec<Judgement<'schema>>>,
    others: &'rules HashMap<Id, Vec<Judgement<'schema>>>,
) -> impl Iterator<Item = (&'rules Id, &'rules Judgement<'schema>)> {
    let is_lacking = |table: &Id, rule: &Judgement<'schema>| !others.get(table).into_iter().flatten().any(|held| held.covers(rule));
    rules.iter().flat_map(|(table, rules)| rules.iter().map(move |rule| (table, rule))).filter(move |(table, rule)| is_lacking(table, rule))
}
