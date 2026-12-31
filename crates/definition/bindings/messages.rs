use core::{cmp::Reverse, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use heck::ToUpperCamelCase;
use itertools::{Either, Itertools, izip};
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::resource::message::{Form, JsonType, Object, Reference, Scalar, Subschema, json_type};

use crate::messages::schemas::{Alternatives, Facts, marks};
use crate::names::unique_name;
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Shape, Tag, Type, Types, Union, Word};

// --- [MODULES] -------------------------------------------------------------------------

mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

const FAMILY: &str = "x-result";

pub(crate) const FOREIGN: &str = "x-foreign";

pub(crate) const PARAMETER: &str = "x-operation-output";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTRACTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    Sent,
    Received,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Additions {
    Refused,
    Named,
    Any,
}

#[derive(Debug, Clone, Copy)]
pub struct Contract<'schemas> {
    pub direction: Direction,
    pub additions: Additions,
    pub formats: &'schemas [&'schemas str],
    pub declares_every: bool,
    pub schemas: &'schemas BTreeMap<Reference, Subschema>,
}

impl<'schemas> Contract<'schemas> {
    pub const fn new(direction: Direction, schemas: &'schemas BTreeMap<Reference, Subschema>) -> Self {
        let additions = match direction {
            Direction::Sent => Additions::Refused,
            Direction::Received => Additions::Named,
        };
        Self { direction, additions, formats: &[], declares_every: true, schemas }
    }

    fn roots(self) -> impl Iterator<Item = &'schemas Reference> {
        let whole = self.schemas.keys().find(|reference| reference.is_whole());
        self.schemas.keys().filter(move |reference| whole.is_none_or(|whole| *reference == whole) && (self.declares_every || !reference.is_definition()))
    }

    fn uses(self) -> DiGraphMap<&'schemas Reference, ()> {
        DiGraphMap::from_edges(self.schemas.iter().flat_map(|(reference, schema)| schema.references().into_iter().map(move |used| (reference, used))))
    }

    fn generics(self) -> impl Iterator<Item = (&'schemas str, &'schemas Reference)> {
        let parameter = self.schemas.iter().find(|(_, schema)| schema.extensions.contains_key(PARAMETER)).map(|(reference, _)| reference);
        let uses = self.uses();
        let families = self.schemas.iter().filter_map(|(reference, schema)| Some((family(schema)?, reference)));
        families.filter(move |(_, reference)| parameter.is_some_and(|parameter| has_path_connecting(&uses, *reference, parameter, None)))
    }
}

// --- [LOWERING]

enum Member<'schema> {
    Words { words: Vec<Word>, is_text: bool },
    Literal(JsonType, Type),
    Schema(&'schema Subschema),
}

struct Lowering<'schemas, 'names> {
    contracts: Vec<Contract<'schemas>>,
    shared: BTreeSet<&'schemas Reference>,
    uses: HashMap<(Direction, &'schemas Reference), usize>,
    generics: HashMap<&'schemas str, &'schemas Reference>,
    name: &'names dyn Fn(Direction, &Reference) -> String,
    taken: &'names mut BTreeSet<String>,
    lowered: BTreeMap<(Direction, &'schemas Reference), Type>,
    declarations: BTreeMap<String, Declaration>,
}

impl Types {
    pub fn lower<const CONTRACTS: usize>(
        contracts: [Contract<'_>; CONTRACTS],
        taken: &mut BTreeSet<String>,
        name: impl Fn(Direction, &Reference) -> String,
    ) -> ([BTreeMap<Reference, Type>; CONTRACTS], Self) {
        let mut lowering = Lowering::new(contracts.to_vec(), taken, &name);
        let annotations = contracts.map(|contract| contract.roots().map(|reference| (reference.clone(), lowering.reference(contract, reference))).collect::<BTreeMap<_, _>>());
        let inline = annotations.iter().flat_map(BTreeMap::values).cloned().collect();
        (annotations, Self::from(lowering.declarations).beside(inline))
    }
}

impl<'schemas, 'names> Lowering<'schemas, 'names> {
    fn new(contracts: Vec<Contract<'schemas>>, taken: &'names mut BTreeSet<String>, name: &'names dyn Fn(Direction, &Reference) -> String) -> Self {
        let shared = shared(&contracts);
        let owner = |direction: Direction, reference: &Reference| if shared.contains(reference) { Direction::Received } else { direction };
        let uses = contracts.iter().flat_map(|&Contract { direction, schemas, .. }| {
            let owned = schemas.iter().filter(move |(reference, _)| owner(direction, reference) == direction);
            owned.flat_map(|(_, schema)| schema.references()).map(move |reference| (owner(direction, reference), reference))
        });
        let uses = uses.counts();
        let generics = contracts.iter().flat_map(|contract| contract.generics()).collect();
        Self { contracts, shared, uses, generics, name, taken, lowered: BTreeMap::new(), declarations: BTreeMap::new() }
    }

    // --- [REFERENCES]

    fn owner(&self, contract: Contract<'schemas>, reference: &Reference) -> Contract<'schemas> {
        self.contracts.iter().copied().find(|owner| owner.direction == Direction::Received && self.shared.contains(reference)).unwrap_or(contract)
    }

    fn is_owned(&self, contract: Contract<'schemas>, schema: &Subschema) -> bool {
        schema.reference().is_none_or(|reference| !reference.is_whole() && self.uses.get(&(self.owner(contract, reference).direction, reference)) == Some(&1))
    }

    fn reference(&mut self, contract: Contract<'schemas>, reference: &Reference) -> Type {
        let contract = self.owner(contract, reference);
        let Some((reference, schema)) = contract.schemas.get_key_value(reference) else { return Type(Shape::Any) };
        let place = (contract.direction, reference);
        if let Some(annotation) = self.lowered.get(&place) {
            return annotation.clone();
        }
        self.lowered.insert(place, Type(Shape::Any));
        let schema = contract.normal(schema, &[]);
        let annotation = match schema.reference() {
            _ if schema.extensions.contains_key(PARAMETER) => Type(Shape::Parameter),
            _ if schema.extensions.contains_key(FOREIGN) => Type(Shape::Named((self.name)(contract.direction, reference))),
            Some(target) => self.reference(contract, target),
            None => self.applied(contract, reference, &schema).unwrap_or_else(|| self.declared(contract, reference, &schema)),
        };
        self.lowered.insert(place, annotation.clone());
        annotation
    }

    fn applied(&mut self, contract: Contract<'schemas>, reference: &Reference, schema: &Subschema) -> Option<Type> {
        let generic = *self.generics.get(family(schema)?)?;
        let Type(Shape::Applied { name, .. }) = self.reference(contract, (generic != reference).then_some(generic)?) else { return None };
        let Form::Object(Object { properties, .. }) = &schema.form else { return None };
        let open = self.declarations.get(&name)?.body.fields()?.iter().filter(|field| field.annotation.is_generic()).cloned().collect_vec();
        let argument = open.into_iter().find_map(|Field { key, annotation, .. }| {
            let concrete = self.annotation(contract, &format!("{name}{}", key.to_upper_camel_case()), properties.get(&key)?);
            annotation.argument(concrete)
        });
        Some(Type(Shape::Applied { argument: Box::new(argument?), name }))
    }

    fn declared(&mut self, contract: Contract<'schemas>, reference: &'schemas Reference, schema: &Subschema) -> Type {
        let name = unique_name(self.taken, &family(schema).map_or_else(|| (self.name)(contract.direction, reference), str::to_owned));
        let (place, named) = ((contract.direction, reference), Type(Shape::Named(name.clone())));
        let alternatives = Some(contract.alternatives(schema)).filter(|alternatives| !alternatives.is_json(reference)).unwrap_or_default();
        if reference.is_whole() || reference.is_definition() {
            self.lowered.insert(place, named);
            let body = if alternatives.is_nullable { Body::Alias(self.annotation(contract, &format!("{name}Value"), schema)) } else { self.body(contract, &name, &alternatives) };
            return self.declare(name, schema, body);
        }
        self.lowered.insert(place, alternatives.annotation(named));
        let annotation = match self.body(contract, &name, &alternatives) {
            Body::Alias(target) if !target.names().contains(&name) => {
                self.taken.remove(&name);
                target
            }
            body => self.declare(name, schema, body),
        };
        alternatives.annotation(annotation)
    }

    // --- [DECLARATIONS]

    fn declare(&mut self, name: String, schema: &Subschema, body: Body) -> Type {
        let is_generic = body.annotations().into_iter().any(Type::is_generic);
        self.declarations.insert(name.clone(), Declaration { description: documentation(schema), is_generic, body });
        Type(if is_generic { Shape::Applied { name, argument: Box::new(Type(Shape::Parameter)) } } else { Shape::Named(name) })
    }

    fn annotation(&mut self, contract: Contract<'schemas>, place: &str, schema: &Subschema) -> Type {
        let alternatives = contract.alternatives(schema);
        let body = self.body(contract, place, &alternatives);
        let value = self.named(place, schema, body);
        alternatives.annotation(value)
    }

    fn named(&mut self, place: &str, schema: &Subschema, body: Body) -> Type {
        match body {
            Body::Alias(Type(Shape::Tuple { items, .. })) => Type(Shape::Tuple { name: unique_name(self.taken, place), items }),
            Body::Alias(target) => target,
            body => {
                let name = unique_name(self.taken, place);
                match sole_word(&body) {
                    Some(word) => Type(Shape::Word { name, word }),
                    None => self.declare(name, schema, body),
                }
            }
        }
    }

    // --- [BODIES]

    fn body(&mut self, contract: Contract<'schemas>, place: &str, alternatives: &Alternatives) -> Body {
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
                JsonType::Number => Type(Shape::Scalar(Scalar::Number)),
                JsonType::Array | JsonType::Object => Type(Shape::Any),
                JsonType::Null | JsonType::Boolean | JsonType::Integer | JsonType::String => Type(Shape::Constants(values)),
            };
            is_new.then_some(Member::Literal(word, annotation))
        });
        let literals = literals.collect_vec();
        let is_worded = words.is_some();
        let schemas = schemas.into_iter().filter(|schema| !is_worded || schema.form != Form::Scalar(Scalar::String)).map(Member::Schema);
        let members = words.into_iter().chain(literals).chain(schemas).collect_vec();

        match <[Member<'_>; 1]>::try_from(members) {
            _ if alternatives.schemas.iter().any(|schema| schema.form == Form::Any) => Body::Alias(Type(Shape::Any)),
            Ok([Member::Words { words, is_text }]) => enumeration(contract, words, is_text),
            Ok([Member::Literal(_, annotation)]) => Body::Alias(annotation),
            Ok([Member::Schema(schema)]) => self.single(contract, place, schema),
            Err(members) if members.is_empty() => Body::Alias(Type(if alternatives.is_nullable { Shape::Scalar(Scalar::Null) } else { Shape::Any })),
            Err(members) => self.union(contract, place, members, alternatives.tag.as_deref()),
        }
    }

    fn single(&mut self, contract: Contract<'schemas>, place: &str, schema: &Subschema) -> Body {
        match &schema.form {
            Form::Any | Form::Never => Body::Alias(Type(Shape::Any)),
            Form::Scalar(Scalar::String) if let Some(format) = schema.format.as_deref().filter(|format| contract.formats.contains(format)) => Body::Alias(Type(Shape::Formatted(format.to_owned()))),
            Form::Scalar(scalar) => Body::Alias(Type(Shape::Scalar(*scalar))),
            Form::Object(object) => self.object(contract, place, object),
            Form::Array { items, minimum } => Body::Alias(Type(Shape::List { item: Box::new(self.annotation(contract, &format!("{place}Item"), items)), is_filled: *minimum > 0 })),
            Form::Tuple(items) => {
                let items = iter::zip(1_usize.., items).map(|(number, item)| Box::new(self.annotation(contract, &format!("{place}Item{number}"), item)));
                Body::Alias(Type(Shape::Tuple { items: items.collect(), name: place.to_owned() }))
            }
            Form::Reference(reference) => Body::Alias(self.reference(contract, reference)),
            Form::Constants(_) | Form::AnyOf { .. } | Form::AllOf(_) => self.body(contract, place, &contract.alternatives(schema)),
        }
    }

    fn object(&mut self, contract: Contract<'schemas>, place: &str, Object { properties, required, names, others, .. }: &Object) -> Body {
        let words = names.as_deref().and_then(|names| contract.words(names));
        let stated = properties.iter().filter(|(_, property)| property.form != Form::Never).map(|(key, _)| key);
        let stated = iter::chain(required, stated).unique().collect_vec();
        let value = self.annotation(contract, &format!("{place}Value"), others);
        if stated.is_empty() && others.form != Form::Never {
            let names = names.as_deref().filter(|_| words.is_some()).map(|names| self.annotation(contract, &format!("{place}Key"), names));
            let names = names.and_then(|names| if let Type(Shape::Named(name)) = names { Some(name) } else { None });
            return Body::Alias(Type(Shape::Map { names, values: Box::new(value) }));
        }
        let is_closed = words.is_some() || others.form == Form::Never;
        let fields = stated.into_iter().chain(words.iter().flatten()).unique().map(|key| {
            let (property, suffix) = (properties.get(key), key.to_upper_camel_case());
            let is_payload = place.ends_with(&suffix) && property.is_some_and(|property| matches!(property.form, Form::Object(_)));
            let place = format!("{place}{}", if is_payload { "Fields" } else { &suffix });
            Field {
                key: key.clone(),
                description: property.and_then(documentation),
                is_required: required.contains(key),
                is_deprecated: property.is_some_and(|property| property.is_deprecated),
                has_default: property.is_some_and(|property| property.default.as_ref().is_some_and(|default| !default.is_null())),
                annotation: property.map_or_else(|| value.clone(), |property| self.annotation(contract, &place, property)),
            }
        });
        let fields = fields.collect();
        let others = match value {
            _ if is_closed && contract.additions == Additions::Refused => Others::Refused,
            value if is_closed || value.0 == Shape::Any => Others::Allowed,
            value => Others::Typed(value),
        };
        Body::Record { fields, others }
    }

    fn union(&mut self, contract: Contract<'schemas>, place: &str, members: Vec<Member<'_>>, tag: Option<&str>) -> Body {
        let facts = members.iter().map(|member| match member {
            Member::Words { .. } => Facts::new(JsonType::String),
            Member::Literal(word, _) => Facts::new(*word),
            Member::Schema(schema) => contract.facts(schema, tag, &[]),
        });
        let facts = facts.collect_vec();
        let is_external = iter::zip(&members, &facts).all(|(member, facts)| matches!(member, Member::Words { is_text: false, .. }) || facts.is_wrapper());
        let cases = izip!(members, &facts, marks(&facts, tag)).map(|(member, facts, mark)| match member {
            Member::Words { words, is_text } => {
                let suffix = if let ([only], false) = (words.as_slice(), is_text) { only.text.to_upper_camel_case() } else { "Name".to_owned() };
                let annotation = self.named(&format!("{place}{suffix}"), &Subschema::default(), enumeration(contract, words, is_text));
                Case { label: "word".to_owned(), annotation, mark, is_owned: true }
            }
            Member::Literal(word, annotation) => Case { label: word.to_string(), annotation, mark, is_owned: true },
            Member::Schema(schema) => {
                let property = if let Some(Mark::Property(keys)) = &mark { keys.first().cloned() } else { None };
                let label = facts.label(mark.as_ref()).or_else(|| schema.title.clone()).or_else(|| schema.reference()?.names().last()).or(property);
                let label = label.unwrap_or_else(|| facts.types.iter().join("_"));
                let suffix = if matches!(schema.form, Form::Array { .. }) { String::new() } else { label.to_upper_camel_case() };
                let annotation = self.annotation(contract, &format!("{place}{suffix}"), schema);
                Case { label, annotation, mark, is_owned: self.is_owned(contract, schema) }
            }
        });
        let cases = iter::zip(cases, &facts).sorted_by_key(|(case, facts)| {
            let types = if let Some(Mark::Types(types)) = &case.mark { Some(types) } else { None };
            (case.mark.is_none(), types.is_some(), types.is_some_and(|types| types.contains(JsonType::Number)), Reverse(facts.required.len()))
        });
        let cases = cases.map(|(case, _)| case).collect_vec();

        let key = |case: &Case| if let Some(Mark::Constant { key, values }) = &case.mark { Some((key.clone(), matches!(values.as_slice(), [Value::String(_)]))) } else { None };
        let internal = cases.iter().map(key).all_equal_value().ok().flatten().filter(|(_, is_word)| *is_word).map(|(key, _)| Tag::Internal(key));
        let is_owned = cases.iter().all(|case| case.is_owned);
        let is_open = match contract.additions {
            Additions::Refused => false,
            Additions::Named => is_external || cases.iter().any(|case| key(case).is_some()),
            Additions::Any => true,
        };
        Body::Union(Union { cases, tag: internal.or(is_external.then_some(Tag::External)).filter(|_| is_owned), is_open })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn family(schema: &Subschema) -> Option<&str> { schema.extensions.get(FAMILY)?.as_str() }

fn documentation(schema: &Subschema) -> Option<String> {
    let description = schema.description.as_deref().map(|text| text.split_whitespace().join(" "));
    let default = schema.default.as_ref().filter(|value| !value.is_null() && schema.form != Form::Constants(vec![(*value).clone()]));
    Some(iter::chain(description, default.map(|value| format!("(default: {value})"))).join(" ")).filter(|text| !text.is_empty())
}

fn enumeration(contract: Contract<'_>, words: Vec<Word>, is_text: bool) -> Body { Body::Words { is_open: is_text || contract.additions != Additions::Refused && words.len() > 1, words } }

fn sole_word(body: &Body) -> Option<String> { if let Body::Words { words, is_open: false } = body { words.iter().exactly_one().ok().map(|word| word.text.clone()) } else { None } }

fn shared<'schemas>(contracts: &[Contract<'schemas>]) -> BTreeSet<&'schemas Reference> {
    let schemas = |direction| contracts.iter().find(|contract| contract.direction == direction).map(|contract| contract.schemas);
    let Some((sent, received)) = schemas(Direction::Sent).zip(schemas(Direction::Received)) else { return BTreeSet::new() };
    let equal = sent.iter().filter(|(reference, schema)| received.get(*reference) == Some(*schema)).map(|(reference, _)| reference).collect::<BTreeSet<_>>();
    let rounds = iter::successors(Some(equal), |equal| {
        let is_closed = |reference: &&Reference| sent.get(*reference).is_some_and(|schema| schema.references().into_iter().all(|used| equal.contains(used)));
        let closed = equal.iter().copied().filter(is_closed).collect::<BTreeSet<_>>();
        (closed.len() < equal.len()).then_some(closed)
    });
    rounds.last().unwrap_or_default()
}
