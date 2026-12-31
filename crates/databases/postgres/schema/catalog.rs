use core::{fmt::Display, iter, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::{Connection, PgConnection, types::Json};

use super::{SCHEMAS, digest};
use crate::hazards::split_path;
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
    pub(crate) is_unfinished: bool,
    #[serde(default)]
    pub(crate) is_barrier: bool,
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
    pub(crate) rights: Option<Rights>,
    #[serde(default)]
    pub(crate) detail: Detail,
}

impl Object {
    pub(crate) fn requirements(&self) -> impl Iterator<Item = &Id> { self.needs.iter().chain(&self.parent) }

    fn signature(&self, id: &Id) -> String { format!("{id}\0{}\0{}", self.definition, self.is_unfinished) }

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
    Table {
        has_children: bool,
    },
    Column(Column),
    Constraint(Constraint),
    Index(Index),
    Policy(Policy),
    Routine(Routine),
    Sequence(Sequence),
    Type(Type),
    View(View),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Column {
    pub(crate) name: String,
    pub(crate) data_type: String,
    pub(crate) is_not_null: bool,
    #[serde(default)]
    pub(crate) value: ColumnValue,
    #[serde(default, skip_serializing)]
    pub(crate) keys: BTreeSet<Key>,
}

impl Column {
    pub(crate) const fn is_computed(&self) -> bool { matches!(self.value, ColumnValue::Stored | ColumnValue::Virtual) }

    fn obstacle(&self, current: &Self) -> Option<Reason> {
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
pub(crate) struct Constraint {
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
    pub(crate) path: String,
    pub(crate) relation: String,
    pub(crate) keyword: String,
    pub(crate) body: String,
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
    #[serde(flatten)]
    pub(crate) call: Call,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Type {
    #[display("{}", _0.iter().format(", "))]
    Enum(Vec<String>),
    Composed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct View {
    pub(crate) columns: Vec<ViewColumn>,
    pub(crate) is_updatable: bool,
    #[serde(default)]
    pub(crate) is_online: bool,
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

    pub(super) async fn read_within(connection: &mut PgConnection, scope: String) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        let reading = async {
            execute(&mut transaction, scope).await?;
            sqlx::query_scalar(Self::QUERY).fetch_one(&mut *transaction).await.map(|Json(catalog)| catalog)
        };
        let catalog = reading.await;
        rolled_back(transaction, catalog).await
    }

    pub fn is_empty(&self) -> bool { self.objects.iter().all(|(id, object)| id.kind == Kind::External || object.parent.as_ref().is_some_and(|parent| parent.kind == Kind::Schema)) }

    pub fn ids(&self) -> impl Iterator<Item = &Id> { self.objects.keys() }

    pub fn digest(&self) -> String { digest(self.definitions()) }

    pub(crate) fn stage(&self, excluded: &BTreeSet<Id>) -> String {
        let is_ours = |id: &Id| !lineage(&self.objects, id).any(|held| excluded.contains(held));
        let is_reached = |id: &Id, object: &Object| object.origin == Origin::Declared && (id.kind != Kind::Index || !object.is_unfinished) && is_ours(id);
        digest(self.objects.iter().filter(|(id, object)| is_reached(id, object)).map(|(id, object)| object.signature(id)))
    }

    pub(super) fn definitions(&self) -> impl Iterator<Item = String> { self.objects.iter().filter(|(_, object)| object.origin != Origin::Managed).map(|(id, object)| object.signature(id)) }

    // --- [OBJECTS]

    pub(crate) fn get(&self, id: &Id) -> Option<&Object> { self.objects.get(id) }

    pub(crate) fn unusable_indexes(&self) -> impl Iterator<Item = &Id> { self.objects.iter().filter(|(id, object)| id.kind == Kind::Index && object.is_unfinished).map(|(id, _)| id) }

    pub(crate) fn columns<'catalog>(&'catalog self, relation: &'catalog Id) -> impl Iterator<Item = (&'catalog Id, &'catalog Column)> {
        let columns = self.objects.iter().filter(move |(_, object)| object.parent.as_ref() == Some(relation)).filter_map(|(id, object)| Some((object.ordinal, id, object.column()?)));
        columns.sorted_unstable_by_key(|(ordinal, ..)| *ordinal).map(|(_, id, column)| (id, column))
    }

    pub fn interface(&self) -> Interface { Interface::new(self.objects.iter()) }
}

pub(super) fn lineage<'schema>(objects: &'schema BTreeMap<Id, Object>, id: &'schema Id) -> impl Iterator<Item = &'schema Id> {
    iter::successors(Some(id), move |held| objects.get(*held)?.parent.as_ref())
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
pub struct Interface(BTreeMap<Id, Named>);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Named {
    Relation(Relation),
    Routine(Call),
    Type { form: Type, rules: BTreeMap<Id, DeclaredRule> },
    Sequence { is_owned: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Relation {
    is_updatable: bool,
    columns: BTreeMap<String, Column>,
    hidden: BTreeMap<String, Column>,
    rules: BTreeMap<Id, DeclaredRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct DeclaredRule {
    definition: String,
    is_renamed: bool,
    #[serde(flatten)]
    rule: Rule,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Call {
    signature: String,
    pub(crate) defaults: i16,
}

impl Interface {
    pub(super) fn new<'schema>(objects: impl Iterator<Item = (&'schema Id, &'schema Object)> + Clone) -> Self {
        let parts = objects.clone().filter_map(|(id, object)| Some((object.parent.as_ref()?, (id, object)))).into_group_map();
        let parts_of = |id: &Id| parts.get(id).map_or_default(Vec::as_slice);
        let named = objects.filter(|(_, object)| object.origin != Origin::Managed).filter_map(|(id, object)| {
            let named = match &object.detail {
                Detail::Table { .. } => Named::Relation(Relation::of_table(parts_of(id))),
                Detail::View(view) => Named::Relation(Relation::of_view(view, parts_of(id), view.base.as_ref().map(|base| (base.path.as_str(), Relation::of_table(parts_of(base)))))),
                Detail::Routine(routine) => Named::Routine(routine.call.clone()),
                Detail::Type(form) => Named::Type { form: form.clone(), rules: declared_rules(parts_of(id)).collect() },
                Detail::Sequence(sequence) if id.kind == Kind::Sequence => Named::Sequence { is_owned: sequence.owner.is_some() },
                Detail::Plain | Detail::Column(_) | Detail::Constraint(_) | Detail::Index(_) | Detail::Policy(_) | Detail::Sequence(_) => return None,
            };
            Some((id.clone(), named))
        });
        Self(named.collect())
    }

    pub fn names(&self, id: &Id) -> bool {
        match id.kind {
            Kind::Table | Kind::View | Kind::MaterializedView => self.relation(&id.path).is_some(),
            Kind::Column => split_path(&id.path).and_then(|[relation, name, _]| self.relation(relation)?.1.columns.get(name)).is_some(),
            _ => self.0.get(id).is_some_and(|named| !matches!(named, Named::Sequence { is_owned: true })),
        }
    }

    pub(super) fn holds(&self, id: &Id) -> bool { self.0.contains_key(id) }

    fn relation(&self, path: &str) -> Option<(&Id, &Relation)> {
        [Kind::Table, Kind::View, Kind::MaterializedView].into_iter().find_map(|kind| match self.0.get_key_value(&Id { kind, path: path.to_owned() }) {
            Some((id, Named::Relation(relation))) => Some((id, relation)),
            Some(_) | None => None,
        })
    }

    pub fn compatibility(&self, database: &Self, renamed: &BTreeSet<Id>) -> Compatibility {
        let known = self.0.iter().flat_map(|(id, named)| named.obstacles(id, database, renamed));
        let added = database.0.iter().filter_map(|(id, named)| if let Named::Relation(relation) = named { self.relation(&id.path).is_none().then_some(&relation.rules) } else { None });
        let is_referenced = |rule: &Rule| rule.is_enforced() && rule.references.as_ref().is_some_and(|reference| self.relation(&reference.table.path).is_some());
        let referencing = added.flatten().filter(|(_, declared)| is_referenced(&declared.rule)).map(|(id, _)| Obstacle { object: id.clone(), reason: Reason::Widens });
        let is_widened = |Obstacle { object, reason }: &Obstacle| *reason == Reason::Widens || self.0.get(object) == Some(&Named::Sequence { is_owned: true });
        let (widened, blocking) = known.chain(referencing).filter(|obstacle| !renamed.contains(&obstacle.object)).unique().partition::<Vec<_>, _>(is_widened);
        NEVec::try_from_vec(blocking).map_or(Compatibility::Compatible { widened }, Compatibility::Incompatible)
    }
}

impl Reason {
    fn changed(from: &(impl Display + PartialEq), to: &(impl Display + PartialEq)) -> Option<Self> {
        let (from, to) = (from.to_string(), to.to_string());
        (from != to).then_some(Self::Changed { from, to })
    }
}

impl Named {
    fn obstacles(&self, id: &Id, database: &Interface, renamed: &BTreeSet<Id>) -> Vec<Obstacle> {
        let obstacle = |(id, reason): (&Id, Reason)| Obstacle { object: id.clone(), reason };
        let reason = match (self, database.0.get(id)) {
            (Self::Relation(known), _) if let Some((held, current)) = database.relation(&id.path) => return known.obstacles(held, current, renamed).collect(),
            (Self::Routine(known), Some(Self::Routine(current))) => known.obstacle(current),
            (Self::Type { form, rules }, Some(Self::Type { form: current, rules: held })) => {
                let changed = match (form, current) {
                    (Type::Enum(known), Type::Enum(labels)) if known.iter().all(|label| labels.contains(label)) => (labels.len() > known.len()).then_some(Reason::Widens),
                    (known, form) => Reason::changed(known, form),
                };
                let added = held.iter().filter(|(_, held)| held.rule.is_enforced() && !rules.values().any(|known| known.definition == held.definition));
                return changed.map(|reason| (id, reason)).into_iter().chain(added.map(|(id, _)| (id, Reason::Restricts))).map(obstacle).collect();
            }
            (Self::Sequence { .. }, Some(_)) => None,
            (Self::Relation(_) | Self::Routine(_) | Self::Type { .. } | Self::Sequence { .. }, _) => Some(Reason::Missing),
        };
        reason.map(|reason| obstacle((id, reason))).into_iter().collect()
    }
}

impl Call {
    fn obstacle(&self, current: &Self) -> Option<Reason> {
        let omissible = |call: &Self| format!("with {} defaults", call.defaults);
        Reason::changed(&self.signature, &current.signature).or_else(|| (current.defaults < self.defaults).then(|| Reason::Changed { from: omissible(self), to: omissible(current) }))
    }
}

fn declared_rules<'schema>(parts: &[(&'schema Id, &'schema Object)]) -> impl Iterator<Item = (Id, DeclaredRule)> {
    parts.iter().filter_map(|&(id, part)| Some((id.clone(), DeclaredRule { definition: part.definition.clone(), is_renamed: false, rule: part.rule.clone()? })))
}

impl Relation {
    fn of_table(parts: &[(&Id, &Object)]) -> Self {
        let columns = parts.iter().filter_map(|(_, part)| part.column()).map(|column| (column.name.clone(), column.clone()));
        Self { is_updatable: true, columns: columns.collect(), hidden: BTreeMap::new(), rules: declared_rules(parts).collect() }
    }

    fn of_view(view: &View, parts: &[(&Id, &Object)], base: Option<(&str, Self)>) -> Self {
        let (path, columns, rules) = base.map_or_default(|(path, relation)| (path, relation.columns, relation.rules));
        let shown = view.columns.iter().filter_map(|column| Some((column.base.as_deref()?, column.name.as_str()))).collect::<BTreeMap<_, _>>();
        let named = |column: &String| shown.get(column.as_str()).map_or_else(|| format!("{path}.{column}"), |name| (*name).to_owned());
        let all_named = |columns: &BTreeSet<String>| columns.iter().map(named).collect::<BTreeSet<_>>();
        let shown_columns = view.columns.iter().map(|ViewColumn { name, data_type, base, .. }| {
            let column = base.as_ref().and_then(|base| columns.get(base)).cloned();
            (name.clone(), column.unwrap_or_else(|| Column { name: name.clone(), data_type: data_type.clone(), is_not_null: false, value: ColumnValue::Virtual, keys: BTreeSet::new() }))
        });
        let renamed = rules.iter().map(|(id, DeclaredRule { definition, rule, .. })| {
            let is_renamed = rule.columns.iter().any(|column| shown.get(column.as_str()).is_some_and(|name| *name != column));
            let rule = Rule { columns: all_named(&rule.columns), keys: all_named(&rule.keys), ..rule.clone() };
            (id.clone(), DeclaredRule { definition: definition.clone(), is_renamed, rule })
        });
        Self {
            is_updatable: view.is_updatable,
            columns: shown_columns.collect(),
            hidden: columns.iter().filter(|(name, _)| !shown.contains_key(name.as_str())).map(|(name, column)| (named(name), column.clone())).collect(),
            rules: renamed.chain(declared_rules(parts)).collect(),
        }
    }

    fn obstacles<'schema>(&'schema self, held: &'schema Id, current: &'schema Self, renamed: &'schema BTreeSet<Id>) -> impl Iterator<Item = Obstacle> {
        let column_id = move |name: &String| Id { kind: Kind::Column, path: format!("{}.{name}", held.path) };
        let read_only = (self.is_updatable && !current.is_updatable).then(|| (held.clone(), Reason::Changed { from: "updatable".to_owned(), to: "read-only".to_owned() }));
        let columns = self.columns.iter().filter_map(move |(name, known)| {
            let reason = current.columns.get(name).map_or(Some(Reason::Missing), |current| known.obstacle(current))?;
            Some((column_id(name), reason))
        });
        let is_required = move |(name, column): &(&String, &Column)| column.is_not_null && column.value == ColumnValue::Absent && !self.columns.contains_key(*name);
        let own = current.columns.iter().filter(move |_| held.kind == Kind::Table).filter(is_required).map(move |(name, _)| column_id(name));
        let hidden = current.hidden.iter().filter(is_required).map(|(path, _)| Id { kind: Kind::Column, path: path.clone() });
        let is_renamed = move |column: &String| renamed.contains(&column_id(column));
        let added = current.rules.iter().filter(move |(_, rule)| !self.declares(rule) && !self.declares_renamed(rule, is_renamed) && current.restricts(rule, self)).map(|(id, _)| id.clone());
        let is_protected = current.rules.values().any(|held| held.rule.is_enforced() && held.rule.class == RuleClass::RowSecurity);
        let narrowed = self.rules.iter().filter(move |(_, rule)| is_protected && rule.rule.is_enforced() && rule.rule.class == RuleClass::Permissive && !current.declares(rule));
        let narrowed = narrowed.map(|(id, _)| id.clone());
        let withdrawn = self.rules.iter().filter(move |(_, rule)| rule.limits_values() && rule.rule.columns.iter().all(|column| current.columns.contains_key(column)));
        let withdrawn = withdrawn.filter(move |(_, rule)| current.counterparts(rule).next().is_none() && !current.implies(rule)).map(|(id, _)| (id.clone(), Reason::Widens));
        chain!(read_only, columns, chain!(own, hidden, added, narrowed).map(|id| (id, Reason::Restricts)), withdrawn).map(|(object, reason)| Obstacle { object, reason })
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

    fn restricts(&self, declared: &DeclaredRule, known: &Self) -> bool {
        let Rule { class, columns, keys, rejects_null, .. } = &declared.rule;
        let is_named = |column: &String| known.columns.contains_key(column);
        let is_concerned = columns.iter().any(is_named);
        let stays_null = |column: &String| self.columns.get(column).or_else(|| self.hidden.get(column)).is_some_and(|column| !column.is_not_null && column.value == ColumnValue::Absent);
        let passes_null = |compared: &BTreeSet<String>| !rejects_null && compared.intersection(columns).any(|column| !is_named(column) && stays_null(column));
        declared.rule.is_enforced()
            && match class {
                RuleClass::NotNull | RuleClass::Permissive => false,
                RuleClass::Rewrite | RuleClass::RowSecurity | RuleClass::Restrictive => true,
                RuleClass::Check | RuleClass::Trigger => columns.is_empty() || is_concerned,
                RuleClass::ForeignKey => is_concerned && !passes_null(columns),
                RuleClass::Exclusion => is_concerned && !passes_null(keys),
                RuleClass::Key => is_concerned && !passes_null(keys) && !known.implies(declared),
            }
    }
}

impl DeclaredRule {
    fn limits_values(&self) -> bool { self.rule.is_enforced() && matches!(self.rule.class, RuleClass::Check | RuleClass::Key | RuleClass::Exclusion | RuleClass::ForeignKey) }
}
