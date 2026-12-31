use core::iter;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use serde::de::value::{Error, StrDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::resource::connection::Encoding;
use zirbana::resource::message::{Form, Reference, Scalar, Subschema};
use zirbana::schema::{Annotation, GROUP, Outputs};

use crate::builders::annotations::{Annotations, Candidate, Child, Definitions, Link, Place, Property, Recorded, annotation, fields, function_name, members, row};
use crate::builders::declarations::{Catalog, split_qualified};
use crate::builders::lowering::Lowering;
use crate::errors::DeclarationError;
use crate::types::{Shape, Type};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Builder {
    pub(super) module: Option<String>,
    pub(super) name: String,
    pub(super) handle: String,
    pub(super) kind: String,
    pub(super) source: String,
    pub(super) tag: Option<String>,
    pub(super) description: Option<String>,
    pub(super) arguments: Vec<Parameter>,
    pub(super) options: Vec<Parameter>,
    pub(super) constants: Vec<String>,
    pub(super) parts: Vec<Part>,
    pub(super) shared: Option<(String, String)>,
    pub(super) outputs: Option<Outputs>,
    pub(super) is_expression: bool,
}

impl Builder {
    pub(super) fn recorded(own: &Recorded<'_>) -> impl Iterator<Item = Self> {
        own.kinds.iter().map(move |(kind, outputs)| Self {
            module: Some(own.module.to_owned()),
            name: function_name(kind),
            handle: own.handle(kind),
            kind: own.module.to_owned(),
            source: own.definition.to_owned(),
            tag: None,
            description: own.description.map(str::to_owned),
            arguments: vec![Parameter {
                key: "address".to_owned(),
                argument: "address".to_owned(),
                description: None,
                group: None,
                is_required: true,
                is_expression: false,
                accepted: Type(Shape::Scalar(Scalar::String)),
                conversion: Some(Conversion::Address(None)),
                rows: None,
            }],
            options: Vec::new(),
            constants: Vec::new(),
            parts: Vec::new(),
            shared: None,
            outputs: Some(outputs.clone()),
            is_expression: false,
        })
    }

    pub(super) fn parameters(&self) -> impl Iterator<Item = &Parameter> { iter::chain(&self.arguments, &self.options) }

    pub(super) fn fields(&self) -> impl Iterator<Item = &str> {
        self.parameters().map(|parameter| parameter.key.as_str()).chain(self.constants.iter().map(String::as_str)).chain(self.parts.iter().map(|part| part.field.as_str()))
    }

    pub(super) fn qualified(&self, name: &str) -> String { self.module.as_deref().into_iter().chain([name]).join(".") }

    pub(super) fn identity(&self) -> Option<(&Parameter, Option<&str>)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Address(kind)) = &parameter.conversion { Some((parameter, kind.as_deref())) } else { None })
    }

    pub(super) fn is_recorded(&self) -> bool { matches!(self.identity(), Some((_, None))) }

    pub(super) fn child(&self) -> Option<(&Child, Option<&Outputs>)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Children { child, outputs }) = &parameter.conversion { Some((child, outputs.as_ref())) } else { None })
    }

    pub(super) fn naming(&self) -> Option<&Parameter> { self.arguments.last().filter(|argument| !argument.is_required && argument.accepted.0 == Shape::Scalar(Scalar::String)) }

    pub(super) fn contents(&self) -> impl Iterator<Item = &Parameter> { self.arguments.iter().filter(|argument| self.is_expression && (argument.is_expression || argument.is_tree())) }

    pub(super) fn encoding(&self) -> Option<Encoding> { Encoding::deserialize(StrDeserializer::<Error>::new(self.tag.as_deref()?)).ok() }

    pub(super) fn is_private(&self) -> bool { self.is_expression && self.contents().next().is_none() && self.encoding().is_some_and(|encoding| !encoding.is_public()) }

    pub(super) fn rows(&self) -> impl Iterator<Item = (&Parameter, &Rows)> { self.parameters().filter_map(|parameter| Some((parameter, parameter.rows.as_ref()?))) }
}

#[derive(Debug)]
pub(super) struct Parameter {
    pub(super) key: String,
    pub(super) argument: String,
    pub(super) description: Option<String>,
    pub(super) group: Option<String>,
    pub(super) is_required: bool,
    pub(super) is_expression: bool,
    pub(super) accepted: Type,
    pub(super) conversion: Option<Conversion>,
    pub(super) rows: Option<Rows>,
}

impl Parameter {
    pub(super) const fn is_tree(&self) -> bool { matches!(self.conversion, Some(Conversion::Tree(_))) }
}

#[derive(Debug)]
pub(super) struct Rows {
    pub(super) word: String,
    pub(super) definition: Option<String>,
}

impl Rows {
    pub(super) fn description(&self) -> String { format!("Select a {} by its declaration, to read its outputs elsewhere.", self.word) }
}

#[derive(Debug)]
pub(super) struct Part {
    pub(super) field: String,
    pub(super) kind: String,
    pub(super) handle: String,
    pub(super) is_single: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Conversion {
    Address(Option<String>),
    Children {
        #[serde(flatten)]
        child: Child,
        #[serde(skip_serializing_if = "Option::is_none")]
        outputs: Option<Outputs>,
    },
    Copied {
        tag: String,
        dropped: Vec<String>,
    },
    Linked {
        tag: String,
        shape: String,
        child: Child,
    },
    Recorded {
        tag: String,
        kind: String,
    },
    Sole(Child),
    Tree(String),
}

// --- [RESOLUTION]

pub(super) struct Resolution<'schema> {
    definitions: &'schema Definitions,
    annotations: &'schema Annotations<'schema>,
    accepted: BTreeMap<Reference, Type>,
    pub(super) catalog: Catalog,
}

impl<'schema> Resolution<'schema> {
    pub(super) fn new(definitions: &'schema Definitions, annotations: &'schema Annotations<'schema>) -> Self {
        let (accepted, catalog) = Lowering::lower(definitions, annotations);
        Self { definitions, annotations, accepted, catalog }
    }

    pub(super) fn builder(&self, place: Place<'schema>, candidate: &Candidate<'schema>) -> Result<Builder, DeclarationError> {
        let Candidate { definition, tag, description, handle, properties, positional, .. } = candidate;
        let (source, annotations) = (candidate.source(), self.annotations);
        let arguments = positional.iter().map(|&key| {
            let property = properties.iter().find(|property| property.key == key);
            property.map(|property| self.parameter(candidate, property)).ok_or_else(|| DeclarationError::new(source, format!("takes `{key}` by position and has no such field")))
        });
        let arguments = arguments.collect::<Result<Vec<_>, _>>()?;
        let declared = properties.iter().filter_map(|property| self.part(property.schema)).counts_by(|(target, _)| target);
        let named = properties.iter().filter(|property| !positional.contains(&property.key));
        let (parts, named): (Vec<_>, Vec<_>) = named.partition_map(|property| match self.part(property.schema) {
            Some((target, is_single))
                if declared.get(target) == Some(&1)
                    && let Some(handle) = annotations.handle(target, None) =>
                Either::Left(Part { field: property.key.to_owned(), kind: function_name(target), handle: handle.to_owned(), is_single }),
            _ => Either::Right(property),
        });
        let (constants, options): (Vec<_>, Vec<_>) = named.into_iter().partition(|property| annotation(property.schema) == Some(Annotation::Version));
        let name = function_name(source);
        let kind = place.variant.map_or_else(|| name.clone(), |_| (*definition).to_owned());
        Ok(Builder {
            module: split_qualified(source).0.map(str::to_owned),
            name,
            handle: handle.clone(),
            kind,
            source: source.to_owned(),
            tag: tag.map(str::to_owned),
            description: description.map(str::to_owned),
            arguments,
            options: options.into_iter().map(|property| self.parameter(candidate, property)).collect(),
            constants: constants.into_iter().map(|property| property.key.to_owned()).collect(),
            parts,
            shared: candidate.shared().map(|(key, kind)| (key.to_owned(), kind.to_owned())),
            outputs: tag.or_else(|| candidate.identity()).and_then(|producer| annotations.outputs.get(producer)).cloned(),
            is_expression: self.is_expression(definition),
        })
    }

    fn parameter(&self, candidate: &Candidate<'schema>, &Property { key, schema, is_required }: &Property<'schema>) -> Parameter {
        let stated = annotation(schema);
        let definition = |schema: &Subschema| self.definitions.get(schema.reference()?).map(|(name, _)| name);
        let rows = if let Some(Annotation::Rows(word)) = stated {
            let definition = row(schema).and_then(definition);
            Some(Rows { word: word.to_owned(), definition: definition.filter(|name| !self.is_expression(name)).map(str::to_owned) })
        } else {
            None
        };
        Parameter {
            key: key.to_owned(),
            argument: if let Some(Annotation::Kind { part, .. }) = stated { part } else { key }.to_owned(),
            description: schema.description.clone(),
            group: schema.extensions.get(GROUP).and_then(Value::as_str).map(str::to_owned),
            is_required,
            is_expression: definition(schema).is_some_and(|name| self.is_expression(name)),
            accepted: self.accepted.get(&candidate.place(key)).cloned().unwrap_or(Type(Shape::Any)),
            conversion: self.conversion(schema),
            rows,
        }
    }

    fn conversion(&self, schema: &Subschema) -> Option<Conversion> {
        let (definitions, annotations) = (self.definitions, self.annotations);
        match (annotation(schema), &schema.form) {
            (_, Form::Array { .. }) => None,
            (Some(Annotation::Reference(kinds)), _) => annotations.child(&kinds).cloned().map(Conversion::Sole),
            (Some(Annotation::Kind { word, .. }), _) => Some(Conversion::Address(Some(word.to_owned()))),
            (Some(Annotation::Children { kind, .. }), _) => annotations.child(&[kind]).cloned().map(|child| Conversion::Children { child, outputs: annotations.outputs.get(kind).cloned() }),
            (Some(Annotation::Copied(tag)), _) => {
                let kept = fields(definitions.resolve(schema))?;
                let copied = annotations.tagged(tag)?.properties.iter().map(|property| property.key);
                Some(Conversion::Copied { tag: tag.to_owned(), dropped: copied.filter(|key| !kept.properties.contains_key(*key)).map(str::to_owned).collect() })
            }
            (_, Form::Reference(reference)) => {
                let (name, target) = definitions.get(reference)?;
                (annotation(target) == Some(Annotation::Tree)).then(|| Conversion::Tree(name.to_owned()))
            }
            (_, Form::AnyOf { .. }) => members(schema).iter().filter_map(|case| self.conversion(case)).find(|conversion| matches!(conversion, Conversion::Sole(_))),
            _ => {
                let item = row(schema)?;
                let linked = annotations.link(definitions, item).map(|Link { tag, shape, child }| Conversion::Linked { tag: tag.to_owned(), shape: shape.to_owned(), child: child.clone() });
                linked.or_else(|| annotations.recording(definitions, item).map(|(tag, kind)| Conversion::Recorded { tag: tag.to_owned(), kind: kind.to_owned() }))
            }
        }
    }

    fn part(&self, schema: &'schema Subschema) -> Option<(&'schema str, bool)> {
        let (item, is_single) = if let Form::Array { items, .. } = &schema.form { (&**items, false) } else { (schema, true) };
        let (name, _) = self.definitions.get(item.reference()?)?;
        self.annotations.handle(name, None).map(|_| (name, is_single))
    }

    fn is_expression(&self, definition: &str) -> bool { self.definitions.0.get(definition).is_some_and(|schema| matches!(annotation(schema), Some(Annotation::Outputs(_)))) }
}
