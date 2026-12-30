use core::{fmt::Display, iter, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::{Connection, PgConnection, types::Json};

use super::{SCHEMAS, digest};
use crate::server::{literal, rolled_back};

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
    Inherited(BTreeSet<Id>),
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
    pub(crate) ordinal: i16,
    pub(crate) definition: String,
    pub(crate) create: String,
    #[serde(default)]
    pub(crate) work: Work,
    pub(crate) following: Option<String>,
    pub(crate) privileges: Option<String>,
    pub(crate) alter: Option<Alteration>,
    pub(crate) drop: Option<String>,
    pub(crate) rename: Option<Rename>,
    pub(crate) rule: Option<Rule>,
    #[serde(default)]
    pub(crate) detail: Detail,
}

impl Object {
    pub(crate) fn requirements(&self) -> impl Iterator<Item = &Id> { self.needs.iter().chain(&self.parent) }

    pub(crate) const fn is_finished(&self) -> bool {
        match &self.detail {
            Detail::Constraint(constraint) => !constraint.is_open,
            Detail::Index(index) => index.is_usable,
            Detail::Plain | Detail::Table(_) | Detail::Column(_) | Detail::Policy(_) | Detail::Routine(_) | Detail::Sequence(_) | Detail::Type(_) | Detail::View(_) => true,
        }
    }

    fn signature(&self, id: &Id) -> String { format!("{id}\0{}\0{}", self.definition, self.is_finished()) }

    pub(crate) const fn column(&self) -> Option<&Column> { if let Detail::Column(column) = &self.detail { Some(column) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Alteration {
    #[serde(default)]
    pub(crate) within: String,
    pub(crate) statement: String,
    #[serde(default)]
    pub(crate) work: Work,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Rename {
    pub(crate) name: String,
    pub(crate) statement: String,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Rule {
    pub(crate) class: RuleClass,
    enforcement: Enforcement,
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
    pub(crate) fn is_enforced(&self) -> bool { self.enforcement > Enforcement::None }

    fn refuses(&self) -> &BTreeSet<ReferencedChange> { self.references.as_ref().map_or(const { &BTreeSet::new() }, |reference| &reference.refuses) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Enforcement {
    None,
    Deferrable,
    Immediate,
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
    Table(Table),
    Column(Column),
    Constraint(Constraint),
    Index(Index),
    Policy(Policy),
    Routine(Routine),
    Sequence(Sequence),
    Type(Type),
    View(View),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct Table {
    pub(crate) is_partitioned: bool,
    pub(crate) is_partition: bool,
    pub(crate) has_children: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Column {
    pub(crate) name: String,
    pub(crate) data_type: String,
    pub(crate) is_not_null: bool,
    pub(crate) value: Option<ColumnValue>,
    pub(crate) keys: BTreeSet<Key>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ColumnValue {
    Default { expression: String, is_volatile: bool },
    IdentityAlways,
    IdentityByDefault,
    Stored { drop_expression: String },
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
pub(crate) struct Constraint {
    pub(crate) is_open: bool,
    pub(crate) is_online: bool,
    pub(crate) validate: String,
    pub(crate) key: Option<IndexedKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct IndexedKey {
    pub(crate) index: Index,
    pub(crate) attach: [String; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Index {
    pub(crate) schema: String,
    pub(crate) name: String,
    pub(crate) relation: String,
    pub(crate) keyword: String,
    pub(crate) body: String,
    pub(crate) is_usable: bool,
    pub(crate) is_online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Policy {
    pub(crate) is_permissive: bool,
    pub(crate) accesses: Vec<Access>,
    pub(crate) rows: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Access {
    Read,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Routine {
    pub(crate) signature: String,
    pub(crate) defaults: i16,
    pub(crate) returns_trigger: bool,
    pub(crate) is_definer: bool,
    pub(crate) is_opaque: bool,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Sequence {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) is_unused: bool,
    pub(crate) position: Option<i64>,
    pub(crate) bounds: [i64; 2],
    pub(crate) owner: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Type {
    Enum { labels: Vec<String>, add: String },
    Composed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct View {
    pub(crate) columns: Vec<ViewColumn>,
    pub(crate) is_updatable: bool,
    #[serde(default)]
    pub(crate) is_online: bool,
    pub(crate) is_populated: bool,
    pub(crate) security: ViewSecurity,
    pub(crate) base: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ViewColumn {
    pub(crate) name: String,
    pub(crate) data_type: String,
    pub(crate) base: Option<String>,
    pub(crate) privileges: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct ViewSecurity {
    pub(crate) is_invoker: bool,
    pub(crate) is_barrier: bool,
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

    pub async fn read(connection: &mut PgConnection, scope: &Scope<'_>) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        let reading = async {
            sqlx::raw_sql(sqlx::AssertSqlSafe(scope.settings())).execute(&mut *transaction).await?;
            sqlx::query_scalar(Self::QUERY).fetch_one(&mut *transaction).await.map(|Json(catalog)| catalog)
        };
        let catalog = reading.await;
        rolled_back(transaction, catalog).await
    }

    #[must_use]
    pub fn is_empty(&self) -> bool { self.objects.iter().all(|(id, object)| id.kind == Kind::External || object.parent.as_ref().is_some_and(|parent| parent.kind == Kind::Schema)) }

    pub fn ids(&self) -> impl Iterator<Item = &Id> { self.objects.keys() }

    #[must_use]
    pub fn digest(&self) -> String { digest(self.definitions()) }

    pub(crate) fn stage(&self) -> String {
        let is_reached = |id: &Id, object: &Object| object.origin != Origin::Managed && (id.kind != Kind::Index || object.is_finished());
        digest(self.objects.iter().filter(|(id, object)| is_reached(id, object)).map(|(id, object)| object.signature(id)))
    }

    pub(super) fn definitions(&self) -> impl Iterator<Item = String> { self.objects.iter().filter(|(_, object)| object.origin != Origin::Managed).map(|(id, object)| object.signature(id)) }

    // --- [OBJECTS]

    pub(crate) fn get(&self, id: &Id) -> Option<&Object> { self.objects.get(id) }

    pub(crate) fn unusable_indexes(&self) -> impl Iterator<Item = &Id> { self.objects.iter().filter(|(id, object)| id.kind == Kind::Index && !object.is_finished()).map(|(id, _)| id) }

    pub(crate) fn columns<'catalog>(&'catalog self, relation: &'catalog Id) -> impl Iterator<Item = (&'catalog Id, &'catalog Column)> {
        let columns = self.objects.iter().filter(move |(_, object)| object.parent.as_ref() == Some(relation)).filter_map(|(id, object)| Some((object.ordinal, id, object.column()?)));
        columns.sorted_unstable_by_key(|(ordinal, ..)| *ordinal).map(|(_, id, column)| (id, column))
    }

    #[must_use]
    pub fn interface(&self) -> Interface { Interface::new(self.objects.iter()) }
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
pub struct Interface {
    relations: BTreeMap<String, Relation>,
    routines: BTreeMap<String, Call>,
    types: BTreeMap<String, DataType>,
    sequences: BTreeSet<String>,
    owned_sequences: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Relation {
    kind: Kind,
    is_updatable: bool,
    columns: BTreeMap<String, Field>,
    required: BTreeMap<String, Id>,
    rules: BTreeMap<Id, DeclaredRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Field {
    data_type: String,
    is_not_null: bool,
    value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
enum Value {
    #[display("without a default")]
    Absent,
    #[display("with a default")]
    Default,
    #[display("an identity that takes values")]
    Identity,
    #[display("generated always")]
    Generated,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct DeclaredRule {
    definition: String,
    is_renamed: bool,
    omissible: BTreeSet<String>,
    #[serde(flatten)]
    rule: Rule,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Call {
    kind: Kind,
    signature: String,
    defaults: i16,
}

impl Call {
    fn obstacle(&self, current: &Self) -> Option<Reason> {
        let omissible = |call: &Self| format!("with {} defaults", call.defaults);
        Reason::changed(&self.signature, &current.signature).or_else(|| (current.defaults < self.defaults).then(|| Reason::Changed { from: omissible(self), to: omissible(current) }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct DataType {
    kind: Kind,
    form: Form,
    rules: BTreeMap<Id, DeclaredRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
enum Form {
    #[display("{}", _0.iter().format(", "))]
    Enum(Vec<String>),
    Composed(String),
}

impl Interface {
    pub(super) fn new<'schema>(objects: impl Iterator<Item = (&'schema Id, &'schema Object)> + Clone) -> Self {
        let parts = objects.clone().filter_map(|(id, object)| Some((object.parent.as_ref()?, (id, object)))).into_group_map();
        let parts_of = |id: &Id| parts.get(id).map_or_default(Vec::as_slice);
        let own = objects.filter(|(_, object)| object.origin != Origin::Managed);
        let relations = own.clone().filter_map(|(id, object)| {
            let relation = match &object.detail {
                Detail::Table(_) => Relation::of_table(id.kind, parts_of(id)),
                Detail::View(view) => {
                    let base = view.base.as_ref().map(|base| (base, Relation::of_table(base.kind, parts_of(base))));
                    Relation::of_view(id.kind, view, parts_of(id), base)
                }
                _ => return None,
            };
            Some((id.path.clone(), relation))
        });
        let routines = own.clone().filter_map(|(id, object)| {
            let Detail::Routine(routine) = &object.detail else { return None };
            Some((id.path.clone(), Call { kind: id.kind, signature: routine.signature.clone(), defaults: routine.defaults }))
        });
        let types = own.clone().filter_map(|(id, object)| {
            let Detail::Type(form) = &object.detail else { return None };
            Some((id.path.clone(), DataType { kind: id.kind, form: Form::from(form), rules: declared_rules(parts_of(id), |_| false) }))
        });
        let (sequences, owned_sequences) = own.filter(|(id, _)| id.kind == Kind::Sequence).partition_map(|(id, object)| match &object.detail {
            Detail::Sequence(Sequence { owner: Some(_), .. }) => Either::Right(id.path.clone()),
            _ => Either::Left(id.path.clone()),
        });
        Self { relations: relations.collect(), routines: routines.collect(), types: types.collect(), sequences, owned_sequences }
    }

    #[must_use]
    pub fn names(&self, id: &Id) -> bool {
        match id.kind {
            Kind::Table | Kind::View | Kind::MaterializedView => self.relations.contains_key(&id.path),
            Kind::Column => id.path.match_indices('.').filter_map(|(at, _)| id.path.split_at_checked(at)).any(|(relation, name)| {
                let held = self.relations.get(relation).zip(name.strip_prefix('.'));
                held.is_some_and(|(relation, name)| relation.columns.contains_key(name))
            }),
            Kind::Routine | Kind::Aggregate => self.routines.contains_key(&id.path),
            Kind::Type | Kind::Domain => self.types.contains_key(&id.path),
            Kind::Sequence => self.sequences.contains(&id.path),
            Kind::Schema
            | Kind::Attribute
            | Kind::SequenceOwner
            | Kind::Default
            | Kind::Identity
            | Kind::Constraint
            | Kind::Index
            | Kind::Statistics
            | Kind::Partition
            | Kind::Inheritance
            | Kind::Property
            | Kind::RowSecurity
            | Kind::ForcedRowSecurity
            | Kind::Policy
            | Kind::Trigger
            | Kind::Rule
            | Kind::Comment
            | Kind::SecurityLabel
            | Kind::External => false,
        }
    }

    pub(super) fn relation_kind(&self, path: &str) -> Option<Kind> { self.relations.get(path).map(|relation| relation.kind) }

    #[must_use]
    pub fn compatibility(&self, database: &Self, renamed: &BTreeSet<Id>) -> Compatibility {
        let relations = self.relations.iter().flat_map(|(path, known)| match database.relations.get(path) {
            Some(current) => Either::Left(known.obstacles(path, current, renamed)),
            None => Either::Right(iter::once((Id { kind: known.kind, path: path.clone() }, Reason::Missing))),
        });
        let added = database.relations.iter().filter(|(path, _)| !self.relations.contains_key(*path)).flat_map(|(_, relation)| &relation.rules);
        let referencing = added.filter(|(_, DeclaredRule { rule, .. })| rule.is_enforced() && rule.references.as_ref().is_some_and(|reference| self.relations.contains_key(&reference.table.path)));
        let routines = self.routines.iter().filter_map(|(path, known)| {
            let reason = database.routines.get(path).map_or(Some(Reason::Missing), |current| known.obstacle(current))?;
            Some((Id { kind: known.kind, path: path.clone() }, reason))
        });
        let types = self.types.iter().flat_map(|(path, known)| known.obstacles(&Id { kind: known.kind, path: path.clone() }, database.types.get(path)));
        let [sequences, owned_sequences] = [&self.sequences, &self.owned_sequences].map(|sequences| {
            let missing = sequences.iter().filter(move |path| !database.sequences.contains(*path) && !database.owned_sequences.contains(*path));
            missing.map(|path| (Id { kind: Kind::Sequence, path: path.clone() }, Reason::Missing))
        });
        let obstacles = chain!(relations, referencing.map(|(id, _)| (id.clone(), Reason::Widens)), routines, types, sequences);
        let (widened, blocking) = obstacles.filter(|(object, _)| !renamed.contains(object)).unique().partition::<Vec<_>, _>(|(_, reason)| *reason == Reason::Widens);
        let [blocking, widened] =
            [blocking, widened.into_iter().chain(owned_sequences).collect()].map(|obstacles| obstacles.into_iter().map(|(object, reason)| Obstacle { object, reason }).collect::<Vec<_>>());
        NEVec::try_from_vec(blocking).map_or(Compatibility::Compatible { widened }, Compatibility::Incompatible)
    }
}

impl Reason {
    fn changed(from: &(impl Display + PartialEq), to: &(impl Display + PartialEq)) -> Option<Self> {
        let (from, to) = (from.to_string(), to.to_string());
        (from != to).then_some(Self::Changed { from, to })
    }
}

fn declared_rules(parts: &[(&Id, &Object)], stays_null: impl Fn(&str) -> bool) -> BTreeMap<Id, DeclaredRule> {
    let rules = parts.iter().filter_map(|&(id, part)| {
        let rule = part.rule.clone()?;
        let omissible = rule.columns.iter().filter(|column| stays_null(column)).cloned().collect();
        Some((id.clone(), DeclaredRule { definition: part.definition.clone(), is_renamed: false, omissible, rule }))
    });
    rules.collect()
}

impl Relation {
    fn of_table(kind: Kind, parts: &[(&Id, &Object)]) -> Self {
        let columns = || parts.iter().filter_map(|(id, part)| Some((*id, part.column()?)));
        let fields = columns().map(|(_, column)| (column.name.clone(), Field::from(column))).collect::<BTreeMap<_, _>>();
        let required = columns().filter(|(_, column)| column.is_not_null && column.value.is_none()).map(|(id, column)| (column.name.clone(), id.clone()));
        let rules = declared_rules(parts, |column| fields.get(column).is_some_and(|field| !field.is_not_null && field.value == Value::Absent));
        Self { kind, is_updatable: true, columns: fields, required: required.collect(), rules }
    }

    fn of_view(kind: Kind, view: &View, parts: &[(&Id, &Object)], base: Option<(&Id, Self)>) -> Self {
        let (path, base) = base.map(|(id, relation)| (id.path.as_str(), relation)).unzip();
        let base = base.unwrap_or_else(|| Self { kind, is_updatable: false, columns: BTreeMap::new(), required: BTreeMap::new(), rules: BTreeMap::new() });
        let shown = view.columns.iter().filter_map(|column| Some((column.base.as_deref()?, column.name.as_str()))).collect::<BTreeMap<_, _>>();
        let named = |column: &String| shown.get(column.as_str()).map_or_else(|| format!("{}.{column}", path.unwrap_or_default()), |name| (*name).to_owned());
        let all_named = |columns: &BTreeSet<String>| columns.iter().map(named).collect::<BTreeSet<_>>();
        let columns = view.columns.iter().map(|ViewColumn { name, data_type, base: column, .. }| {
            let field = column.as_ref().and_then(|column| base.columns.get(column)).cloned();
            (name.clone(), field.unwrap_or_else(|| Field { data_type: data_type.clone(), is_not_null: false, value: Value::Generated }))
        });
        let rules = base.rules.iter().map(|(id, held)| {
            let is_renamed = held.rule.columns.iter().any(|column| shown.get(column.as_str()).is_some_and(|name| *name != column));
            let rule = Rule { columns: all_named(&held.rule.columns), keys: all_named(&held.rule.keys), ..held.rule.clone() };
            (id.clone(), DeclaredRule { definition: held.definition.clone(), is_renamed, omissible: all_named(&held.omissible), rule })
        });
        Self {
            kind,
            is_updatable: view.is_updatable,
            columns: columns.collect(),
            required: base.required.iter().filter(|(column, _)| !shown.contains_key(column.as_str())).map(|(column, id)| (named(column), id.clone())).collect(),
            rules: rules.chain(declared_rules(parts, |_| false)).collect(),
        }
    }

    fn obstacles<'schema>(&'schema self, path: &'schema str, current: &'schema Self, renamed: &'schema BTreeSet<Id>) -> impl Iterator<Item = (Id, Reason)> {
        let read_only =
            (self.is_updatable && !current.is_updatable).then(|| (Id { kind: current.kind, path: path.to_owned() }, Reason::Changed { from: "updatable".to_owned(), to: "read-only".to_owned() }));
        let columns = self.columns.iter().filter_map(move |(name, known)| {
            let reason = current.columns.get(name).map_or(Some(Reason::Missing), |current| known.obstacle(current))?;
            Some((Id { kind: Kind::Column, path: format!("{path}.{name}") }, reason))
        });
        let required = current.required.iter().filter(|(name, _)| !self.columns.contains_key(*name)).map(|(_, id)| id);
        let is_renamed = move |column: &String| renamed.contains(&Id { kind: Kind::Column, path: format!("{path}.{column}") });
        let added = current.rules.iter().filter(move |(_, rule)| !self.declares(rule) && !self.declares_renamed(rule, is_renamed) && rule.restricts(self)).map(|(id, _)| id);
        let is_protected = current.rules.values().any(|held| held.rule.is_enforced() && held.rule.class == RuleClass::RowSecurity);
        let narrowed = self.rules.iter().filter(move |(_, rule)| is_protected && rule.rule.is_enforced() && rule.rule.class == RuleClass::Permissive && !current.declares(rule)).map(|(id, _)| id);
        let withdrawn = self.rules.iter().filter(move |(_, rule)| rule.limits_values() && rule.rule.columns.iter().all(|column| current.columns.contains_key(column)));
        let withdrawn = withdrawn.filter(move |(_, rule)| current.counterparts(rule).next().is_none() && !current.implies(rule)).map(|(id, _)| (id.clone(), Reason::Widens));
        chain!(read_only, columns, chain!(required, added, narrowed).map(|id| (id.clone(), Reason::Restricts)), withdrawn)
    }

    fn counterparts(&self, rule: &DeclaredRule) -> impl Iterator<Item = &Rule> {
        let held = self.rules.values().filter(move |held| held.rule.is_enforced() && held.rule.class == rule.rule.class);
        let equal = held.filter(move |held| match rule.rule.class {
            RuleClass::ForeignKey => held.rule.columns == rule.rule.columns,
            _ if rule.is_renamed || held.is_renamed => held.rule.columns == rule.rule.columns,
            _ => held.definition == rule.definition,
        });
        equal.map(|held| &held.rule)
    }

    fn declares(&self, rule: &DeclaredRule) -> bool { self.counterparts(rule).any(|held| rule.rule.enforcement <= held.enforcement && held.refuses().is_superset(rule.rule.refuses())) }

    fn declares_renamed(&self, DeclaredRule { rule, .. }: &DeclaredRule, is_renamed: impl Fn(&String) -> bool) -> bool {
        let names_renamed = |held: &Rule| held.columns.iter().any(&is_renamed);
        let others = |held: &Rule| [&held.columns, &held.keys].map(|names| names.iter().filter(|name| !is_renamed(name)).cloned().collect::<BTreeSet<_>>());
        let is_same = |held: &Rule| held.class == rule.class && rule.enforcement <= held.enforcement && names_renamed(held) && others(held) == others(rule);
        names_renamed(rule) && self.rules.values().any(|held| is_same(&held.rule))
    }

    fn implies(&self, DeclaredRule { rule, .. }: &DeclaredRule) -> bool {
        let is_stricter = |held: &Rule| held.is_total && held.keys.is_subset(&rule.keys) && rule.enforcement <= held.enforcement && (held.rejects_null || !rule.rejects_null);
        self.rules.values().any(|held| held.rule.is_enforced() && held.rule.class == RuleClass::Key && is_stricter(&held.rule))
    }
}

impl From<&Column> for Field {
    fn from(column: &Column) -> Self {
        let value = match column.value {
            None => Value::Absent,
            Some(ColumnValue::Default { .. }) => Value::Default,
            Some(ColumnValue::IdentityByDefault) => Value::Identity,
            Some(ColumnValue::IdentityAlways | ColumnValue::Stored { .. } | ColumnValue::Virtual) => Value::Generated,
        };
        Self { data_type: column.data_type.clone(), is_not_null: column.is_not_null, value }
    }
}

impl Field {
    fn obstacle(&self, current: &Self) -> Option<Reason> {
        let is_refused = current.value == Value::Generated && self.value != Value::Generated;
        let is_withdrawn = current.value == Value::Absent && self.value != Value::Absent && current.is_not_null;
        Reason::changed(&self.data_type, &current.data_type).or_else(|| (is_refused || is_withdrawn).then(|| Reason::changed(&self.value, &current.value)).flatten()).or(
            match (self.is_not_null, current.is_not_null) {
                (false, true) => Some(Reason::Restricts),
                (true, false) => Some(Reason::Widens),
                (true, true) | (false, false) => None,
            },
        )
    }
}

impl DeclaredRule {
    fn limits_values(&self) -> bool { self.rule.is_enforced() && matches!(self.rule.class, RuleClass::Check | RuleClass::Key | RuleClass::Exclusion | RuleClass::ForeignKey) }

    fn restricts(&self, known: &Relation) -> bool {
        let Rule { class, columns, keys, rejects_null, .. } = &self.rule;
        let is_named = |column: &String| known.columns.contains_key(column);
        let is_concerned = columns.iter().any(is_named);
        let passes_null = |compared: &BTreeSet<String>| !rejects_null && compared.intersection(&self.omissible).any(|column| !is_named(column));
        self.rule.is_enforced()
            && match class {
                RuleClass::NotNull | RuleClass::Permissive => false,
                RuleClass::Rewrite | RuleClass::RowSecurity | RuleClass::Restrictive => true,
                RuleClass::Check | RuleClass::Trigger => columns.is_empty() || is_concerned,
                RuleClass::ForeignKey => is_concerned && !passes_null(columns),
                RuleClass::Exclusion => is_concerned && !passes_null(keys),
                RuleClass::Key => is_concerned && !passes_null(keys) && !known.implies(self),
            }
    }
}

impl From<&Type> for Form {
    fn from(form: &Type) -> Self {
        match form {
            Type::Enum { labels, .. } => Self::Enum(labels.clone()),
            Type::Composed(form) => Self::Composed(form.clone()),
        }
    }
}

impl DataType {
    fn obstacles(&self, id: &Id, current: Option<&Self>) -> Vec<(Id, Reason)> {
        let Some(current) = current else { return vec![(id.clone(), Reason::Missing)] };
        let form = match (&self.form, &current.form) {
            (Form::Enum(known), Form::Enum(labels)) if known.iter().all(|label| labels.contains(label)) => (labels.len() > known.len()).then_some(Reason::Widens),
            (known, form) => Reason::changed(known, form),
        };
        let added =
            current.rules.iter().filter(|(_, rule)| rule.rule.is_enforced() && !self.rules.values().any(|held| held.definition == rule.definition)).map(|(id, _)| (id.clone(), Reason::Restricts));
        form.map(|reason| (id.clone(), reason)).into_iter().chain(added).collect()
    }
}
