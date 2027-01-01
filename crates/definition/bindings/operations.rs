use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use heck::ToUpperCamelCase;
use itertools::Itertools;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use zirbana::resource::message::{Reference, Subschema};

use crate::errors::{DeclarationError, decode};
use crate::messages::{Additions, Contract, Direction, PARAMETER};
use crate::types::{Type, Types};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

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
    fn json_schema(_: &mut SchemaGenerator) -> Schema { json_schema!({ PARAMETER: true }) }
}

#[derive(Debug)]
pub struct Operations<'name> {
    contracts: Contracts,
    names: BTreeSet<&'name str>,
    progress_prefix: &'name str,
}

impl<'name> Operations<'name> {
    pub fn new<Outcome: JsonSchema, Progress: JsonSchema>(progress_prefix: &'name str) -> Self {
        let mut contracts = Contracts::default();
        contracts.answer::<Outcome>("result".to_owned());
        contracts.answer::<Progress>("progress".to_owned());
        Self { contracts, names: BTreeSet::new(), progress_prefix }
    }

    pub fn template<Report: JsonSchema>(&mut self) { drop(self.contracts.output.subschema_for::<Report>()); }

    pub fn register<Input: JsonSchema, Output: JsonSchema>(&mut self, name: &'name str) {
        self.contracts.request::<Input>(format!("{name}-input"));
        self.contracts.answer::<Output>(format!("{name}-output"));
        self.names.insert(name);
    }

    pub fn render(&self) -> Result<Sources, DeclarationError> {
        const RESERVED: &[&str] = &[
            "Engine",
            "Final",
            "Generic",
            "Guid",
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
            "ReadonlyArray",
            "Record",
            "Requests",
            "System",
            "TypeVar",
            "TypedDict",
            "Utf8JsonReader",
            "Utf8JsonWriter",
        ];
        let (annotations, types) = self.contracts.lower(RESERVED, "uuid", Additions::Any)?;
        let operations = self.names.iter().filter_map(|&name| {
            let [input, output] = ["input", "output"].map(|side| Reference::new([format!("{name}-{side}").as_str()]));
            let [sent, received] = &annotations;
            Some((name, sent.get(&input)?.clone(), received.get(&output)?.clone()))
        });
        let module = Module {
            header: "Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.",
            constant: ["PROGRESS_PREFIX", self.progress_prefix],
            types,
            operations: operations.collect(),
        };
        Ok(Sources { typescript: typescript::file(&module), python: python::file(&module), csharp: csharp::operations(&module) })
    }
}

#[derive(Debug, Default)]
pub struct Protocol<'name> {
    contracts: Contracts,
    published: Vec<&'name str>,
}

impl<'name> Protocol<'name> {
    pub fn new(published: impl IntoIterator<Item = &'name str>) -> Self { Self { published: published.into_iter().collect(), ..Self::default() } }

    pub fn request<Message: JsonSchema>(&mut self) { self.contracts.request::<Message>(Message::schema_name().into_owned()); }
    pub fn response<Message: JsonSchema>(&mut self) { self.contracts.answer::<Message>(Message::schema_name().into_owned()); }

    pub fn render(&self, header: &str, identity: &str) -> Result<Sources, DeclarationError> {
        let (_, types) = self.contracts.lower(&["Json", "JsonValue", "Protocol", "Spoken"], "microseconds", Additions::Refused)?;
        let module = Module { header, constant: ["PROTOCOL", identity], types, operations: Vec::new() };
        Ok(Sources { typescript: typescript::file(&module), python: python::file(&module), csharp: csharp::protocol(&module, &self.published) })
    }
}

struct Module<'types> {
    header: &'types str,
    constant: [&'types str; 2],
    types: Types,
    operations: Vec<(&'types str, Type, Type)>,
}

#[derive(Debug)]
struct Contracts {
    input: SchemaGenerator,
    output: SchemaGenerator,
    requests: Vec<(String, Schema)>,
    answers: Vec<(String, Schema)>,
}

impl Contracts {
    fn request<Message: JsonSchema>(&mut self, name: String) { self.requests.push((name, self.input.subschema_for::<Message>())); }
    fn answer<Message: JsonSchema>(&mut self, name: String) { self.answers.push((name, self.output.subschema_for::<Message>())); }

    fn lower(&self, reserved: &[&str], format: &str, additions: Additions) -> Result<([BTreeMap<Reference, Type>; 2], Types), DeclarationError> {
        let (requests, answers) = (schemas(&self.input, &self.requests)?, schemas(&self.output, &self.answers)?);
        let roots = requests.iter().rev().filter(|(root, _)| !root.is_definition()).filter_map(|(root, schema)| Some((schema.reference()?, root)));
        let roots = roots.collect::<HashMap<_, _>>();
        let name = |direction: Direction, reference: &Reference| {
            let (named, schemas) = match direction {
                Direction::Sent => (roots.get(reference).copied().unwrap_or(reference), &requests),
                Direction::Received => (reference, &answers),
            };
            let key = named.names().join("_");
            let unnumbered = key.trim_end_matches(|letter: char| letter.is_ascii_digit());
            let name = if schemas.contains_key(&Reference::definition(unnumbered)) { unnumbered } else { key.strip_suffix("-output").unwrap_or(&key) };
            name.to_upper_camel_case()
        };
        let (sent, received) = (Contract::new(Direction::Sent, &requests), Contract::new(Direction::Received, &answers));
        let formats = [format];
        let contracts = [sent, Contract { additions, ..received }].map(|contract| Contract { formats: &formats, declares_every: false, ..contract });
        Ok(Types::lower(contracts, "", &mut reserved.iter().map(|&word| word.to_owned()).collect(), name))
    }
}

impl Default for Contracts {
    fn default() -> Self {
        let settings = SchemaSettings::draft2020_12().with(|settings| settings.untagged_enum_variant_titles = true);
        Self { input: settings.clone().into_generator(), output: settings.for_serialize().into_generator(), requests: Vec::new(), answers: Vec::new() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn schemas(generator: &SchemaGenerator, roots: &[(String, Schema)]) -> Result<BTreeMap<Reference, Subschema>, DeclarationError> {
    let definitions = generator.definitions().iter().map(|(name, schema)| Ok((Reference::definition(name), decode(schema)?)));
    let roots = roots.iter().map(|(name, schema)| Ok((Reference::new([name.as_str()]), decode(schema.as_value())?)));
    iter::chain(definitions, roots).collect()
}
