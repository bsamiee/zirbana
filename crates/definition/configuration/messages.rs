use core::{cmp::Reverse, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use heck::AsUpperCamelCase;
use itertools::{Either, Itertools, izip};
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::app::App;
use zirbana::reference::{Address, Segment};
use zirbana::resource::message::{Form, Integer, JsonType, JsonTypeSet, Object, Reference, Scalar, Subschema, json_type};
use zirbana::resource::queue::Role;

use crate::messages::schemas::{Alternatives, Facts, Scope, marks};
use crate::names::{pascal, unique_name};

// --- [MODULES] -------------------------------------------------------------------------

mod schemas;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANNOTATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Direction {
    Sent,
    Received,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Type {
    Any,
    Scalar(Scalar),
    Constants(Vec<Value>),
    Word { name: String, word: String },
    List(Box<Self>),
    Map { names: Option<String>, values: Box<Self> },
    Tuple { name: String, items: Vec<Self> },
    Nullable(Box<Self>),
    Named(String),
}

impl Type {
    pub(crate) fn parts(&self) -> Vec<&Self> {
        let inner = match self {
            Self::List(part) | Self::Map { values: part, .. } | Self::Nullable(part) => part.parts(),
            Self::Tuple { items, .. } => items.iter().flat_map(Self::parts).collect(),
            Self::Any | Self::Scalar(_) | Self::Constants(_) | Self::Word { .. } | Self::Named(_) => Vec::new(),
        };
        iter::once(self).chain(inner).collect()
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        let names = self.parts().into_iter();
        names.filter_map(|part| if let Self::Named(name) | Self::Map { names: Some(name), .. } = part { Some(name.as_str()) } else { None })
    }

    fn nullable(self) -> Self {
        match self {
            Self::Any | Self::Nullable(_) | Self::Scalar(Scalar::Null) => self,
            value => Self::Nullable(Box::new(value)),
        }
    }
}

// --- [DECLARATIONS]

#[derive(Debug)]
pub(crate) struct Declaration {
    pub(crate) description: Option<String>,
    pub(crate) body: Body,
}

#[derive(Debug)]
pub(crate) enum Body {
    Record { fields: Vec<Field>, others: Others },
    Words { words: Vec<Word>, is_open: bool },
    Union(Union),
    Alias(Type),
}

impl Body {
    pub(crate) fn annotations(&self) -> Vec<&Type> {
        match self {
            Self::Record { fields, others } => fields.iter().map(|field| &field.annotation).chain(others.typed()).collect(),
            Self::Words { .. } => Vec::new(),
            Self::Union(union) => union.cases.iter().map(|case| &case.annotation).collect(),
            Self::Alias(target) => vec![target],
        }
    }
}

#[derive(Debug)]
pub(crate) struct Field {
    pub(crate) key: String,
    pub(crate) description: Option<String>,
    pub(crate) is_required: bool,
    pub(crate) is_deprecated: bool,
    pub(crate) annotation: Type,
}

#[derive(Debug)]
pub(crate) enum Others {
    Allowed,
    Refused,
    Typed(Type),
}

impl Others {
    pub(crate) const fn typed(&self) -> Option<&Type> { if let Self::Typed(value) = self { Some(value) } else { None } }
}

#[derive(Debug)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) description: Option<String>,
}

// --- [UNIONS]

#[derive(Debug)]
pub(crate) struct Union {
    pub(crate) cases: Vec<Case>,
    pub(crate) tag: Option<Tag>,
    pub(crate) is_open: bool,
}

impl Union {
    pub(crate) fn is_read_by_mark(&self) -> bool {
        let is_marked = self.cases.iter().all(|case| case.mark.is_some());
        self.tag.is_none() && is_marked && self.cases.iter().any(|case| matches!(case.mark, Some(Mark::Constant { .. } | Mark::Property(_))))
    }
}

#[derive(Debug)]
pub(crate) enum Tag {
    Internal(String),
    External,
}

#[derive(Debug)]
pub(crate) struct Case {
    pub(crate) label: String,
    pub(crate) annotation: Type,
    pub(crate) mark: Option<Mark>,
    is_owned: bool,
}

#[derive(Debug)]
pub(crate) enum Mark {
    Constant { key: String, values: Vec<Value> },
    Property(BTreeSet<String>),
    Types(JsonTypeSet),
}

// --- [MESSAGES]

#[derive(Debug, Default)]
pub(crate) struct Types {
    pub(crate) declarations: BTreeMap<String, Declaration>,
    pub(crate) inline: Vec<Type>,
    unions: BTreeMap<String, String>,
    recursive: BTreeSet<String>,
}

impl Types {
    pub(crate) fn lower<const DIRECTIONS: usize>(
        schemas: [(Direction, &BTreeMap<Reference, Subschema>); DIRECTIONS],
        taken: &mut BTreeSet<String>,
        name: impl Fn(Direction, &Reference) -> String,
    ) -> ([BTreeMap<Reference, Type>; DIRECTIONS], Self) {
        let scopes = schemas.map(|(direction, schemas)| Scope { direction, schemas });
        let mut lowering = Lowering::new(scopes.to_vec(), taken, &name);
        let annotations = scopes.map(|scope| scope.schemas.keys().map(|reference| (reference.clone(), lowering.reference(scope, reference))).collect::<BTreeMap<_, _>>());
        let inline = annotations.iter().flat_map(BTreeMap::values).cloned().collect();
        (annotations, Self { inline, ..lowering.declarations.into() })
    }

    pub(crate) fn target(&self, alias: &str) -> Option<&Type> { if let Body::Alias(target) = &self.declarations.get(alias)?.body { Some(target) } else { None } }

    pub(crate) fn is_recursive(&self, alias: &str) -> bool { self.recursive.contains(alias) }

    pub(crate) fn union_of(&self, case: &str) -> Option<(&str, &Union)> {
        let union = self.unions.get(case)?;
        if let Body::Union(body) = &self.declarations.get(union)?.body { Some((union.as_str(), body)) } else { None }
    }

    pub(crate) fn annotations(&self) -> impl Iterator<Item = &Type> { self.declarations.values().flat_map(|declaration| declaration.body.annotations()).chain(&self.inline).flat_map(Type::parts) }

    pub(crate) fn holds_json(&self) -> bool {
        let is_read = |declaration: &Declaration| matches!(&declaration.body, Body::Union(union) if union.is_open || union.is_read_by_mark());
        self.declarations.values().any(is_read) || self.annotations().contains(&Type::Any)
    }
}

impl From<BTreeMap<String, Declaration>> for Types {
    fn from(declarations: BTreeMap<String, Declaration>) -> Self {
        let cases = declarations.iter().flat_map(|(union, declaration)| {
            let cases: &[Case] = if let Body::Union(union) = &declaration.body { &union.cases } else { &[] };
            cases.iter().filter_map(move |case| if let Type::Named(name) = &case.annotation { Some((name, union, case)) } else { None })
        });
        let cases = cases.collect_vec();
        let unions = cases.iter().filter(|(_, _, case)| case.is_owned).map(|&(name, union, _)| (name.clone(), union.clone())).collect();
        let tags = cases.iter().filter_map(|(name, _, case)| if let Some(Mark::Constant { key, .. }) = &case.mark { Some(((*name).clone(), key.clone())) } else { None });
        let tags = tags.collect::<BTreeMap<_, _>>();

        let aliases = declarations.iter().filter_map(|(name, declaration)| if let Body::Alias(target) = &declaration.body { Some((name.as_str(), target)) } else { None });
        let aliases = DiGraphMap::<_, ()>::from_edges(aliases.flat_map(|(name, target)| target.names().map(move |next| (name, next))));
        let recursive = aliases.nodes().filter(|name| aliases.neighbors(*name).any(|next| has_path_connecting(&aliases, next, *name, None)));
        let recursive = recursive.map(str::to_owned).collect();

        let declarations = declarations.into_iter().map(|(name, declaration)| {
            let body = match declaration.body {
                Body::Record { fields, others } => {
                    let tag = tags.get(&name);
                    Body::Record { fields: fields.into_iter().map(|field| Field { is_required: field.is_required || tag == Some(&field.key), ..field }).collect(), others }
                }
                body => body,
            };
            (name, Declaration { description: declaration.description, body })
        });
        Self { declarations: declarations.collect(), inline: Vec::new(), unions, recursive }
    }
}

#[derive(Debug)]
pub(crate) struct Messages {
    pub(crate) names: BTreeMap<Address, String>,
    pub(crate) types: Types,
}

impl From<&App> for Messages {
    fn from(app: &App) -> Self {
        let requests = app.resources.iter().filter_map(|(key, request)| {
            let direction = if request.queue_role() == Some(Role::Receiver) { Direction::Received } else { Direction::Sent };
            Some((request.address(&app.id, key), (direction, request.message()?)))
        });
        let messages = requests.into_grouping_map().min_by_key(|_, (direction, _)| *direction).into_iter().collect::<BTreeMap<_, _>>();
        let mut taken = BTreeSet::new();
        let lowered = messages.into_iter().map(|(address, (direction, message))| {
            let (whole, scope) = (Reference::default(), Scope { direction, schemas: message.schemas() });
            let queue = address.segments().last().and_then(Segment::name).map_or_default(ToString::to_string);
            let prefix = format!("{}Message", pascal(&queue));
            let root = iter::successors(Some(&whole), |reference| scope.schemas.get(*reference)?.reference()).last();
            let name = |_: Direction, reference: &Reference| if root == Some(reference) { prefix.clone() } else { format!("{prefix}{}", AsUpperCamelCase(reference.names().join("_"))) };
            let mut lowering = Lowering::new(vec![scope], &mut taken, &name);
            let annotation = lowering.reference(scope, &whole);
            let declarations = lowering.declarations;
            ((address, if let Type::Named(name) = annotation { name } else { prefix }), declarations)
        });
        let (names, declarations): (_, Vec<_>) = lowered.unzip();
        Self { names, types: declarations.into_iter().flatten().collect::<BTreeMap<_, _>>().into() }
    }
}

// --- [LOWERING]

enum Member<'schema> {
    Words { words: Vec<Word>, is_text: bool },
    Literal(JsonType, Type),
    Schema(&'schema Subschema),
}

struct Lowering<'schemas, 'names> {
    scopes: Vec<Scope<'schemas>>,
    shared: BTreeSet<&'schemas Reference>,
    uses: HashMap<(Direction, &'schemas Reference), usize>,
    name: &'names dyn Fn(Direction, &Reference) -> String,
    taken: &'names mut BTreeSet<String>,
    lowered: BTreeMap<(Direction, &'schemas Reference), Type>,
    declarations: BTreeMap<String, Declaration>,
}

impl<'schemas, 'names> Lowering<'schemas, 'names> {
    fn new(scopes: Vec<Scope<'schemas>>, taken: &'names mut BTreeSet<String>, name: &'names dyn Fn(Direction, &Reference) -> String) -> Self {
        let shared = shared(&scopes);
        let owner = |direction: Direction, reference: &Reference| if shared.contains(reference) { Direction::Received } else { direction };
        let uses = scopes.iter().flat_map(|&Scope { direction, schemas }| {
            let owned = schemas.iter().filter(move |(reference, _)| owner(direction, reference) == direction);
            owned.flat_map(|(_, schema)| schema.references()).map(move |reference| (owner(direction, reference), reference))
        });
        let uses = uses.counts();
        Self { scopes, shared, uses, name, taken, lowered: BTreeMap::new(), declarations: BTreeMap::new() }
    }

    // --- [REFERENCES]

    fn owner(&self, scope: Scope<'schemas>, reference: &Reference) -> Scope<'schemas> {
        self.scopes.iter().copied().find(|owner| owner.direction == Direction::Received && self.shared.contains(reference)).unwrap_or(scope)
    }

    fn is_owned(&self, scope: Scope<'schemas>, schema: &Subschema) -> bool {
        schema.reference().is_none_or(|reference| !reference.is_whole() && self.uses.get(&(self.owner(scope, reference).direction, reference)) == Some(&1))
    }

    fn reference(&mut self, scope: Scope<'schemas>, reference: &Reference) -> Type {
        let scope = self.owner(scope, reference);
        let Some((reference, schema)) = scope.schemas.get_key_value(reference) else { return Type::Any };
        let place = (scope.direction, reference);
        if let Some(annotation) = self.lowered.get(&place) {
            return annotation.clone();
        }
        self.lowered.insert(place, Type::Any);
        let schema = scope.normal(schema, &[]);
        let annotation = match schema.reference() {
            Some(target) => self.reference(scope, target),
            None => self.declared(scope, reference, &schema),
        };
        self.lowered.insert(place, annotation.clone());
        annotation
    }

    fn declared(&mut self, scope: Scope<'schemas>, reference: &'schemas Reference, schema: &Subschema) -> Type {
        let name = unique_name(self.taken, &(self.name)(scope.direction, reference));
        let (place, named) = ((scope.direction, reference), Type::Named(name.clone()));
        let alternatives = Some(scope.alternatives(schema)).filter(|alternatives| !alternatives.is_json(reference)).unwrap_or_default();
        if reference.is_whole() || reference.is_definition() {
            self.lowered.insert(place, named.clone());
            let body = if alternatives.is_nullable { Body::Alias(self.annotation(scope, &format!("{name}Value"), schema)) } else { self.body(scope, &name, &alternatives) };
            self.declare(name, schema, body);
            return named;
        }
        let named = alternatives.annotation(named);
        self.lowered.insert(place, named.clone());
        match self.body(scope, &name, &alternatives) {
            Body::Alias(target) if !target.names().contains(&name.as_str()) => {
                self.taken.remove(&name);
                alternatives.annotation(target)
            }
            body => {
                self.declare(name, schema, body);
                named
            }
        }
    }

    // --- [DECLARATIONS]

    fn declare(&mut self, name: String, schema: &Subschema, body: Body) { self.declarations.insert(name, Declaration { description: documentation(schema), body }); }

    fn annotation(&mut self, scope: Scope<'schemas>, place: &str, schema: &Subschema) -> Type {
        let alternatives = scope.alternatives(schema);
        let body = self.body(scope, place, &alternatives);
        let value = self.named(place, schema, body);
        alternatives.annotation(value)
    }

    fn named(&mut self, place: &str, schema: &Subschema, body: Body) -> Type {
        match body {
            Body::Alias(Type::Tuple { items, .. }) => Type::Tuple { name: unique_name(self.taken, place), items },
            Body::Alias(target) => target,
            body => {
                let name = unique_name(self.taken, place);
                match sole_word(&body) {
                    Some(word) => Type::Word { name, word },
                    None => {
                        self.declare(name.clone(), schema, body);
                        Type::Named(name)
                    }
                }
            }
        }
    }

    // --- [BODIES]

    fn body(&mut self, scope: Scope<'schemas>, place: &str, alternatives: &Alternatives) -> Body {
        let is_single = alternatives.schemas.len() == 1;
        let (constants, schemas): (Vec<_>, Vec<_>) = alternatives.schemas.iter().partition_map(|schema| match &schema.form {
            Form::Constants(values) => Either::Left(values.iter().map(move |value| (value, documentation(schema).filter(|_| !is_single && values.len() == 1)))),
            _ => Either::Right(schema),
        });
        let constants = constants.into_iter().flatten().unique_by(|(value, _)| *value).collect_vec();
        let has = |word: JsonType| schemas.iter().any(|schema| matches!(schema.form, Form::Scalar(scalar) if JsonType::from(scalar) == word));

        let words = constants.iter().filter_map(|(value, description)| Some(Word { text: value.as_str()?.to_owned(), description: description.clone() })).collect_vec();
        let words = (!words.is_empty()).then(|| Member::Words { words, is_text: has(JsonType::String) });
        let literals = [JsonType::Boolean, JsonType::Integer, JsonType::Number, JsonType::Array, JsonType::Object].into_iter().filter_map(|word| {
            let values = constants.iter().map(|(value, _)| *value).filter(|value| json_type(value) == word).cloned().collect_vec();
            let is_covered = has(word) || word == JsonType::Integer && has(JsonType::Number);
            let is_new = !values.is_empty() && !is_covered;
            let annotation = match word {
                JsonType::Number => Type::Scalar(Scalar::Number),
                JsonType::Array | JsonType::Object => Type::Any,
                JsonType::Null | JsonType::Boolean | JsonType::Integer | JsonType::String => Type::Constants(values),
            };
            is_new.then_some(Member::Literal(word, annotation))
        });
        let literals = literals.collect_vec();
        let is_worded = words.is_some();
        let schemas = schemas.into_iter().filter(|schema| !is_worded || schema.form != Form::Scalar(Scalar::String)).map(Member::Schema);
        let members = words.into_iter().chain(literals).chain(schemas).collect_vec();

        match <[Member<'_>; 1]>::try_from(members) {
            _ if alternatives.schemas.iter().any(|schema| schema.form == Form::Any) => Body::Alias(Type::Any),
            Ok([Member::Words { words, is_text }]) => enumeration(scope, words, is_text),
            Ok([Member::Literal(_, annotation)]) => Body::Alias(annotation),
            Ok([Member::Schema(schema)]) => self.single(scope, place, schema),
            Err(members) if members.is_empty() => Body::Alias(if alternatives.is_nullable { Type::Scalar(Scalar::Null) } else { Type::Any }),
            Err(members) => self.union(scope, place, members, alternatives.tag.as_deref()),
        }
    }

    fn single(&mut self, scope: Scope<'schemas>, place: &str, schema: &Subschema) -> Body {
        match &schema.form {
            Form::Any | Form::Never => Body::Alias(Type::Any),
            Form::Scalar(scalar) => Body::Alias(Type::Scalar(*scalar)),
            Form::Object(object) => self.object(scope, place, object),
            Form::Array(items) => Body::Alias(Type::List(Box::new(self.annotation(scope, &format!("{place}Item"), items)))),
            Form::Tuple(items) => {
                let items = iter::zip(1_usize.., items).map(|(number, item)| self.annotation(scope, &format!("{place}Item{number}"), item));
                Body::Alias(Type::Tuple { items: items.collect(), name: place.to_owned() })
            }
            Form::Reference(reference) => Body::Alias(self.reference(scope, reference)),
            Form::Constants(_) | Form::AnyOf { .. } | Form::AllOf(_) => self.body(scope, place, &scope.alternatives(schema)),
        }
    }

    fn object(&mut self, scope: Scope<'schemas>, place: &str, Object { properties, required, names, others, .. }: &Object) -> Body {
        let words = names.as_deref().and_then(|names| scope.words(names));
        let stated = properties.iter().filter(|(_, property)| property.form != Form::Never).map(|(key, _)| key).chain(required).collect::<BTreeSet<_>>();
        let value = self.annotation(scope, &format!("{place}Value"), others);
        if stated.is_empty() && others.form != Form::Never {
            let names = names.as_deref().filter(|_| words.is_some()).map(|names| self.annotation(scope, &format!("{place}Key"), names));
            let names = names.and_then(|names| if let Type::Named(name) = names { Some(name) } else { None });
            return Body::Alias(Type::Map { names, values: Box::new(value) });
        }
        let is_closed = words.is_some() || others.form == Form::Never;
        let keys = &stated | &words.iter().flatten().collect();
        let fields = keys.into_iter().map(|key| {
            let property = properties.get(key);
            Field {
                key: key.clone(),
                description: property.and_then(documentation),
                is_required: required.contains(key),
                is_deprecated: property.is_some_and(|property| property.is_deprecated),
                annotation: property.map_or_else(|| value.clone(), |property| self.annotation(scope, &format!("{place}{}", AsUpperCamelCase(key)), property)),
            }
        });
        let fields = fields.collect();
        let others = match scope.direction {
            Direction::Sent if is_closed => Others::Refused,
            Direction::Sent | Direction::Received if is_closed || value == Type::Any => Others::Allowed,
            Direction::Sent | Direction::Received => Others::Typed(value),
        };
        Body::Record { fields, others }
    }

    fn union(&mut self, scope: Scope<'schemas>, place: &str, members: Vec<Member<'_>>, tag: Option<&str>) -> Body {
        let facts = members.iter().map(|member| match member {
            Member::Words { .. } => Facts::new(JsonType::String),
            Member::Literal(word, _) => Facts::new(*word),
            Member::Schema(schema) => scope.facts(schema, tag, &[]),
        });
        let facts = facts.collect_vec();
        let is_external = iter::zip(&members, &facts).all(|(member, facts)| matches!(member, Member::Words { is_text: false, .. }) || facts.is_wrapper());
        let cases = izip!(members, &facts, marks(&facts, tag)).map(|(member, facts, mark)| match member {
            Member::Words { words, is_text } => {
                let annotation = self.named(&format!("{place}Word"), &Subschema::default(), enumeration(scope, words, is_text));
                Case { label: "word".to_owned(), annotation, mark, is_owned: true }
            }
            Member::Literal(word, annotation) => Case { label: word.to_string(), annotation, mark, is_owned: true },
            Member::Schema(schema) => {
                let property = if let Some(Mark::Property(keys)) = &mark { keys.first().cloned() } else { None };
                let label = facts.label(mark.as_ref()).or_else(|| schema.reference()?.names().last()).or(property);
                let label = label.unwrap_or_else(|| facts.types.iter().join("_"));
                let annotation = self.annotation(scope, &format!("{place}{}", AsUpperCamelCase(&label)), schema);
                Case { label, annotation, mark, is_owned: self.is_owned(scope, schema) }
            }
        });
        let cases = iter::zip(cases, &facts).sorted_by_key(|(case, facts)| {
            let types = if let Some(Mark::Types(types)) = &case.mark { Some(types) } else { None };
            (case.mark.is_none(), types.is_some(), types.is_some_and(|types| types.contains(JsonType::Number)), Reverse(facts.required.len()))
        });
        let cases = cases.map(|(case, _)| case).collect_vec();

        let key = |case: &Case| if let Some(Mark::Constant { key, values }) = &case.mark { Some((key.clone(), matches!(values.as_slice(), [Value::String(_)]))) } else { None };
        let internal = cases.iter().map(key).all_equal_value().ok().flatten().filter(|(_, is_word)| *is_word).map(|(key, _)| Tag::Internal(key));
        let is_open = scope.direction == Direction::Received && (is_external || cases.iter().any(|case| key(case).is_some()));
        let is_owned = cases.iter().all(|case| case.is_owned);
        Body::Union(Union { cases, tag: internal.or(is_external.then_some(Tag::External)).filter(|_| is_owned), is_open })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn constant_type(values: &[Value]) -> Scalar {
    match values {
        [Value::Bool(_), ..] => Scalar::Boolean,
        integers if integers.iter().all(Value::is_i64) => Scalar::Integer(Integer::default()),
        _ => Scalar::Integer(Integer { minimum: Some(0), maximum: None }),
    }
}

fn documentation(schema: &Subschema) -> Option<String> {
    let description = schema.description.as_deref().map(|text| text.split_whitespace().join(" "));
    let default = schema.default.as_ref().filter(|value| !value.is_null() && schema.form != Form::Constants(vec![(*value).clone()]));
    Some(iter::chain(description, default.map(|value| format!("(default: {value})"))).join(" ")).filter(|text| !text.is_empty())
}

fn enumeration(scope: Scope<'_>, words: Vec<Word>, is_text: bool) -> Body { Body::Words { is_open: is_text || scope.direction == Direction::Received && words.len() > 1, words } }

fn sole_word(body: &Body) -> Option<String> { if let Body::Words { words, is_open: false } = body { words.iter().exactly_one().ok().map(|word| word.text.clone()) } else { None } }

fn shared<'schemas>(scopes: &[Scope<'schemas>]) -> BTreeSet<&'schemas Reference> {
    let scope = |direction| scopes.iter().find(|scope| scope.direction == direction).map(|scope| scope.schemas);
    let Some((sent, received)) = scope(Direction::Sent).zip(scope(Direction::Received)) else { return BTreeSet::new() };
    let equal = sent.iter().filter(|(reference, schema)| received.get(*reference) == Some(*schema)).map(|(reference, _)| reference).collect::<BTreeSet<_>>();
    let rounds = iter::successors(Some(equal), |equal| {
        let is_closed = |reference: &&Reference| sent.get(*reference).is_some_and(|schema| schema.references().into_iter().all(|used| equal.contains(used)));
        let closed = equal.iter().copied().filter(is_closed).collect::<BTreeSet<_>>();
        (closed.len() < equal.len()).then_some(closed)
    });
    rounds.last().unwrap_or_default()
}
