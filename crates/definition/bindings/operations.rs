use std::borrow::Cow;
use std::collections::BTreeMap;

use heck::ToUpperCamelCase;
use itertools::Itertools;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, SchemaGenerator, json_schema};

use crate::declarations::{Catalog, Declaration, Usage};
use crate::lowering::{Contract, Lowering, Source};
use crate::schema::{DeclarationError, Definitions, Node, decode};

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

    fn json_schema(_: &mut SchemaGenerator) -> schemars::Schema { json_schema!({"x-operation-output": true}) }
}

#[derive(Debug)]
struct Contracts {
    input: SchemaGenerator,
    output: SchemaGenerator,
}

impl Default for Contracts {
    fn default() -> Self {
        let settings = SchemaSettings::draft2020_12().with(|settings| settings.untagged_enum_variant_titles = true);
        Self { input: settings.clone().into_generator(), output: settings.for_serialize().into_generator() }
    }
}

// --- [ENGINE_OPERATIONS]

#[derive(Debug)]
pub struct Operations<'name> {
    contracts: Contracts,
    requests: BTreeMap<&'name str, (schemars::Schema, schemars::Schema)>,
    result: schemars::Schema,
    templates: Vec<schemars::Schema>,
    progress: schemars::Schema,
    progress_prefix: &'name str,
}

impl<'name> Operations<'name> {
    #[must_use]
    pub fn new<Outcome: JsonSchema, Progress: JsonSchema>(progress_prefix: &'name str) -> Self {
        let mut contracts = Contracts::default();
        let (result, progress) = (contracts.output.subschema_for::<Outcome>(), contracts.output.subschema_for::<Progress>());
        Self { contracts, requests: BTreeMap::new(), result, templates: Vec::new(), progress, progress_prefix }
    }

    pub fn template<Report: JsonSchema>(&mut self) { self.templates.push(self.contracts.output.subschema_for::<Report>()); }

    pub fn register<Input: JsonSchema, Output: JsonSchema>(&mut self, name: &'name str) {
        self.requests.insert(name, (self.contracts.input.subschema_for::<Input>(), self.contracts.output.subschema_for::<Output>()));
    }

    pub fn render(&self) -> Result<Sources, DeclarationError> {
        let (requested, reported): (Definitions<'_>, Definitions<'_>) = (decode(self.contracts.input.definitions())?, decode(self.contracts.output.definitions())?);
        let (input, output) = (Source { contract: Contract::Input, definitions: &requested }, Source { contract: Contract::Output, definitions: &reported });
        let templates = self.templates.iter().map(|template| decode::<Node<'_>>(template.as_value())).collect::<Result<Vec<_>, _>>()?;
        let templates = templates.iter().filter_map(|template| {
            let (name, node) = reported.get(template.shape.reference()?)?;
            Some((node.family?, name))
        });
        let reserved = [typescript::RESERVED, python::RESERVED, csharp::RESERVED].concat();
        let mut lowering = Lowering::new(reserved.into_iter().map(str::to_owned), templates);
        let result = lowering.root(output, &decode(self.result.as_value())?, "OperationResult");
        let progress = lowering.root(output, &decode(self.progress.as_value())?, "Progress");
        let operations = self.requests.iter().map(|(&command, (request, answer))| {
            let name = command.to_upper_camel_case();
            let request = lowering.root(input, &decode(request.as_value())?, &format!("{name}Input"));
            Ok((command, (request, lowering.lower(output, &decode(answer.as_value())?, &format!("{name}Output")))))
        });
        let operations = operations.collect::<Result<BTreeMap<_, _>, DeclarationError>>()?;
        let reported = operations.values().map(|(_, answer)| answer).chain([&result, &progress]);
        let catalog = Catalog::new(lowering.finish(), operations.values().map(|(request, _)| request), reported);
        let prefix = self.progress_prefix;
        Ok(Sources {
            typescript: typescript::operations(&catalog, &operations, prefix),
            python: python::operations(&catalog, &operations, prefix),
            csharp: csharp::operations(&catalog, &operations, prefix),
        })
    }
}

// --- [PROTOCOLS]

#[derive(Debug, Default)]
pub struct Protocol<'name> {
    contracts: Contracts,
    requests: Vec<(Cow<'static, str>, schemars::Schema)>,
    responses: Vec<(Cow<'static, str>, schemars::Schema)>,
    published: Vec<&'name str>,
}

impl<'name> Protocol<'name> {
    #[must_use]
    pub fn new(published: impl IntoIterator<Item = &'name str>) -> Self { Self { published: published.into_iter().collect(), ..Self::default() } }

    pub fn request<Message: JsonSchema>(&mut self) { self.requests.push((Message::schema_name(), self.contracts.input.subschema_for::<Message>())); }

    pub fn response<Message: JsonSchema>(&mut self) { self.responses.push((Message::schema_name(), self.contracts.output.subschema_for::<Message>())); }

    pub fn render(&self, header: &str, identity: &str) -> Result<Sources, DeclarationError> {
        let (requested, answered): (Definitions<'_>, Definitions<'_>) = (decode(self.contracts.input.definitions())?, decode(self.contracts.output.definitions())?);
        let (input, output) = (Source { contract: Contract::Input, definitions: &requested }, Source { contract: Contract::Output, definitions: &answered });
        let mut lowering = Lowering::new(["Json", "JsonValue", "Protocol", "Spoken"].map(str::to_owned), []);
        let messages = self.requests.iter().map(|message| (input, message)).chain(self.responses.iter().map(|message| (output, message)));
        let roots = messages.map(|(source, (name, schema))| Ok(lowering.root(source, &decode(schema.as_value())?, name)));
        let roots = roots.collect::<Result<Vec<_>, DeclarationError>>()?;
        let catalog = Catalog::new(lowering.finish(), &roots, []);
        Ok(Sources {
            typescript: typescript::protocol(&catalog, header, identity),
            python: python::protocol(&catalog, header, identity),
            csharp: csharp::protocol(&catalog, &roots, &self.published, header, identity),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn declarations<'catalog, 'schema>(catalog: &'catalog Catalog<'schema>, render: impl Fn(&'catalog str, &'catalog Declaration<'schema>, Usage) -> String) -> String {
    catalog.declarations.iter().map(|(name, own)| render(name, own, catalog.usage(name))).join("\n\n")
}
