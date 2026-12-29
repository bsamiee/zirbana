use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use percent_encoding::percent_decode_str;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_untagged::UntaggedEnumVisitor;

use crate::schema::{AdditionalProperties, DeclarationError, Keywords, TypeName, decode, suffixed};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Operations<'name> {
    input: SchemaGenerator,
    output: SchemaGenerator,
    requests: BTreeMap<&'name str, (schemars::Schema, schemars::Schema)>,
    result: schemars::Schema,
    templates: Vec<schemars::Schema>,
    progress: schemars::Schema,
    progress_prefix: &'name str,
}

#[derive(Debug)]
pub struct Sources {
    pub typescript: String,
    pub python: String,
    pub csharp: String,
}

#[derive(Debug)]
pub struct ResultParameter;

impl JsonSchema for ResultParameter {
    fn schema_name() -> Cow<'static, str> { "OperationOutput".into() }

    fn json_schema(_: &mut SchemaGenerator) -> schemars::Schema { json_schema!({"x-operation-output": true}) }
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

    pub fn render(&self) -> Result<Sources, DeclarationError> {
        let (input, output) = (&decode(self.input.definitions())?, &decode(self.output.definitions())?);
        let requests = self.requests.iter().map(|(&command, (request, answer))| Ok((command, decode(request.as_value())?, decode(answer.as_value())?)));
        let requests = requests.collect::<Result<Vec<(_, Schema<'_>, Schema<'_>)>, DeclarationError>>()?;
        let templates = self.templates.iter().map(|template| decode::<Schema<'_>>(template.as_value())).collect::<Result<Vec<_>, _>>()?;
        let templates = templates.iter().filter_map(|template| {
            let (name, schema) = resolve(output, template.0.reference?)?;
            Some((schema.0.family?, name))
        });
        let reserved = [typescript::RESERVED, python::RESERVED, csharp::RESERVED, &["T"]];
        let mut model = Model {
            input,
            output,
            templates: templates.collect(),
            references: BTreeMap::new(),
            names: reserved.into_iter().flatten().map(|&name| name.to_owned()).collect(),
            declarations: BTreeMap::new(),
        };
        model.root(Contract::Output, &decode(self.result.as_value())?, "OperationResult");
        model.root(Contract::Output, &decode(self.progress.as_value())?, "Progress");
        let operations = requests.iter().map(|(command, request, answer)| {
            let name = command.to_upper_camel_case();
            (*command, (model.root(Contract::Input, request, &format!("{name}Input")), model.shape(Contract::Output, answer, &format!("{name}Output"))))
        });
        let operations = operations.collect();
        let catalog = Catalog { declarations: &model.declarations, parameterized: model.parameterized(), operations, progress_prefix: self.progress_prefix };
        Ok(Sources { typescript: typescript::render(&catalog), python: python::render(&catalog), csharp: csharp::render(&catalog) })
    }
}

// --- [SCHEMAS]

#[derive(Debug, Clone, Default, PartialEq)]
struct Schema<'schema>(Keywords<'schema, Self>);

impl<'de: 'schema, 'schema> Deserialize<'de> for Schema<'schema> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new().bool(|_| Ok(Self::default())).map(|keywords| keywords.deserialize().map(Self)).deserialize(deserializer)
    }
}

enum Kind<'schema> {
    Record,
    Union,
    Words(Vec<&'schema str>),
}

impl Schema<'_> {
    fn is_null(&self) -> bool { self.0.types == [TypeName::Null] }

    fn admits_null(&self) -> bool { self.0.alternatives.iter().any(Self::is_null) || self.0.types.contains(&TypeName::Null) || self.0.words.iter().flatten().any(Value::is_null) }

    fn alternatives(&self) -> impl Iterator<Item = &Self> { self.0.alternatives.iter().filter(|case| !case.is_null()) }

    fn has_alternatives_alone(&self) -> bool { Keywords { alternatives: Vec::new(), ..self.0.clone() } == Keywords::default() }

    fn kind(&self) -> Option<Kind<'_>> {
        let Keywords { words, properties, parts, types, pattern_properties, additional_properties, .. } = &self.0;
        let choices = words.as_ref().and_then(|words| words.iter().filter(|word| !word.is_null()).map(Value::as_str).collect::<Option<Vec<_>>>());
        let constants = self.alternatives().map(|case| case.0.constant.as_ref()?.as_str()).collect::<Option<Vec<_>>>().filter(|constants| constants.len() > 1 && properties.is_none());
        let is_open = !pattern_properties.is_empty() || matches!(additional_properties, Some(AdditionalProperties::Open | AdditionalProperties::Each(_)));
        let is_record = properties.is_some() || !parts.is_empty() || *types == [TypeName::Object] && !is_open;
        let union = self.alternatives().nth(1).map(|_| Kind::Union);
        choices.or(constants).map(Kind::Words).or(union).or_else(|| is_record.then_some(Kind::Record))
    }
}

// --- [SHAPES]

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

impl Shape {
    fn nullable(self, applies: bool) -> Self {
        match (applies, self) {
            (true, value @ (Self::Null | Self::Nullable(_))) | (false, value) => value,
            (true, value) => Self::Nullable(Box::new(value)),
        }
    }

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
        iter::from_fn(move || {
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
            Self::Record(fields) => Either::Left(fields.iter().map(|field| &field.shape)),
            Self::Union(cases) => Either::Right(cases.iter()),
            Self::Words(_) => Either::Right([].iter()),
        }
        .flat_map(Shape::nested)
    }
}

// --- [MODEL]

struct Model<'schema> {
    input: &'schema BTreeMap<&'schema str, Schema<'schema>>,
    output: &'schema BTreeMap<&'schema str, Schema<'schema>>,
    templates: BTreeMap<&'schema str, &'schema str>,
    references: BTreeMap<(Contract, &'schema str), Shape>,
    names: BTreeSet<String>,
    declarations: BTreeMap<String, Declaration>,
}

impl<'schema> Model<'schema> {
    const fn definitions(&self, contract: Contract) -> &'schema BTreeMap<&'schema str, Schema<'schema>> {
        match contract {
            Contract::Input => self.input,
            Contract::Output => self.output,
        }
    }

    fn root(&mut self, contract: Contract, schema: &Schema<'schema>, name: &str) -> Shape {
        match schema.0.reference {
            Some(reference) => self.reference(contract, reference, name, Some(name)),
            None => self.shape(contract, schema, name),
        }
    }

    fn reference(&mut self, contract: Contract, reference: &str, context: &str, preferred: Option<&str>) -> Shape {
        let definitions = self.definitions(contract);
        let Some((key, schema)) = resolve(definitions, reference) else { return Shape::Json };
        if let Some(shape) = self.references.get(&(contract, key)) {
            return shape.clone();
        }
        let template = match contract {
            Contract::Input => None,
            Contract::Output => schema.0.family.and_then(|family| Some((family, *self.templates.get(family)?))),
        };
        let base = key.trim_end_matches(|digit: char| digit.is_ascii_digit());
        let is_numbered = key.strip_prefix(base).and_then(|suffix| suffix.parse::<usize>().ok()).is_some_and(|number| number > 1) && definitions.contains_key(base);
        let hint = template.map(|(family, _)| family).or(preferred).unwrap_or(if is_numbered { base } else { key });
        let shape = match (schema.kind(), template) {
            (Some(Kind::Record), Some((family, generic)))
                if generic != key
                    && let Some(applied) = self.specialize(family, generic, schema) =>
                applied,
            (Some(kind), _) => {
                let name = hint.to_upper_camel_case();
                let qualified = self.names.contains(&name).then(|| {
                    let scope = context.strip_suffix("Item").or_else(|| context.strip_suffix("Value")).unwrap_or(context);
                    let scope = scope.strip_suffix("Output").unwrap_or(scope);
                    format!("{}{name}", scope.strip_suffix(&name).unwrap_or(scope))
                });
                let declared = |unique: String| Shape::Reference(unique).nullable(schema.admits_null());
                declared(self.declare(&name, qualified.as_deref().unwrap_or(&name), |model, unique| {
                    model.references.insert((contract, key), declared(unique.to_owned()));
                    model.body(contract, schema, unique, &name, kind)
                }))
            }
            (None, _) => self.shape(contract, schema, hint),
        };
        self.references.insert((contract, key), shape.clone());
        shape
    }

    fn specialize(&mut self, family: &str, key: &str, schema: &Schema<'schema>) -> Option<Shape> {
        let Shape::Reference(name) = self.reference(Contract::Output, key, family, Some(family)) else { return None };
        let argument = properties(&inherited(self.output, schema)).into_iter().find_map(|(property, value)| {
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

    fn shape(&mut self, contract: Contract, schema: &Schema<'schema>, name: &str) -> Shape {
        let Keywords { reference, constant, types, is_operation_output, .. } = &schema.0;
        let named = types.iter().find(|&&kind| kind != TypeName::Null).or_else(|| types.first());
        match (reference, schema.kind(), named) {
            (Some(reference), None, _) => self.reference(contract, reference, name, None),
            _ if *is_operation_output => Shape::Parameter,
            _ if let Some(value) = constant => Shape::Literal(value.clone()),
            (_, Some(kind), _) => Shape::Reference(self.declare(name, name, |model, unique| model.body(contract, schema, unique, name, kind))).nullable(schema.admits_null()),
            (.., Some(&primary)) => self.primitive(contract, schema, name, primary).nullable(schema.admits_null()),
            _ if let Ok(only) = schema.alternatives().exactly_one() => self.shape(contract, only, name).nullable(schema.admits_null()),
            _ => Shape::Json,
        }
    }

    fn primitive(&mut self, contract: Contract, schema: &Schema<'schema>, name: &str, kind: TypeName) -> Shape {
        let Keywords { format, items, prefix_items, pattern_properties, additional_properties, .. } = &schema.0;
        match kind {
            TypeName::Null => Shape::Null,
            TypeName::Boolean => Shape::Boolean,
            TypeName::Integer => {
                let format = format.unwrap_or_default();
                Shape::Integer { unsigned: format.starts_with("uint"), wide: !matches!(format.trim_start_matches('u'), "int8" | "int16" | "int32") }
            }
            TypeName::Number => Shape::Number,
            TypeName::String if *format == Some("uuid") => Shape::Guid,
            TypeName::String => Shape::String,
            TypeName::Array if let Some(elements) = prefix_items =>
                Shape::Tuple(iter::zip(1_usize.., elements).map(|(position, item)| self.shape(contract, item, &format!("{name}{position}"))).collect()),
            TypeName::Array => Shape::List(Box::new(items.as_ref().map_or(Shape::Json, |item| self.shape(contract, item, &suffixed(name, ["item"]))))),
            TypeName::Object => {
                let additional = if let Some(AdditionalProperties::Each(value)) = additional_properties { Some(&**value) } else { None };
                let value = pattern_properties.values().next().or(additional);
                Shape::Map(Box::new(value.map_or(Shape::Json, |value| self.shape(contract, value, &suffixed(name, ["value"])))))
            }
        }
    }

    fn record(&mut self, contract: Contract, name: &str, schemas: &[&Schema<'schema>]) -> Declaration {
        let definitions = self.definitions(contract);
        let parts = schemas.iter().flat_map(|schema| inherited(definitions, schema)).collect::<Vec<_>>();
        let required = parts.iter().flat_map(|part| &part.0.required).collect::<BTreeSet<_>>();
        let fields = properties(&parts).into_iter().map(|(field, schema)| {
            let shape = self.shape(contract, schema, &suffixed(name, [field]));
            let presence = match (contract, &shape) {
                _ if required.contains(&field) => Presence::Required,
                (Contract::Input, Shape::Nullable(_)) if schema.0.default.is_some() => Presence::ExplicitNull,
                _ => Presence::Optional,
            };
            Field { name: field.to_owned(), shape, presence }
        });
        Declaration::Record(fields.collect())
    }

    fn body(&mut self, contract: Contract, schema: &Schema<'schema>, name: &str, preferred: &str, kind: Kind<'_>) -> Declaration {
        match kind {
            Kind::Record => self.record(contract, name, &[schema]),
            Kind::Words(words) => Declaration::Words(words.into_iter().map(str::to_owned).collect()),
            Kind::Union => {
                let cases = schema.0.alternatives.iter().flat_map(|case| match case.0.alternatives.as_slice() {
                    nested @ [_, ..] if case.has_alternatives_alone() => nested,
                    _ => slice::from_ref(case),
                });
                let options = cases.filter(|case| !case.is_null()).map(|case| self.alternative(contract, schema, case, name, preferred));
                Declaration::Union(options.dedup().collect())
            }
        }
    }

    fn alternative(&mut self, contract: Contract, schema: &Schema<'schema>, case: &Schema<'schema>, name: &str, preferred: &str) -> Shape {
        let Keywords { title, properties, required, words, reference, .. } = &case.0;
        let tag = properties.iter().flatten().find_map(|(_, field)| field.0.constant.as_ref()?.as_str());
        let word = title
            .or(tag)
            .or_else(|| properties.as_ref()?.keys().copied().exactly_one().ok())
            .or_else(|| required.iter().copied().exactly_one().ok())
            .or_else(|| words.as_ref().map(|words| words.iter().exactly_one().ok().and_then(Value::as_str).unwrap_or("Name")))
            .or_else(|| reference.map(|_| ""))
            .unwrap_or("Base");
        let variant = suffixed(name, [word]);
        let base = suffixed(tag.map_or(preferred, |_| name), [word]);
        let is_extended = schema.0.properties.is_some() || !schema.0.parts.is_empty() || schema.0.reference.is_some();
        match case.kind() {
            _ if is_extended => Shape::Reference(self.declare(&base, &variant, |model, unique| model.record(contract, unique, &[schema, case]))),
            Some(kind) => Shape::Reference(self.declare(&base, &variant, |model, unique| model.body(contract, case, unique, &base, kind))).nullable(case.admits_null()),
            None => self.shape(contract, case, &variant),
        }
    }

    fn parameterized(&self) -> BTreeSet<&str> {
        iter::successors(Some(BTreeSet::new()), |known| {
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

// --- [CATALOG]

struct Catalog<'model> {
    declarations: &'model BTreeMap<String, Declaration>,
    parameterized: BTreeSet<&'model str>,
    operations: BTreeMap<&'model str, (Shape, Shape)>,
    progress_prefix: &'model str,
}

impl Catalog<'_> {
    fn named(&self, name: &str, parameter: &str) -> String { if self.parameterized.contains(name) { [name, parameter].concat() } else { name.to_owned() } }

    fn alternatives<'shape>(&self, options: &'shape [Shape]) -> (Vec<&'shape Shape>, Option<&'shape Shape>) {
        let null = options.iter().any(|option| matches!(option, Shape::Nullable(_) | Shape::Null)).then_some(&Shape::Null);
        let values = options.iter().map(|option| if let Shape::Nullable(value) = option { &**value } else { option }).filter(|option| !matches!(option, Shape::Null));
        let text = values.clone().any(|option| self.is_open_text(option) == Some(true)).then_some(&Shape::String);
        (text.into_iter().chain(values.filter(|option| text.is_none() || self.is_open_text(option).is_none())).collect(), null)
    }

    fn is_open_text(&self, shape: &Shape) -> Option<bool> {
        match shape {
            Shape::String | Shape::Guid => Some(true),
            Shape::Literal(Value::String(_)) => Some(false),
            Shape::Reference(name) => match self.declarations.get(name)? {
                Declaration::Words(_) => Some(false),
                Declaration::Union(options) => options.iter().map(|option| self.is_open_text(option)).try_fold(false, |is_open, option| option.map(|option| is_open || option)),
                Declaration::Record(_) => None,
            },
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn resolve<'model, 'schema>(definitions: &'model BTreeMap<&'schema str, Schema<'schema>>, reference: &str) -> Option<(&'schema str, &'model Schema<'schema>)> {
    let decoded = percent_decode_str(reference).decode_utf8_lossy();
    let name = if decoded.contains('~') { Cow::Owned(decoded.replace("~1", "/").replace("~0", "~")) } else { decoded };
    definitions.get_key_value(name.as_ref()).map(|(&name, schema)| (name, schema))
}

fn inherited<'model, 'schema>(definitions: &'model BTreeMap<&'schema str, Schema<'schema>>, schema: &'model Schema<'schema>) -> Vec<&'model Schema<'schema>> {
    let target = schema.0.reference.and_then(|reference| resolve(definitions, reference)).map(|(_, target)| target);
    schema.0.parts.iter().chain(target).flat_map(|part| inherited(definitions, part)).chain([schema]).collect()
}

fn properties<'model, 'schema>(parts: &[&'model Schema<'schema>]) -> BTreeMap<&'schema str, &'model Schema<'schema>> {
    parts.iter().flat_map(|part| part.0.properties.iter().flatten()).map(|(&name, property)| (name, property)).collect()
}

fn unique(names: &mut BTreeSet<String>, hint: &str) -> String {
    let name = hint.to_upper_camel_case();
    let word = if name.starts_with(char::is_alphabetic) { name } else { format!("Value{name}") };
    iter::once(word.clone()).chain((2..=names.len().saturating_add(1)).map(|suffix| format!("{word}{suffix}"))).find(|candidate| names.insert(candidate.clone())).unwrap_or(word)
}

fn quoted(value: &str) -> String { Value::from(value).to_string() }
