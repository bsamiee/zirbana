use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use heck::ToUpperCamelCase;
use itertools::Itertools;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde_json::{Map, Value};

use crate::bindings::suffixed;
use crate::schema::{SchemaType, reference_key, reference_name, required_fields};

// --- [MODULES] -------------------------------------------------------------------------

mod dotnet;
mod scripting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Operations<'name> {
    input: SchemaGenerator,
    output: SchemaGenerator,
    requests: BTreeMap<&'name str, (Schema, Schema)>,
    result: Schema,
    templates: Vec<Schema>,
    progress: Schema,
    progress_prefix: &'name str,
}

#[derive(Debug)]
pub struct Sources {
    pub typescript: String,
    pub python: String,
    pub dotnet: String,
}

#[derive(Debug)]
pub struct ResultParameter;

impl JsonSchema for ResultParameter {
    fn schema_name() -> Cow<'static, str> { "OperationOutput".into() }

    fn json_schema(_: &mut SchemaGenerator) -> Schema { json_schema!({"x-operation-output": true}) }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Contract {
    Input,
    Output,
}

#[derive(Clone, PartialEq, Eq)]
enum Shape {
    Json,
    Null,
    Boolean,
    Integer { unsigned: bool, wide: bool },
    Number,
    String,
    Guid,
    Literal(Value),
    Parameter,
    Reference(String),
    Applied(String, Box<Self>),
    Nullable(Box<Self>),
    List(Box<Self>),
    Tuple(Vec<Self>),
    Map(Box<Self>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    Required,
    Optional,
    ExplicitNull,
}

#[derive(PartialEq, Eq)]
struct Field {
    name: String,
    shape: Shape,
    presence: Presence,
}

#[derive(PartialEq, Eq)]
enum Declaration {
    Record(Vec<Field>),
    Union(Vec<Shape>),
    Words(Vec<String>),
}

impl Declaration {
    fn fields(&self) -> Option<&[Field]> {
        match self {
            Self::Record(fields) => Some(fields),
            Self::Union(_) | Self::Words(_) => None,
        }
    }

    fn shapes(&self) -> impl Iterator<Item = &Shape> {
        match self {
            Self::Record(fields) => itertools::Either::Left(fields.iter().map(|field| &field.shape)),
            Self::Union(cases) => itertools::Either::Right(cases.iter()),
            Self::Words(_) => itertools::Either::Right([].iter()),
        }
        .flat_map(Shape::nested)
    }
}

struct SchemaModel<'schema> {
    input: &'schema Map<String, Value>,
    output: &'schema Map<String, Value>,
    references: BTreeMap<(Contract, &'schema str), Shape>,
    names: BTreeSet<String>,
    declarations: BTreeMap<String, Declaration>,
    templates: BTreeMap<&'schema str, &'schema str>,
}

impl<'schema> SchemaModel<'schema> {
    const fn definitions(&self, contract: Contract) -> &'schema Map<String, Value> {
        match contract {
            Contract::Input => self.input,
            Contract::Output => self.output,
        }
    }

    fn reference(&mut self, contract: Contract, key: &'schema str, context: &str, root: bool) -> Shape {
        self.references
            .get(&(contract, key))
            .cloned()
            .or_else(|| {
                let decoded = reference_key(key);
                let definitions = self.definitions(contract);
                let schema = definitions.get(decoded.as_ref())?;
                let base = decoded.trim_end_matches(|digit: char| digit.is_ascii_digit());
                let template = match contract {
                    Contract::Input => None,
                    Contract::Output => family(schema).and_then(|name| self.templates.get(name).map(|&generic| (name, generic))),
                };
                let hint = match decoded.strip_prefix(base).and_then(|suffix| suffix.parse::<usize>().ok()) {
                    _ if let Some((name, _)) = template => name,
                    _ if root => context,
                    Some(2..) if definitions.contains_key(base) => base,
                    _ => decoded.as_ref(),
                };
                let shape = match declaration(schema) {
                    Some(Kind::Record)
                        if let Some((name, generic)) = template
                            && generic != key
                            && let Some(applied) = self.specialize(name, generic, schema) =>
                        applied,
                    Some(declare) => {
                        let preferred = hint.to_upper_camel_case();
                        let qualified = self.names.contains(&preferred).then(|| {
                            let scope = context.strip_suffix("Item").or_else(|| context.strip_suffix("Value")).unwrap_or(context);
                            let scope = scope.strip_suffix("Output").unwrap_or(scope);
                            format!("{}{preferred}", scope.strip_suffix(&preferred).unwrap_or(scope))
                        });
                        let reference = |name| nullable(admits_null(schema), Shape::Reference(name));
                        reference(self.declare(&preferred, qualified.as_deref().unwrap_or(&preferred), |model, name| {
                            model.references.insert((contract, key), reference(name.to_owned()));
                            model.body(contract, schema, name, &preferred, declare)
                        }))
                    }
                    None => self.shape(contract, schema, hint),
                };
                self.references.insert((contract, key), shape.clone());
                Some(shape)
            })
            .unwrap_or(Shape::Json)
    }

    fn specialize(&mut self, family: &str, key: &'schema str, schema: &'schema Value) -> Option<Shape> {
        let Shape::Reference(name) = self.reference(Contract::Output, key, family, true) else { return None };
        let (properties, _) = fields(self.output, [schema]);
        let argument = properties.into_iter().find_map(|(property, value)| {
            let concrete = self.shape(Contract::Output, value, &suffixed(&name, [property]));
            let field = self.declarations.get(&name)?.fields()?.iter().find(|field| field.name == property)?;
            field.shape.argument(concrete)
        })?;
        Some(Shape::Applied(name, argument))
    }

    fn declare(&mut self, preferred: &str, qualified: &str, build: impl FnOnce(&mut Self, &str) -> Declaration) -> String {
        let name = unique(&mut self.names, qualified);
        let body = build(self, &name);
        match self.declarations.get(preferred) {
            Some(known) if *known == body => {
                self.names.remove(&name);
                preferred.to_owned()
            }
            _ => {
                self.declarations.insert(name.clone(), body);
                name
            }
        }
    }

    fn root(&mut self, contract: Contract, schema: &'schema Schema, name: &str) -> Shape {
        let schema = schema.as_value();
        match reference(schema) {
            Some(key) => self.reference(contract, key, name, true),
            None => self.shape(contract, schema, name),
        }
    }

    fn shape(&mut self, contract: Contract, schema: &'schema Value, name: &str) -> Shape {
        let children = members(schema);
        match (reference(schema), declaration(schema), schema.get("type")) {
            (Some(key), None, _) => self.reference(contract, key, name, false),
            (..) if schema.get("x-operation-output").is_some() => Shape::Parameter,
            (..) if let Some(value) = schema.get("const") => Shape::Literal(value.clone()),
            (_, Some(declare), _) => {
                let name = self.declare(name, name, |model, unique| model.body(contract, schema, unique, name, declare));
                nullable(admits_null(schema), Shape::Reference(name))
            }
            (_, _, Some(Value::Array(types))) if let Some(kind) = types.iter().filter_map(Value::as_str).find(|&kind| kind != "null") =>
                nullable(types.iter().any(|item| item == "null"), self.primitive(contract, schema, name, kind)),
            (_, _, Some(Value::String(kind))) => self.primitive(contract, schema, name, kind),
            _ if let Ok(child) = children.iter().filter(|child| !is_null(child)).exactly_one() => nullable(admits_null(schema), self.shape(contract, child, name)),
            _ => Shape::Json,
        }
    }

    fn primitive(&mut self, contract: Contract, schema: &'schema Value, name: &str, kind: &str) -> Shape {
        let child = |part| format!("{name}{part}");
        match (kind, SchemaType::primitive(kind)) {
            ("null", _) => Shape::Null,
            (_, Some(SchemaType::Boolean)) => Shape::Boolean,
            (_, Some(SchemaType::Integer)) => {
                let format = schema.get("format").and_then(Value::as_str).unwrap_or_default();
                Shape::Integer { unsigned: format.starts_with("uint"), wide: !matches!(format.trim_start_matches('u'), "int8" | "int16" | "int32") }
            }
            (_, Some(SchemaType::Number)) => Shape::Number,
            (_, Some(SchemaType::String)) if schema.get("format").and_then(Value::as_str) == Some("uuid") => Shape::Guid,
            (_, Some(SchemaType::String)) => Shape::String,
            ("array", _) if let Some(elements) = schema.get("prefixItems").and_then(Value::as_array) =>
                Shape::Tuple(elements.iter().enumerate().map(|(index, item)| self.shape(contract, item, &child(index.saturating_add(1)))).collect()),
            ("array", _) => Shape::List(Box::new(schema.get("items").map_or(Shape::Json, |item| self.shape(contract, item, &suffixed(name, ["item"]))))),
            (_, Some(SchemaType::Record(_))) => {
                let values = schema.get("patternProperties").and_then(Value::as_object).and_then(|patterns| patterns.values().next()).or_else(|| schema.get("additionalProperties"));
                Shape::Map(Box::new(values.map_or(Shape::Json, |value| self.shape(contract, value, &suffixed(name, ["value"])))))
            }
            _ => Shape::Json,
        }
    }

    fn record(&mut self, contract: Contract, name: &str, schemas: impl IntoIterator<Item = &'schema Value>) -> Declaration {
        let (properties, required) = fields(self.definitions(contract), schemas);
        Declaration::Record(
            required_fields(properties, &required)
                .map(|(field, schema, required)| {
                    let shape = self.shape(contract, schema, &suffixed(name, [field]));
                    let presence = match (required, contract, &shape) {
                        (true, ..) => Presence::Required,
                        (false, Contract::Input, Shape::Nullable(_)) if schema.get("default").is_some_and(|value| !value.is_null()) => Presence::ExplicitNull,
                        (false, ..) => Presence::Optional,
                    };
                    Field { name: field.to_owned(), shape, presence }
                })
                .collect(),
        )
    }

    fn body(&mut self, contract: Contract, schema: &'schema Value, name: &str, preferred: &str, kind: Kind) -> Declaration {
        match kind {
            Kind::Record => self.record(contract, name, [schema]),
            Kind::Union => {
                let alternatives = members(schema).iter().flat_map(|case| match members(case) {
                    nested @ [_, ..] if case.as_object().is_some_and(|fields| fields.len() == 1) => nested,
                    _ => core::slice::from_ref(case),
                });
                let options = alternatives.filter(|case| !is_null(case)).map(|option| {
                    let fields = option.get("properties").and_then(Value::as_object);
                    let tag = fields.and_then(|fields| fields.values().find_map(|field| field.get("const")?.as_str()));
                    let case = option
                        .get("title")
                        .and_then(Value::as_str)
                        .or(tag)
                        .or_else(|| fields?.keys().map(String::as_str).exactly_one().ok())
                        .or_else(|| option.get("required")?.as_array()?.iter().exactly_one().ok()?.as_str())
                        .or_else(|| option.get("enum")?.as_array().map(|words| words.iter().exactly_one().ok().and_then(Value::as_str).unwrap_or("Name")))
                        .or_else(|| reference(option).map(|_| ""))
                        .unwrap_or("Base");
                    let variant = suffixed(name, [case]);
                    let base = suffixed(tag.map_or(preferred, |_| name), [case]);
                    match (schema.get("properties"), schema.get("allOf"), reference(schema)) {
                        (None, None, None) if let Some(alternative) = declaration(option) => {
                            let declared = self.declare(&base, &variant, |model, unique| model.body(contract, option, unique, &base, alternative));
                            nullable(admits_null(option), Shape::Reference(declared))
                        }
                        (None, None, None) => self.shape(contract, option, &variant),
                        _ => Shape::Reference(self.declare(&base, &variant, |model, unique| model.record(contract, unique, [schema, option]))),
                    }
                });
                Declaration::Union(options.dedup().collect())
            }
            Kind::Words => Declaration::Words(schema.get("enum").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()),
        }
    }

    fn parameterized(&self) -> BTreeSet<&str> {
        core::iter::successors(Some(BTreeSet::new()), |known| {
            let discovered = self.declarations.iter().filter(|(name, body)| {
                !known.contains(name.as_str())
                    && body.shapes().any(|shape| match shape {
                        Shape::Parameter => true,
                        Shape::Reference(target) => known.contains(target.as_str()),
                        _ => false,
                    })
            });
            let next = discovered.map(|(name, _)| name.as_str()).collect::<BTreeSet<_>>();
            (!next.is_empty()).then(|| known | &next)
        })
        .last()
        .unwrap_or_default()
    }
}

impl Shape {
    fn argument(&self, concrete: Self) -> Option<Box<Self>> {
        match (self, concrete) {
            (Self::Parameter, argument) => Some(Box::new(argument)),
            (Self::Nullable(item), Self::Null) => item.argument(Self::Null),
            (Self::Nullable(item), Self::Nullable(value)) | (Self::List(item), Self::List(value)) | (Self::Map(item), Self::Map(value)) => item.argument(*value),
            (Self::Reference(family), Self::Applied(name, argument)) if *family == name => Some(argument),
            _ => None,
        }
    }

    fn nested(&self) -> impl Iterator<Item = &Self> {
        let mut pending = vec![self];
        core::iter::from_fn(move || {
            let shape = pending.pop()?;
            match shape {
                Self::Nullable(item) | Self::List(item) | Self::Map(item) | Self::Applied(_, item) => pending.push(item),
                Self::Tuple(items) => pending.extend(items.iter().rev()),
                _ => (),
            }
            Some(shape)
        })
    }
}

struct Catalog<'model> {
    declarations: &'model BTreeMap<String, Declaration>,
    parameterized: BTreeSet<&'model str>,
    operations: BTreeMap<&'model str, (Shape, Shape)>,
    progress_prefix: &'model str,
}

#[derive(Clone, Copy)]
enum Kind {
    Record,
    Union,
    Words,
}

impl<'name> Operations<'name> {
    #[must_use]
    pub fn new<Outcome: JsonSchema, Progress: JsonSchema>(progress_prefix: &'name str) -> Self {
        let mut output = SchemaSettings::draft2020_12().for_serialize().with(|settings| settings.untagged_enum_variant_titles = true).into_generator();
        let (result, progress) = (output.subschema_for::<Outcome>(), output.subschema_for::<Progress>());
        Self { input: SchemaSettings::draft2020_12().into_generator(), output, requests: BTreeMap::new(), result, templates: Vec::new(), progress, progress_prefix }
    }

    pub fn template<Report: JsonSchema>(&mut self) { self.templates.push(self.output.subschema_for::<Report>()); }

    pub fn register<Input: JsonSchema, Output: JsonSchema>(&mut self, name: &'name str) { self.requests.insert(name, (self.input.subschema_for::<Input>(), self.output.subschema_for::<Output>())); }

    #[must_use]
    pub fn render(&self) -> Sources {
        let mut model = SchemaModel {
            input: self.input.definitions(),
            output: self.output.definitions(),
            references: BTreeMap::new(),
            names: [
                "AlternativeClassifier",
                "Engine",
                "Final",
                "Generic",
                "Guid",
                "IReadOnlyDictionary",
                "IReadOnlyList",
                "JsonDocument",
                "JsonElement",
                "JsonException",
                "JsonSerializer",
                "JsonSerializerContext",
                "JsonValue",
                "JsonValueKind",
                "Literal",
                "NotRequired",
                "Operation",
                "Operations",
                "OperationJson",
                "Optional",
                "Readonly",
                "ReadonlyArray",
                "Record",
                "Requests",
                "System",
                "T",
                "Type",
                "TypedDict",
                "TypeVar",
                "Utf8JsonReader",
                "Utf8JsonWriter",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            declarations: BTreeMap::new(),
            templates: self
                .templates
                .iter()
                .filter_map(|template| {
                    let key = reference(template.as_value())?;
                    Some((family(self.output.definitions().get(reference_key(key).as_ref())?)?, key))
                })
                .collect(),
        };
        model.root(Contract::Output, &self.result, "OperationResult");
        model.root(Contract::Output, &self.progress, "Progress");
        let operations = self
            .requests
            .iter()
            .map(|(&command, (input, output))| {
                let name = command.to_upper_camel_case();
                (command, (model.root(Contract::Input, input, &format!("{name}Input")), model.shape(Contract::Output, output.as_value(), &format!("{name}Output"))))
            })
            .collect();
        let catalog = Catalog { declarations: &model.declarations, parameterized: model.parameterized(), operations, progress_prefix: self.progress_prefix };
        Sources { typescript: scripting::typescript(&catalog), python: scripting::python(&catalog), dotnet: dotnet::render(&catalog) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reference(schema: &Value) -> Option<&str> { schema.get("$ref")?.as_str().map(reference_name) }

fn members(schema: &Value) -> &[Value] { schema.get("oneOf").or_else(|| schema.get("anyOf")).and_then(Value::as_array).map_or(&[], Vec::as_slice) }

fn family(schema: &Value) -> Option<&str> { schema.get("x-result")?.as_str() }

fn is_null(schema: &Value) -> bool { schema.get("type").and_then(Value::as_str) == Some("null") || schema.get("const").is_some_and(Value::is_null) }

fn admits_null(schema: &Value) -> bool {
    members(schema).iter().any(is_null)
        || schema.get("type").and_then(Value::as_array).is_some_and(|kinds| kinds.iter().any(|kind| kind == "null"))
        || schema.get("enum").and_then(Value::as_array).is_some_and(|words| words.iter().any(Value::is_null))
}

fn declaration(schema: &Value) -> Option<Kind> {
    let closed = schema.get("patternProperties").is_none() && matches!(schema.get("additionalProperties"), None | Some(Value::Bool(false)));
    let has_record = schema.get("properties").is_some() || schema.get("allOf").is_some() || schema.get("type").and_then(Value::as_str) == Some("object") && closed;
    let has_cases = members(schema).iter().filter(|value| !is_null(value)).take(2).count() > 1;
    let has_words = schema.get("enum").and_then(Value::as_array).is_some_and(|words| words.iter().all(|word| word.is_string() || word.is_null()));
    has_words.then_some(Kind::Words).or_else(|| has_cases.then_some(Kind::Union)).or_else(|| has_record.then_some(Kind::Record))
}

fn fields<'schema>(definitions: &'schema Map<String, Value>, schemas: impl IntoIterator<Item = &'schema Value>) -> (BTreeMap<&'schema str, &'schema Value>, BTreeSet<&'schema str>) {
    fn inherit<'source>(definitions: &'source Map<String, Value>, schema: &'source Value, properties: &mut BTreeMap<&'source str, &'source Value>, required: &mut BTreeSet<&'source str>) {
        let inherited = schema.get("allOf").and_then(Value::as_array).into_iter().flatten();
        let held = reference(schema).and_then(|name| definitions.get(reference_key(name).as_ref()));
        inherited.chain(held).for_each(|part| inherit(definitions, part, properties, required));
        required.extend(schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str));
        properties.extend(schema.get("properties").and_then(Value::as_object).into_iter().flatten().map(|(name, property)| (name.as_str(), property)));
    }
    let (mut properties, mut required) = (BTreeMap::new(), BTreeSet::new());
    schemas.into_iter().for_each(|schema| inherit(definitions, schema, &mut properties, &mut required));
    (properties, required)
}

fn nullable(applies: bool, value: Shape) -> Shape {
    match (applies, value) {
        (true, value @ (Shape::Null | Shape::Nullable(_))) | (false, value) => value,
        (true, value) => Shape::Nullable(Box::new(value)),
    }
}

fn unique(names: &mut BTreeSet<String>, hint: &str) -> String {
    let name = hint.to_upper_camel_case();
    let word = match name.chars().next() {
        Some(first) if first.is_alphabetic() => name,
        _ => format!("Value{name}"),
    };
    core::iter::once(word.clone()).chain((2..=names.len().saturating_add(1)).map(|suffix| format!("{word}{suffix}"))).find(|candidate| names.insert(candidate.clone())).unwrap_or(word)
}

fn quoted(value: &str) -> String { Value::from(value).to_string() }
