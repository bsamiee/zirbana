use core::{cmp::Reverse, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use heck::ToUpperCamelCase;
use itertools::{Either, Itertools, izip};
use petgraph::Incoming;
use petgraph::graphmap::DiGraphMap;
use petgraph::visit::{Bfs, Dfs, Reversed, Visitable, Walker};
use serde_json::Value;
use zirbana::resource::message::{Form, JsonType, JsonTypeSet, Object, Reference, Scalar, Subschema, json_type};

use crate::messages::schemas::{Alternatives, Facts, marks};
use crate::names::unique_name;
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Reading, Shape, Type, Types, Union, Word};

// --- [MODULES] -------------------------------------------------------------------------

mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

const FAMILY: &str = "x-result";

pub(crate) const PARAMETER: &str = "x-operation-output";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DIRECTIVES]

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub(crate) enum BuilderDirective {
    Apart,
    Foreign,
    OneOrMany,
}

impl BuilderDirective {
    pub(crate) fn on(self, schema: Subschema) -> Subschema { Subschema { extensions: BTreeMap::from([(<&str>::from(self).to_owned(), Value::Null)]), ..schema } }

    fn stands_on(self, schema: &Subschema) -> bool { schema.extensions.contains_key(<&str>::from(self)) }
}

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
}

// --- [PLACES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Definition<'schemas> {
    direction: Direction,
    reference: &'schemas Reference,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Place<'schemas> {
    definition: Definition<'schemas>,
    path: Vec<(usize, String)>,
}

impl Place<'_> {
    fn below(&self, position: usize, word: &str) -> Self { Self { path: [self.path.as_slice(), &[(position, word.to_upper_camel_case())]].concat(), ..*self } }

    fn words(&self) -> String { self.path.iter().map(|(_, word)| word.as_str()).collect() }
}

// --- [LOWERING]

enum Member<'schema, Name> {
    Words { words: Vec<Word>, is_text: bool },
    Literal(JsonType, Type<Name>),
    Schema(&'schema Subschema),
}

struct Lowering<'schemas> {
    contracts: Vec<Contract<'schemas>>,
    shared: BTreeSet<&'schemas Reference>,
    uses: DiGraphMap<Definition<'schemas>, usize>,
    generics: BTreeMap<&'schemas str, Definition<'schemas>>,
    lowered: BTreeMap<Definition<'schemas>, Type<Place<'schemas>>>,
    declarations: BTreeMap<Place<'schemas>, Declaration<Place<'schemas>>>,
}

impl Types {
    pub fn lower<'schemas, const CONTRACTS: usize>(
        contracts: [Contract<'schemas>; CONTRACTS],
        prefix: &str,
        taken: &mut BTreeSet<String>,
        name: impl Fn(Direction, &Reference) -> String,
    ) -> ([BTreeMap<Reference, Type>; CONTRACTS], Self) {
        let mut lowering = Lowering::new(contracts.to_vec());
        let roots = contracts.map(|contract| contract.roots().map(|reference| (reference, lowering.reference(contract.direction, reference))).collect_vec());
        let names = lowering.names(prefix, taken, &name);
        let named = |place: &Place<'schemas>| names.get(place).cloned().unwrap_or_else(|| name(place.definition.direction, place.definition.reference));
        let annotations = roots.map(|roots| roots.into_iter().map(|(reference, annotation)| (reference.clone(), annotation.named(&named))).collect::<BTreeMap<_, _>>());
        let declarations = lowering.declarations.into_iter().map(|(place, declaration)| (named(&place), Declaration { body: declaration.body.named(&named), ..declaration }));
        let types = Self::new(declarations.collect(), annotations.iter().flat_map(BTreeMap::values).cloned().collect());
        (annotations, types)
    }
}

impl<'schemas> Lowering<'schemas> {
    fn new(contracts: Vec<Contract<'schemas>>) -> Self {
        let shared = shared(&contracts);
        let owner = |direction: Direction, reference: &'schemas Reference| Definition { direction: if shared.contains(reference) { Direction::Received } else { direction }, reference };
        let definitions = contracts.iter().flat_map(|&Contract { direction, schemas, .. }| schemas.iter().map(move |(reference, schema)| (Definition { direction, reference }, schema)));
        let definitions = definitions.filter(|(definition, _)| owner(definition.direction, definition.reference) == *definition).collect_vec();
        let uses = definitions.iter().flat_map(|(definition, schema)| schema.references().into_iter().map(move |used| (*definition, owner(definition.direction, used))));
        let uses = DiGraphMap::from_edges(uses.sorted().dedup_with_count().map(|(count, (holder, used))| (holder, used, count)));

        let parameter = definitions.iter().find(|(_, schema)| schema.extensions.contains_key(PARAMETER));
        let open = parameter.map_or_default(|&(parameter, _)| Dfs::new(Reversed(&uses), parameter).iter(Reversed(&uses)).collect::<HashSet<_>>());
        let generics = definitions.iter().filter(|(definition, _)| open.contains(definition)).filter_map(|&(definition, schema)| Some((family(schema)?, definition))).collect();
        Self { contracts, shared, uses, generics, lowered: BTreeMap::new(), declarations: BTreeMap::new() }
    }

    // --- [NAMES]

    fn names(&self, prefix: &str, taken: &mut BTreeSet<String>, name: &impl Fn(Direction, &Reference) -> String) -> BTreeMap<Place<'schemas>, String> {
        let stem = |definition: Definition<'schemas>| {
            let family = self.generics.iter().find(|(_, generic)| **generic == definition).map(|(family, _)| (*family).to_owned());
            family.unwrap_or_else(|| name(definition.direction, definition.reference))
        };
        let annotations = self.declarations.values().flat_map(|declaration| declaration.body.annotations()).chain(self.lowered.values());
        let inline = annotations.flat_map(Type::parts).filter_map(|part| if let Shape::Word { name, .. } | Shape::Tuple { name, .. } = &part.0 { Some(name) } else { None });
        let places = self.declarations.keys().chain(inline).collect::<BTreeSet<_>>();
        let spelled = places.iter().map(|place| (place.definition.direction, format!("{prefix}{}{}", stem(place.definition), place.words()))).collect_vec();
        let repeated = spelled.iter().duplicates().map(|(_, name)| name).chain(taken.iter()).cloned().collect::<BTreeSet<_>>();
        let placed = iter::zip(&places, &spelled).filter(|(place, _)| !place.path.is_empty()).map(|(_, (_, name))| name).collect::<BTreeSet<_>>();

        let definitions = places.iter().map(|place| place.definition).unique();
        let definitions = definitions.sorted_by_cached_key(|&definition| (Reverse(definition.direction), repeated.contains(&format!("{prefix}{}", stem(definition)))));
        let definitions = definitions.map(|definition| {
            let own = stem(definition);
            let holders = self.uses.neighbors_directed(definition, Incoming).sorted_by_key(|holder| holder.reference.is_definition());
            let above = Bfs::new(Reversed(&self.uses), definition).iter(Reversed(&self.uses)).skip(1);
            let held = holders.chain(above).map(stem).map(|holder| format!("{prefix}{}{own}", holder.strip_suffix(own.as_str()).unwrap_or(&holder)));
            let names = iter::once(format!("{prefix}{own}")).chain(held.filter(|name| !placed.contains(name))).filter(|name| !repeated.contains(name));
            let mut names = names.flat_map(|name| match definition.direction {
                Direction::Received => vec![name],
                Direction::Sent => vec![name.clone(), format!("{name}Input")],
            });
            let name = names.find(|name| !taken.contains(name)).unwrap_or_else(|| format!("{prefix}{own}"));
            (definition, unique_name(taken, &name))
        });
        let definitions = definitions.collect::<HashMap<_, _>>();
        let names = places.into_iter().filter_map(|place| {
            let name = definitions.get(&place.definition)?;
            let name = if place.path.is_empty() { name.clone() } else { unique_name(taken, &format!("{name}{}", place.words())) };
            Some((place.clone(), name))
        });
        names.collect()
    }

    // --- [REFERENCES]

    fn owner<'reference>(&self, direction: Direction, reference: &'reference Reference) -> Definition<'reference> {
        Definition { direction: if self.shared.contains(reference) { Direction::Received } else { direction }, reference }
    }

    fn is_owned(&self, contract: Contract<'schemas>, schema: &Subschema) -> bool {
        let count = |used: &Reference| self.uses.edges_directed(self.owner(contract.direction, used), Incoming).map(|(_, _, count)| count).sum::<usize>();
        schema.reference().is_none_or(|reference| !reference.is_whole() && count(reference) == 1)
    }

    fn reference(&mut self, direction: Direction, reference: &Reference) -> Type<Place<'schemas>> {
        let Definition { direction, reference } = self.owner(direction, reference);
        let mut contracts = self.contracts.iter().filter(|contract| contract.direction == direction);
        let Some((contract, (reference, schema))) = contracts.find_map(|contract| Some((*contract, contract.schemas.get_key_value(reference)?))) else { return Type(Shape::Any) };
        let definition = Definition { direction, reference };
        if let Some(annotation) = self.lowered.get(&definition) {
            return annotation.clone();
        }
        self.lowered.insert(definition, Type(Shape::Any));
        let (place, schema) = (Place { definition, path: Vec::new() }, contract.normal(schema, &[]));
        let annotation = match schema.reference() {
            _ if schema.extensions.contains_key(PARAMETER) => Type(Shape::Parameter),
            _ if BuilderDirective::Foreign.stands_on(&schema) => Type(Shape::Named(place)),
            Some(target) => self.reference(direction, target),
            None => self.applied(contract, &place, &schema).unwrap_or_else(|| self.declared(contract, place, &schema)),
        };
        self.lowered.insert(definition, annotation.clone());
        annotation
    }

    fn applied(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, schema: &Subschema) -> Option<Type<Place<'schemas>>> {
        let generic = *self.generics.get(family(schema)?).filter(|generic| **generic != place.definition)?;
        let Type(Shape::Applied { name, .. }) = self.reference(generic.direction, generic.reference) else { return None };
        let Form::Object(Object { properties, .. }) = &schema.form else { return None };
        let open = self.declarations.get(&name)?.body.fields()?.iter().filter(|field| field.annotation.is_generic()).cloned().collect_vec();
        let argument = open.into_iter().zip(1_usize..).find_map(|(Field { key, annotation, .. }, position)| {
            let concrete = self.annotation(contract, &place.below(position, &key), properties.get(&key)?);
            annotation.argument(&concrete).cloned()
        });
        Some(Type(Shape::Applied { argument: Box::new(argument?), name }))
    }

    fn declared(&mut self, contract: Contract<'schemas>, place: Place<'schemas>, schema: &Subschema) -> Type<Place<'schemas>> {
        let (definition, named) = (place.definition, Type(Shape::Named(place.clone())));
        let alternatives = Some(contract.alternatives(schema)).filter(|alternatives| !alternatives.is_json(definition.reference)).unwrap_or_default();
        if definition.reference.is_whole() || definition.reference.is_definition() {
            self.lowered.insert(definition, named);
            let body = if alternatives.is_nullable { Body::Alias(self.annotation(contract, &place.below(0, "Value"), schema)) } else { self.body(contract, &place, &alternatives) };
            return self.declare(place, schema, body);
        }
        self.lowered.insert(definition, alternatives.annotation(named));
        let annotation = match self.body(contract, &place, &alternatives) {
            Body::Alias(target) if !target.names().contains(&place) => target,
            body => self.declare(place, schema, body),
        };
        alternatives.annotation(annotation)
    }

    // --- [DECLARATIONS]

    fn declare(&mut self, place: Place<'schemas>, schema: &Subschema, body: Body<Place<'schemas>>) -> Type<Place<'schemas>> {
        let is_generic = body.annotations().into_iter().any(Type::is_generic);
        self.declarations.insert(place.clone(), Declaration { description: documentation(schema), is_generic, union: None, body });
        Type(if is_generic { Shape::Applied { name: place, argument: Box::new(Type(Shape::Parameter)) } } else { Shape::Named(place) })
    }

    fn annotation(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, schema: &Subschema) -> Type<Place<'schemas>> {
        let alternatives = contract.alternatives(schema);
        let body = self.body(contract, place, &alternatives);
        alternatives.annotation(self.inline(place, schema, body))
    }

    fn inline(&mut self, place: &Place<'schemas>, schema: &Subschema, body: Body<Place<'schemas>>) -> Type<Place<'schemas>> {
        let word = if let Body::Words { words, is_open: false } = &body { words.iter().exactly_one().ok().cloned() } else { None };
        match (word, body) {
            (Some(word), _) => Type(Shape::Word { name: place.clone(), word: Word { description: documentation(schema), ..word } }),
            (None, Body::Alias(target)) => target,
            (None, body) => self.declare(place.clone(), schema, body),
        }
    }

    // --- [BODIES]

    fn body(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, alternatives: &Alternatives) -> Body<Place<'schemas>> {
        let is_single = alternatives.schemas.len() == 1;
        let (constants, schemas): (Vec<_>, Vec<_>) = alternatives.schemas.iter().partition_map(|schema| match &schema.form {
            Form::Constants(values) if is_single || !BuilderDirective::Apart.stands_on(schema) =>
                Either::Left(values.iter().map(move |value| (value, documentation(schema).filter(|_| !is_single && values.len() == 1)))),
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

        match <[Member<'_, _>; 1]>::try_from(members) {
            _ if alternatives.schemas.iter().any(|schema| schema.form == Form::Any) => Body::Alias(Type(Shape::Any)),
            Ok([Member::Words { words, is_text }]) => enumeration(contract, words, is_text),
            Ok([Member::Literal(_, annotation)]) => Body::Alias(annotation),
            Ok([Member::Schema(schema)]) => self.single(contract, place, schema),
            Err(members) if members.is_empty() => Body::Alias(Type(if alternatives.is_nullable { Shape::Scalar(Scalar::Null) } else { Shape::Any })),
            Err(members) => self.union(contract, place, members, alternatives.tag.as_deref()),
        }
    }

    fn single(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, schema: &Subschema) -> Body<Place<'schemas>> {
        match &schema.form {
            Form::Any | Form::Never => Body::Alias(Type(Shape::Any)),
            Form::Scalar(Scalar::String) if let Some(format) = schema.format.as_deref().filter(|format| contract.formats.contains(format)) => Body::Alias(Type(Shape::Formatted(format.to_owned()))),
            Form::Scalar(scalar) => Body::Alias(Type(Shape::Scalar(*scalar))),
            Form::Object(object) => self.object(contract, place, object),
            Form::Array { items, minimum } => {
                let item = Box::new(self.annotation(contract, &place.below(0, "Item"), items));
                Body::Alias(Type(if BuilderDirective::OneOrMany.stands_on(schema) { Shape::OneOrMany(item) } else { Shape::List { item, is_filled: *minimum > 0 } }))
            }
            Form::Tuple(items) => {
                let items = iter::zip(1_usize.., items).map(|(number, item)| Box::new(self.annotation(contract, &place.below(number, &format!("Item{number}")), item)));
                Body::Alias(Type(Shape::Tuple { items: items.collect(), name: place.clone() }))
            }
            Form::Reference(reference) => Body::Alias(self.reference(contract.direction, reference)),
            Form::Constants(_) | Form::AnyOf { .. } | Form::AllOf(_) => self.body(contract, place, &contract.alternatives(schema)),
        }
    }

    fn object(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, Object { properties, required, names, others, .. }: &Object) -> Body<Place<'schemas>> {
        let words = names.as_deref().and_then(|names| contract.words(names));
        let stated = properties.iter().filter(|(_, property)| property.form != Form::Never).map(|(key, _)| key);
        let stated = iter::chain(required, stated).unique().collect_vec();
        let value = self.annotation(contract, &place.below(0, "Value"), others);
        if stated.is_empty() && others.form != Form::Never {
            let names = names.as_deref().filter(|_| words.is_some()).map(|names| self.annotation(contract, &place.below(0, "Key"), names));
            let names = names.and_then(|names| if let Type(Shape::Named(name)) = names { Some(name) } else { None });
            return Body::Alias(Type(Shape::Map { names, values: Box::new(value) }));
        }
        let is_closed = words.is_some() || others.form == Form::Never;
        let fields = stated.into_iter().chain(words.iter().flatten()).unique().zip(1_usize..).map(|(key, position)| {
            let property = properties.get(key);
            let is_payload = place.path.last().is_some_and(|(_, word)| *word == key.to_upper_camel_case()) && property.is_some_and(|property| matches!(property.form, Form::Object(_)));
            let place = place.below(position, if is_payload { "Fields" } else { key });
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

    fn union(&mut self, contract: Contract<'schemas>, place: &Place<'schemas>, members: Vec<Member<'_, Place<'schemas>>>, tag: Option<&str>) -> Body<Place<'schemas>> {
        let facts = members.iter().map(|member| match member {
            Member::Words { .. } => Facts::new(JsonType::String),
            Member::Literal(word, _) => Facts::new(*word),
            Member::Schema(schema) => contract.facts(schema, tag),
        });
        let facts = facts.collect_vec();
        let is_external = iter::zip(&members, &facts).all(|(member, facts)| matches!(member, Member::Words { is_text: false, .. }) || facts.is_wrapper());
        let cases = izip!(1_usize.., members, &facts, marks(&facts, tag)).map(|(position, member, facts, mark)| match member {
            Member::Words { words, is_text } => {
                let place = place.below(position, words.iter().exactly_one().ok().filter(|_| !is_text).map_or("Name", |only| only.text.as_str()));
                Case { label: "word".to_owned(), annotation: self.inline(&place, &Subschema::default(), enumeration(contract, words, is_text)), mark, is_owned: true }
            }
            Member::Literal(word, annotation) => Case { label: word.to_string(), annotation, mark, is_owned: true },
            Member::Schema(schema) => {
                let property = if let Some(Mark::Property(keys)) = &mark { keys.first().cloned() } else { None };
                let label = facts.label(mark.as_ref()).or_else(|| schema.title.clone()).or_else(|| schema.reference()?.names().last()).or(property);
                let label = label.unwrap_or_else(|| facts.types.iter().join("_"));
                let place = place.below(position, if matches!(schema.form, Form::Array { .. }) { "" } else { &label });
                Case { label, annotation: self.annotation(contract, &place, schema), mark, is_owned: self.is_owned(contract, schema) }
            }
        });
        let cases = iter::zip(cases, &facts).sorted_by_key(|(case, facts)| {
            let types = if let Some(Mark::Types { key: None, types }) = &case.mark { Some(types) } else { None };
            (case.mark.is_none(), types.is_some(), types.is_some_and(|types| types.contains(JsonType::Number)), Reverse(facts.required().count()))
        });
        let cases = cases.map(|(case, _)| case).collect_vec();

        let word = |case: &Case<_>| if let Some(Mark::Constant { values, .. }) = &case.mark { matches!(values.as_slice(), [Value::String(_)]) } else { false };
        let tag = cases.iter().map(|case| case.key().filter(|_| word(case) && case.is_owned)).all_equal_value().ok().flatten().cloned();
        let types = cases.iter().map(|case| if let Some(Mark::Types { key: None, types }) = &case.mark { Some(*types) } else { None }).fold_options(JsonTypeSet::empty(), JsonTypeSet::union);
        let is_open = match contract.additions {
            Additions::Refused => false,
            Additions::Named => is_external || cases.iter().any(|case| case.key().is_some()),
            Additions::Any => true,
        };
        let reading = match (tag, types) {
            (Some(key), _) => Reading::Tag(key),
            (None, _) if is_external && cases.iter().all(|case| case.is_owned) => Reading::Key,
            (None, Some(types)) if !(types.contains(JsonType::Integer) && types.contains(JsonType::Number)) => Reading::Type,
            (None, _) if cases.iter().all(|case| case.mark.is_some()) => Reading::Mark,
            (None, _) => Reading::Trial,
        };
        Body::Union(Union { cases, reading, is_open })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn family(schema: &Subschema) -> Option<&str> { schema.extensions.get(FAMILY)?.as_str() }

fn documentation(schema: &Subschema) -> Option<String> {
    let description = schema.description.as_deref().map(|text| text.split_whitespace().join(" "));
    let default = schema.default.as_ref().filter(|value| !value.is_null() && schema.form != Form::Constants(vec![(*value).clone()]));
    Some(iter::chain(description, default.map(|value| format!("(default: {value})"))).join(" ")).filter(|text| !text.is_empty())
}

fn enumeration<Name>(contract: Contract<'_>, words: Vec<Word>, is_text: bool) -> Body<Name> { Body::Words { is_open: is_text || contract.additions != Additions::Refused && words.len() > 1, words } }

fn shared<'schemas>(contracts: &[Contract<'schemas>]) -> BTreeSet<&'schemas Reference> {
    let schemas = |direction| contracts.iter().find(|contract| contract.direction == direction).map(|contract| contract.schemas);
    let Some((sent, received)) = schemas(Direction::Sent).zip(schemas(Direction::Received)) else { return BTreeSet::new() };
    let uses = DiGraphMap::<_, ()>::from_edges(sent.iter().flat_map(|(reference, schema)| schema.references().into_iter().map(move |used| (reference, used))));
    let is_unequal = |reference: &&Reference| sent.get(*reference).is_none_or(|schema| received.get(*reference) != Some(schema));
    let unequal = Dfs { stack: iter::chain(sent.keys(), uses.nodes()).filter(is_unequal).collect(), discovered: uses.visit_map() };
    let unequal = unequal.iter(Reversed(&uses)).collect::<BTreeSet<_>>();
    sent.keys().filter(|reference| !unequal.contains(reference)).collect()
}
