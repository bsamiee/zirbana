use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::{Itertools, iproduct};
use serde::de::value::{Error, StrDeserializer};
use serde::{Deserialize, Serialize};
use zirbana::resource::connection::Encoding;
use zirbana::resource::message::{Form, Object, Reference, Scalar, Subschema};
use zirbana::schema::{Annotation, EXTENSION, GROUP, Outputs};

use crate::builders::declarations::split_qualified;
use crate::errors::DeclarationError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Definitions(pub(super) BTreeMap<String, Subschema>);

impl Definitions {
    pub(super) fn get(&self, reference: &Reference) -> Option<(&str, &Subschema)> { self.0.get_key_value(&reference.names().last()?).map(|(name, schema)| (name.as_str(), schema)) }

    fn target(&self, schema: &Subschema) -> Option<(&str, &Subschema)> { self.get(schema.reference()?) }
    fn resolve<'schema>(&'schema self, schema: &'schema Subschema) -> &'schema Subschema { self.target(schema).map_or(schema, |(_, target)| target) }
    fn is_expression(&self, name: &str) -> bool { matches!(self.0.get(name).and_then(annotation), Some(Annotation::Outputs(_))) }

    fn part(&self, schema: &Subschema) -> Option<&str> {
        let item = if let Form::Array { items, .. } = &schema.form { &**items } else { schema };
        self.target(item).filter(|(_, target)| matches!(annotation(target), Some(Annotation::Builder(_)))).map(|(name, _)| name)
    }
}

#[derive(Debug)]
pub(super) struct Builder {
    pub(super) definition: String,
    pub(super) variant: Option<usize>,
    pub(super) source: String,
    pub(super) tag: Option<String> = None,
    pub(super) case: String,
    pub(super) handle: String,
    pub(super) description: Option<String>,
    pub(super) outputs: Option<Outputs>,
    pub(super) is_expression: bool = false,
    pub(super) arguments: Vec<Parameter>,
    pub(super) options: Vec<Parameter> = Vec::new(),
    pub(super) constants: Vec<Parameter> = Vec::new(),
    pub(super) parts: Vec<Parameter> = Vec::new(),
}

impl Builder {
    fn new(definitions: &Definitions, outputs: &BTreeMap<String, Outputs>, definition: &str, variant: Option<usize>, schema: &Subschema, positional: &[&str]) -> Result<Self, DeclarationError> {
        let whole = fields(schema).ok_or_else(|| DeclarationError::new(definition, "has a builder and no fields"))?;
        let label = variant.map_or_else(|| definition.to_owned(), |_| [definition, &label(whole, schema.title.as_deref())].concat());
        let sole = whole.properties.iter().exactly_one().ok().filter(|_| variant.is_some());
        let tagged = sole.and_then(|(tag, payload)| {
            let record = definitions.target(payload).map_or_else(|| format!("{label}Fields"), |(name, _)| name.to_owned());
            let target = definitions.resolve(payload);
            Some((Some(tag), record, target.description.as_ref(), fields(target)?))
        });
        let (tag, record, description, object) = tagged.unwrap_or_else(|| (None, label.clone(), None, whole));
        let source = tag.map_or(definition, String::as_str);
        let unknown = positional.iter().find(|key| !object.properties.contains_key(**key));
        unknown.map_or(Ok(()), |key| Err(DeclarationError::new(source, format!("takes `{key}` by position and has no such field"))))?;

        let keys = iter::chain(&object.required, object.properties.keys()).unique().filter_map(|key| object.properties.get_key_value(key));
        let parameters = keys.map(|(key, property)| {
            let identity = Some(definitions.resolve(property)).filter(|target| key == "id" && matches!(annotation(target), Some(Annotation::Kind { .. })));
            let place = Reference::new([record.as_str(), key.to_upper_camel_case().as_str()]);
            Parameter { key: key.clone(), place, schema: identity.unwrap_or(property).clone(), is_required: object.required.contains(key) }
        });
        let parameters = parameters.collect_vec();
        let producer = parameters.iter().find_map(|parameter| if let Some(Annotation::Kind { word, .. }) = parameter.role() { Some(word) } else { None });
        let outputs = tag.map(String::as_str).or(producer).and_then(|producer| outputs.get(producer)).cloned();
        let uses = parameters.iter().filter_map(|parameter| definitions.part(&parameter.schema)).counts();

        let position = |parameter: &Parameter| positional.iter().position(|key| *key == parameter.key);
        let (arguments, named): (Vec<_>, Vec<_>) = parameters.into_iter().partition(|parameter| position(parameter).is_some());
        let (constants, named): (Vec<_>, Vec<_>) = named.into_iter().partition(|parameter| parameter.role() == Some(Annotation::Version));
        let (parts, options) = named.into_iter().partition(|parameter| definitions.part(&parameter.schema).is_some_and(|name| uses.get(name) == Some(&1)));
        let handle = handle_name(definitions, source, variant.map(|_| label.as_str()));
        Ok(Self {
            definition: definition.to_owned(),
            variant,
            source: source.to_owned(),
            tag: tag.cloned(),
            case: handle.clone(),
            handle,
            description: schema.description.as_ref().or(description).cloned(),
            outputs,
            is_expression: definitions.is_expression(definition),
            arguments: arguments.into_iter().sorted_by_key(position).collect(),
            options,
            constants,
            parts,
        })
    }

    fn recorded(definition: &str, schema: &Subschema) -> Vec<Self> {
        let Some(Annotation::Recorded { module, kinds, .. }) = annotation(schema) else { return Vec::new() };
        let builders = iter::zip(0.., kinds).map(|(index, (kind, outputs))| {
            let handle = recorded_name(module, &kind);
            let place = Reference::new([handle.as_str(), "Address"]);
            Self {
                definition: definition.to_owned(),
                variant: Some(index),
                source: format!("{module}.{kind}"),
                case: handle.clone(),
                handle,
                description: schema.description.clone(),
                outputs: Some(outputs),
                arguments: vec![Parameter { key: "id".to_owned(), place, schema: Subschema { description: None, ..schema.clone() }, is_required: true }],
                ..
            }
        });
        builders.collect()
    }

    pub(super) fn module(&self) -> Option<&str> { split_qualified(&self.source).0 }
    pub(super) fn name(&self) -> String { function_name(&self.source) }
    pub(super) fn kind(&self) -> String { self.variant.map_or_else(|| self.name(), |_| self.definition.clone()) }
    pub(super) fn qualified(&self, name: &str) -> String { self.module().into_iter().chain([name]).join(".") }
    pub(super) fn parameters(&self) -> impl Iterator<Item = &Parameter> { iter::chain(&self.arguments, &self.options) }
    pub(super) fn fields(&self) -> impl Iterator<Item = &Parameter> { self.parameters().chain(&self.constants).chain(&self.parts) }
    pub(super) fn encoding(&self) -> Option<Encoding> { Encoding::deserialize(StrDeserializer::<Error>::new(self.tag.as_deref().filter(|_| self.is_expression)?)).ok() }
    pub(super) fn is_private(&self) -> bool { self.encoding().is_some_and(|encoding| !encoding.is_public()) }
    pub(super) fn is_recorded(&self) -> bool { matches!(self.identity().and_then(Parameter::role), Some(Annotation::Recorded { .. })) }
    pub(super) fn identity(&self) -> Option<&Parameter> { self.arguments.iter().find(|argument| argument.key == "id") }

    pub(super) fn naming(&self) -> Option<&Parameter> {
        self.arguments.last().filter(|argument| !argument.is_required && argument.role().is_none() && argument.schema.form == Form::Scalar(Scalar::String))
    }

    fn address_kind(&self) -> Option<&str> {
        match self.identity().and_then(Parameter::role) {
            Some(Annotation::Kind { word, .. }) if self.tag.is_none() => Some(word),
            Some(_) | None => self.naming().and(self.outputs.as_ref()).map(|outputs| outputs.segment.as_str()),
        }
    }

    pub(super) fn forms(&self) -> Vec<(&[Parameter], Option<bool>)> {
        match (self.naming(), self.arguments.as_slice()) {
            (Some(_), named @ [unnamed @ .., _]) => vec![(named, Some(true)), (unnamed, Some(false))],
            (_, arguments) => vec![(arguments, None)],
        }
    }
}

#[derive(Debug)]
pub(super) struct Parameter {
    pub(super) key: String,
    pub(super) place: Reference,
    pub(super) schema: Subschema,
    pub(super) is_required: bool,
}

impl Parameter {
    pub(super) fn role(&self) -> Option<Annotation<'_>> { annotation(&self.schema) }

    pub(super) fn name(&self) -> &str {
        match self.role() {
            Some(Annotation::Kind { part, .. }) => part,
            Some(Annotation::Recorded { .. }) => "address",
            Some(_) | None => &self.key,
        }
    }

    pub(super) const fn is_list(&self) -> bool { matches!(self.schema.form, Form::Array { .. }) }
    pub(super) fn description(&self) -> Option<&str> { self.schema.description.as_deref() }
    pub(super) fn group(&self) -> Option<&str> { self.schema.extensions.get(GROUP)?.as_str() }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct Child<'schema> {
    #[serde(skip)]
    pub(super) parent: &'schema Builder,
    pub(super) field: &'schema str,
    pub(super) kind: &'schema str,
    pub(super) implied: &'schema str,
    #[serde(rename = "row")]
    pub(super) definition: &'schema str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) outputs: Option<&'schema Outputs>,
}

impl Child<'_> {
    pub(super) fn handle(&self) -> String { format!("{}Handle", self.definition) }
    pub(super) fn description(&self, builder: &str) -> String { format!("One of the {} of `{builder}()`, for builders that take one.", self.field) }
    pub(super) fn listing(&self) -> String { format!("The {} by name. Without any stated, the only one is `{}`.", self.field, self.implied) }
}

#[derive(Debug)]
pub(super) struct Rows<'schema> {
    pub(super) parameter: &'schema Parameter,
    pub(super) word: &'schema str,
    pub(super) definition: Option<&'schema str>,
}

impl Rows<'_> {
    pub(super) fn description(&self) -> String { format!("Select a {} by its declaration, to read its outputs elsewhere.", self.word) }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Conversion<'schema> {
    Address(&'schema str),
    Copied { tag: &'schema str, dropped: Vec<&'schema str> },
    Linked(&'schema str),
    Rows,
    Sole,
    Tree,
}

#[derive(Debug)]
pub(super) struct Annotations {
    pub(super) definitions: Definitions,
    pub(super) outputs: BTreeMap<String, Outputs>,
    pub(super) builders: Vec<Builder>,
}

impl Annotations {
    pub(super) fn new(definitions: BTreeMap<String, Subschema>) -> (Self, Vec<DeclarationError>) {
        let definitions = Definitions(definitions);
        let outputs = definitions.0.values().find_map(|schema| if let Some(Annotation::Outputs(producers)) = annotation(schema) { Some(producers) } else { None }).unwrap_or_default();
        let forms = definitions.0.iter().flat_map(|(definition, schema)| {
            let variants = members(schema).iter().enumerate().map(move |(index, case)| (definition, Some(index), case));
            iter::once((definition, None, schema)).chain(variants)
        });
        let declared = forms.filter_map(|(definition, variant, schema)| {
            let Some(Annotation::Builder(positional)) = annotation(schema) else { return None };
            Some(Builder::new(&definitions, &outputs, definition, variant, schema, &positional))
        });
        let (builders, errors): (Vec<_>, Vec<_>) = declared.partition_result();
        let cases = builders.iter().filter(|built| built.variant.is_some() && built.outputs.is_none()).counts_by(|built| built.definition.clone());
        let is_whole = |definition: &str| definitions.0.get(definition).is_some_and(|schema| cases.get(definition) == Some(&members(schema).len()));
        let builders = builders.into_iter().map(|built| if is_whole(&built.definition) { Builder { handle: built.definition.clone(), ..built } } else { built });
        let recorded = definitions.0.iter().flat_map(|(definition, schema)| Builder::recorded(definition, schema));
        let builders = builders.chain(recorded).collect();
        (Self { definitions, outputs, builders }, errors)
    }

    pub(super) fn modules(&self) -> BTreeSet<Option<&str>> { self.definitions.0.keys().map(|name| split_qualified(name).0).chain(self.builders.iter().map(Builder::module)).collect() }

    // --- [BUILDERS]

    pub(super) fn built(&self, handle: &str) -> Option<&Builder> { self.builders.iter().find(|built| built.handle == handle) }
    pub(super) fn tagged(&self, tag: &str) -> Option<&Builder> { self.builders.iter().find(|built| built.tag.as_deref() == Some(tag)) }
    pub(super) fn children(&self) -> impl Iterator<Item = Child<'_>> { self.builders.iter().filter_map(|built| self.child(built)) }

    pub(super) fn handle(&self, definition: &str, variant: Option<usize>) -> Option<&str> {
        self.builders.iter().find(|built| built.definition == definition && (built.variant == variant || built.handle == definition)).map(|built| built.handle.as_str())
    }

    pub(super) fn description<'schema>(&'schema self, built: &'schema Builder) -> Option<&'schema str> {
        let declared = self.definitions.0.get(&built.definition).filter(|_| built.handle == built.definition);
        declared.map_or(&built.description, |schema| &schema.description).as_deref()
    }

    pub(super) fn handles(&self, definition: &str) -> impl Iterator<Item = &str> { self.builders.iter().filter(move |built| built.definition == definition).map(|built| built.handle.as_str()) }

    fn row<'schema>(&'schema self, schema: &'schema Subschema) -> Option<(&'schema str, &'schema Subschema)> { self.definitions.target(row(schema)?) }

    pub(super) fn child<'schema>(&'schema self, parent: &'schema Builder) -> Option<Child<'schema>> {
        parent.parameters().find_map(|parameter| {
            let Some(Annotation::Children { kind, implied }) = parameter.role() else { return None };
            let (definition, _) = self.row(&parameter.schema)?;
            Some(Child { parent, field: &parameter.key, kind, implied, definition, outputs: self.outputs.get(kind) })
        })
    }

    pub(super) fn rows<'schema>(&'schema self, built: &'schema Builder) -> impl Iterator<Item = Rows<'schema>> {
        built.parameters().filter_map(|parameter| {
            let Some(Annotation::Rows(word)) = parameter.role() else { return None };
            let definition = self.row(&parameter.schema).map(|(name, _)| name).filter(|name| !self.definitions.is_expression(name));
            Some(Rows { parameter, word, definition })
        })
    }

    // --- [REFERENCES]

    pub(super) fn cases(&self, kinds: &[&str]) -> Vec<Subschema> {
        let rows = self.builders.iter().flat_map(|built| self.rows(built)).collect_vec();
        let cases = iproduct!(kinds, &self.builders).flat_map(|(kind, built)| {
            let child = self.child(built).filter(|child| child.kind == *kind);
            let is_named = built.address_kind() == Some(*kind) || rows.iter().any(|rows| rows.word == *kind && rows.definition == Some(built.definition.as_str()));
            let title = child.filter(|_| is_sole(kinds, built)).map(|child| split_qualified(child.definition).1.to_owned());
            let own = (is_named || child.is_some()).then(|| Subschema { title, ..handed(&built.handle) });
            own.into_iter().chain(child.map(|child| handed(&child.handle())))
        });
        cases.collect()
    }

    pub(super) fn linked<'schema>(&self, case: &'schema Subschema) -> Option<(&'schema str, Vec<Subschema>)> {
        let (tag, property) = fields(case).filter(|_| annotation(case).is_none())?.properties.first_key_value()?;
        let handles = match annotation(self.definitions.resolve(property)) {
            Some(Annotation::Reference(kinds)) if self.has_sole(&kinds) => self.cases(&kinds),
            Some(Annotation::Recorded { module, bound, .. }) => bound.iter().map(|kind| handed(&recorded_name(module, kind))).collect(),
            Some(_) | None => return None,
        };
        Some((tag.as_str(), handles))
    }

    pub(super) fn link(&self, definition: &str) -> Option<&str> {
        let is_row = self.builders.iter().flat_map(Builder::fields).filter_map(|field| self.row(&field.schema)).any(|(name, _)| name == definition);
        members(self.definitions.0.get(definition).filter(|_| is_row)?).iter().find_map(|case| self.linked(case)).map(|(tag, _)| tag)
    }

    pub(super) fn conversion<'schema>(&'schema self, parameter: &'schema Parameter) -> Option<Conversion<'schema>> {
        let schema = &parameter.schema;
        match (parameter.role(), &schema.form) {
            (Some(Annotation::Kind { word, .. }), _) => Some(Conversion::Address(word)),
            (Some(Annotation::Copied(tag)), _) => {
                let copy = fields(self.definitions.resolve(schema));
                let dropped = self.tagged(tag)?.fields().map(|field| field.key.as_str()).filter(|key| copy.is_some_and(|copy| !copy.properties.contains_key(*key)));
                Some(Conversion::Copied { tag, dropped: dropped.collect() })
            }
            (role, Form::Object(_)) => {
                let linked = self.row(schema).and_then(|(name, _)| self.link(name)).map(Conversion::Linked);
                linked.or_else(|| matches!(role, Some(Annotation::Rows(_))).then_some(Conversion::Rows))
            }
            (None, Form::Reference(_)) => matches!(annotation(self.definitions.resolve(schema)), Some(Annotation::Tree)).then_some(Conversion::Tree),
            _ => self.stands_for_sole(schema).then_some(Conversion::Sole),
        }
    }

    fn has_sole(&self, kinds: &[&str]) -> bool { self.children().any(|child| kinds.contains(&child.kind) && is_sole(kinds, child.parent)) }

    fn stands_for_sole(&self, schema: &Subschema) -> bool {
        match (annotation(schema), &schema.form) {
            (_, Form::Array { .. }) => false,
            (Some(Annotation::Reference(kinds)), _) => self.has_sole(&kinds),
            _ => members(schema).iter().any(|member| self.stands_for_sole(member)),
        }
    }

    // --- [FAULTS]

    pub(super) fn faults(&self) -> Vec<DeclarationError> { self.definitions.0.iter().flat_map(|(at, schema)| self.faults_within(at, schema)).collect() }

    fn faults_within(&self, at: &str, schema: &Subschema) -> Vec<DeclarationError> {
        let (role, object) = (annotation(schema), fields(schema));
        let shape = match &schema.form {
            Form::Never | Form::Scalar(Scalar::Null) => Some("admits no value a builder can write"),
            Form::Constants(values) if !values.iter().all(|value| value.is_string() || value.is_null()) => Some("states a value other than text"),
            Form::Object(own) if object.is_some() && !matches!(own.others.form, Form::Any | Form::Never) => Some("flattens a map. Give it a field of its own"),
            Form::Any | Form::Scalar(_) | Form::Constants(_) | Form::Object(_) | Form::Array { .. } | Form::Tuple(_) | Form::AnyOf { .. } | Form::AllOf(_) | Form::Reference(_) => None,
        };
        let unread = (role.is_none() && schema.extensions.contains_key(EXTENSION)).then(|| format!("states an `{EXTENSION}` that no generator reads"));
        let missing = match role {
            Some(Annotation::Reference(kinds)) => kinds.into_iter().find(|kind| self.cases(&[*kind]).is_empty()).map(str::to_owned),
            Some(Annotation::Children { kind, .. }) => self.cases(&[kind]).is_empty().then(|| kind.to_owned()),
            Some(Annotation::Key(tag) | Annotation::Copied(tag)) => self.tagged(tag).is_none().then(|| tag.to_owned()),
            Some(_) | None => schema.reference().filter(|reference| self.definitions.get(reference).is_none()).and_then(|reference| reference.names().last()),
        };
        let own = shape.map(str::to_owned).into_iter().chain(missing.map(|name| format!("refers to `{name}`, which nothing declares"))).chain(unread);
        let own = own.map(|reason| DeclarationError::new(at, reason));
        let keyed = object.into_iter().flat_map(|object| &object.properties).flat_map(|(key, property)| self.faults_within(&format!("{at}.{key}"), property));
        let parts = match &schema.form {
            Form::Array { items, .. } => vec![&**items],
            Form::Tuple(parts) | Form::AnyOf { members: parts, .. } | Form::AllOf(parts) => parts.iter().filter(|part| part.form != Form::Scalar(Scalar::Null)).collect(),
            Form::Any | Form::Never | Form::Scalar(_) | Form::Constants(_) | Form::Object(_) | Form::Reference(_) => row(schema).into_iter().collect(),
        };
        own.chain(keyed).chain(parts.into_iter().flat_map(|part| self.faults_within(at, part))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCHEMAS]

pub(super) fn annotation(schema: &Subschema) -> Option<Annotation<'_>> { Annotation::deserialize(schema.extensions.get(EXTENSION)?).ok() }
pub(super) fn fields(schema: &Subschema) -> Option<&Object> { if let Form::Object(object) = &schema.form { row(schema).is_none().then_some(object) } else { None } }
pub(super) fn handed(handle: &str) -> Subschema { Form::Reference(Reference::new([handle])).into() }

pub(super) fn row(schema: &Subschema) -> Option<&Subschema> {
    if let Form::Object(Object { properties, others, is_typed: true, .. }) = &schema.form { Some(&**others).filter(|others| properties.is_empty() && others.form != Form::Never) } else { None }
}

fn members(schema: &Subschema) -> &[Subschema] { if let Form::AnyOf { members, .. } = &schema.form { members } else { &[] } }
fn is_sole(kinds: &[&str], parent: &Builder) -> bool { !kinds.contains(&parent.name().as_str()) }

fn label(object: &Object, title: Option<&str>) -> String {
    let constant = object.properties.values().find_map(|property| if let Form::Constants(values) = &property.form { values.iter().exactly_one().ok()?.as_str() } else { None });
    let keys = object.properties.keys().filter(|key| object.properties.len() == 1 || object.required.contains(key)).map(String::as_str);
    title.or(constant).map_or_else(|| keys.map(ToUpperCamelCase::to_upper_camel_case).collect(), ToUpperCamelCase::to_upper_camel_case)
}

// --- [NAMES]

fn function_name(source: &str) -> String { split_qualified(source).1.to_lower_camel_case() }
fn recorded_name(module: &str, kind: &str) -> String { format!("{module}.{}", kind.to_upper_camel_case()) }

fn handle_name(definitions: &Definitions, source: &str, variant: Option<&str>) -> String {
    let qualified = |local: &str| split_qualified(source).0.into_iter().chain([local]).join(".");
    let local = function_name(source).to_upper_camel_case();
    let name = qualified(&local);
    let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
    let is_taken = is_reserved || definitions.0.get(&name).is_some_and(|schema| fields(schema).is_none());
    variant.filter(|_| is_taken).map_or(name, |variant| qualified(split_qualified(variant).1))
}
