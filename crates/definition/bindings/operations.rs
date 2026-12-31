use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use heck::ToUpperCamelCase;
use itertools::Itertools;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use zirbana::resource::message::{Form, Object, Reference, Scalar, Subschema};

use crate::errors::{DeclarationError, decode};
use crate::messages::{Additions, Contract, Direction, PARAMETER, family};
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

impl Contracts {
    fn lower<'root, Root: IntoIterator<Item = (String, &'root Schema)>>(
        &self,
        reserved: &[&str],
        formats: &[&str],
        additions: Additions,
        inputs: Root,
        outputs: Root,
    ) -> Result<([BTreeMap<Reference, Type>; 2], Types), DeclarationError> {
        let (requests, answers) = (schemas(&self.input, inputs)?, schemas(&self.output, outputs)?);
        let (asked, answered) = (names(&requests, reserved), names(&answers, reserved));
        let roots = requests.iter().rev().filter(|(root, _)| !root.is_definition());
        let preferred = roots.filter_map(|(root, schema)| Some((schema.reference()?, name(root)))).collect::<HashMap<_, _>>();
        let reported = answered.values().collect::<BTreeSet<_>>();
        let named = |direction: Direction, reference: &Reference| {
            let own = if direction == Direction::Sent { &asked } else { &answered }.get(reference).cloned().unwrap_or_else(|| name(reference));
            match direction {
                Direction::Sent if let Some(preferred) = preferred.get(reference) => preferred.clone(),
                Direction::Sent if reported.contains(&own) => format!("{own}Input"),
                Direction::Received | Direction::Sent => own,
            }
        };
        let (sent, received) = (Contract::new(Direction::Sent, &requests), Contract::new(Direction::Received, &answers));
        Ok(Types::lower(
            [Contract { formats, declares_every: false, ..sent }, Contract { additions, formats, declares_every: false, ..received }],
            &mut reserved.iter().map(|&word| word.to_owned()).collect(),
            named,
        ))
    }
}

// --- [ENGINE_OPERATIONS]

#[derive(Debug)]
pub struct Operations<'name> {
    contracts: Contracts,
    requests: BTreeMap<&'name str, (Schema, Schema)>,
    result: Schema,
    progress: Schema,
    progress_prefix: &'name str,
}

impl<'name> Operations<'name> {
    pub fn new<Outcome: JsonSchema, Progress: JsonSchema>(progress_prefix: &'name str) -> Self {
        let mut contracts = Contracts::default();
        let (result, progress) = (contracts.output.subschema_for::<Outcome>(), contracts.output.subschema_for::<Progress>());
        Self { contracts, requests: BTreeMap::new(), result, progress, progress_prefix }
    }

    pub fn template<Report: JsonSchema>(&mut self) { drop(self.contracts.output.subschema_for::<Report>()); }

    pub fn register<Input: JsonSchema, Output: JsonSchema>(&mut self, name: &'name str) {
        self.requests.insert(name, (self.contracts.input.subschema_for::<Input>(), self.contracts.output.subschema_for::<Output>()));
    }

    pub fn render(&self) -> Result<Sources, DeclarationError> {
        let [input, output] = ["input", "output"].map(|side| move |name: &str| format!("{name}-{side}"));
        let inputs = self.requests.iter().map(|(name, (request, _))| (input(name), request)).collect_vec();
        let outputs = self.requests.iter().map(|(name, (_, answer))| (output(name), answer)).chain([("result".to_owned(), &self.result), ("progress".to_owned(), &self.progress)]).collect_vec();
        let reserved = [typescript::RESERVED, python::RESERVED, csharp::RESERVED].concat();
        let ([sent, received], types) = self.contracts.lower(&reserved, &["uuid"], Additions::Any, inputs, outputs)?;
        let annotation = |annotations: &BTreeMap<Reference, Type>, root: String| annotations.get(&Reference::new([root.as_str()])).cloned();
        let operations = self.requests.keys().filter_map(|&name| Some((name, (annotation(&sent, input(name))?, annotation(&received, output(name))?)))).collect();
        Ok(Sources {
            typescript: typescript::operations(&types, &operations, self.progress_prefix),
            python: python::operations(&types, &operations, self.progress_prefix),
            csharp: csharp::operations(&types, &operations, self.progress_prefix),
        })
    }
}

// --- [PROTOCOLS]

#[derive(Debug, Default)]
pub struct Protocol<'name> {
    contracts: Contracts,
    requests: Vec<(String, Schema)>,
    responses: Vec<(String, Schema)>,
    published: Vec<&'name str>,
}

impl<'name> Protocol<'name> {
    pub fn new(published: impl IntoIterator<Item = &'name str>) -> Self { Self { published: published.into_iter().collect(), ..Self::default() } }

    pub fn request<Message: JsonSchema>(&mut self) { self.requests.push((Message::schema_name().into_owned(), self.contracts.input.subschema_for::<Message>())); }

    pub fn response<Message: JsonSchema>(&mut self) { self.responses.push((Message::schema_name().into_owned(), self.contracts.output.subschema_for::<Message>())); }

    pub fn render(&self, header: &str, identity: &str) -> Result<Sources, DeclarationError> {
        let [inputs, outputs] = [&self.requests, &self.responses].map(|messages| messages.iter().map(|(name, schema)| (name.clone(), schema)));
        let (annotations, types) = self.contracts.lower(&["Json", "JsonValue", "Protocol", "Spoken"], &["microseconds"], Additions::Refused, inputs, outputs)?;
        let roots = annotations.iter().flat_map(BTreeMap::values).collect_vec();
        Ok(Sources {
            typescript: typescript::protocol(&types, header, identity),
            python: python::protocol(&types, header, identity),
            csharp: csharp::protocol(&types, &roots, &self.published, header, identity),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn name(reference: &Reference) -> String { reference.names().join("_").to_upper_camel_case() }

fn schemas<'root>(generator: &SchemaGenerator, roots: impl IntoIterator<Item = (String, &'root Schema)>) -> Result<BTreeMap<Reference, Subschema>, DeclarationError> {
    let definitions = generator.definitions().iter().map(|(name, schema)| Ok((Reference::definition(name), decode(schema)?)));
    let roots = roots.into_iter().map(|(name, schema)| Ok((Reference::new([name.as_str()]), decode(schema.as_value())?)));
    iter::chain(definitions, roots).collect()
}

// --- [NAMES]

fn names(schemas: &BTreeMap<Reference, Subschema>, reserved: &[&str]) -> BTreeMap<Reference, String> {
    let own = |reference: &Reference| {
        let key = reference.names().join("_");
        let unnumbered = key.trim_end_matches(|letter: char| letter.is_ascii_digit());
        if schemas.contains_key(&Reference::definition(unnumbered)) { unnumbered.to_upper_camel_case() } else { key.to_upper_camel_case() }
    };
    let (definitions, roots): (Vec<_>, Vec<_>) = schemas.iter().partition(|(reference, _)| reference.is_definition());
    let stated = definitions.iter().map(|(reference, _)| own(reference)).collect_vec();
    let fixed = iter::zip(&stated, &definitions).flat_map(|(name, (_, schema))| parts(name, schema)).chain(reserved.iter().map(|&word| word.to_owned())).collect_vec();
    let shared = iter::chain(&stated, &fixed).duplicates().collect::<BTreeSet<_>>();
    let mut taken = stated.iter().filter(|name| !shared.contains(name)).chain(&fixed).cloned().collect::<BTreeSet<_>>();

    let operations = roots.into_iter().map(|(root, schema)| {
        let place = name(root);
        let operation = place.strip_suffix("Output").or_else(|| place.strip_suffix("Input")).unwrap_or(&place).to_owned();
        (schema, vec![operation])
    });
    let families = definitions.iter().filter_map(|&(_, schema)| Some((schema, vec![family(schema)?.to_owned()])));
    let mut open = operations.chain(families).collect::<VecDeque<_>>();
    let mut names = BTreeMap::new();
    while let Some((schema, owners)) = open.pop_front() {
        for reference in schema.references() {
            let Some(used) = schemas.get(reference).filter(|_| !names.contains_key(reference)) else { continue };
            let own = own(reference);
            let mut placed = owners.iter().map(|owner| format!("{}{own}", owner.strip_suffix(own.as_str()).unwrap_or(owner)));
            let name = if shared.contains(&own) { placed.find(|name| !taken.contains(name)).unwrap_or_else(|| own.clone()) } else { own.clone() };
            taken.extend(iter::chain([name.clone()], parts(&name, used)));
            names.insert(reference.clone(), name.clone());
            open.push_back((used, [own, name].into_iter().chain(owners.iter().cloned()).unique().collect()));
        }
    }
    names
}

fn parts(name: &str, schema: &Subschema) -> Vec<String> { inline(schema).into_iter().map(|word| format!("{name}{}", word.to_upper_camel_case())).collect() }

fn inline(schema: &Subschema) -> Vec<&str> {
    match &schema.form {
        Form::Object(Object { properties, .. }) => properties.iter().filter(|(_, part)| is_named_by_place(part)).map(|(key, _)| key.as_str()).collect(),
        Form::AnyOf { members, .. } => members.iter().flat_map(labels).collect(),
        Form::AllOf(parts) => parts.iter().flat_map(inline).collect(),
        _ => Vec::new(),
    }
}

fn is_named_by_place(part: &Subschema) -> bool {
    match &part.form {
        Form::Object(_) | Form::Constants(_) | Form::AllOf(_) => true,
        Form::AnyOf { members, .. } => members.iter().filter(|member| member.form != Form::Scalar(Scalar::Null)).exactly_one().map_or(true, is_named_by_place),
        _ => false,
    }
}

fn labels(case: &Subschema) -> Vec<&str> {
    let words: Vec<&str> = match &case.form {
        Form::Object(Object { properties, .. }) => {
            let words = properties.values().filter_map(|part| if let Form::Constants(values) = &part.form { values.iter().exactly_one().ok()?.as_str() } else { None }).collect_vec();
            let keys = if words.is_empty() { properties.keys().map(String::as_str).exactly_one().ok() } else { None };
            words.into_iter().chain(keys).collect()
        }
        Form::AllOf(parts) => parts.iter().flat_map(labels).collect(),
        _ => Vec::new(),
    };
    words.into_iter().chain(case.title.as_deref()).collect()
}
