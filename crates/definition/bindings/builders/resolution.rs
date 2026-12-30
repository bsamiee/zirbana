use core::iter;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use serde::de::value::{Error, StrDeserializer};
use serde::{Deserialize, Serialize};
use zirbana::resource::connection::Encoding;
use zirbana::schema::{Annotation, Outputs};

use crate::annotations::{Annotations, Candidate, Child, Link, Place, Recorded, function_name};
use crate::declarations::{Declaration, Form, Type, split_qualified};
use crate::lowering::{Contract, Lowering, Source};
use crate::schema::{DeclarationError, Definitions, Node, Shape, suffixed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Builder<'schema> {
    pub(super) module: Option<&'schema str>,
    pub(super) name: String,
    pub(super) handle: String,
    pub(super) kind: String,
    pub(super) source: &'schema str,
    pub(super) tag: Option<&'schema str>,
    pub(super) description: Option<&'schema str>,
    pub(super) arguments: Vec<Parameter<'schema>>,
    pub(super) options: Vec<Parameter<'schema>>,
    pub(super) constants: Vec<&'schema str>,
    pub(super) parts: Vec<Part<'schema>>,
    pub(super) shared: Option<(&'schema str, &'schema str)>,
    pub(super) outputs: Option<Outputs>,
    pub(super) is_expression: bool,
}

impl<'schema> Builder<'schema> {
    pub(super) fn recorded(own: &Recorded<'schema>) -> impl Iterator<Item = Self> {
        own.kinds.iter().map(move |(kind, outputs)| {
            let address = Parameter { key: "address", argument: "address", description: None, required: true, accepted: Type(Form::Text), conversion: Some(Conversion::Address(None)), rows: None };
            Self {
                module: Some(own.module),
                name: function_name(kind),
                handle: own.handle(kind),
                kind: own.module.to_owned(),
                source: own.definition,
                tag: None,
                description: own.description,
                arguments: vec![address],
                options: Vec::new(),
                constants: Vec::new(),
                parts: Vec::new(),
                shared: None,
                outputs: Some(outputs.clone()),
                is_expression: false,
            }
        })
    }

    pub(super) fn parameters(&self) -> impl Iterator<Item = &Parameter<'schema>> { iter::chain(&self.arguments, &self.options) }

    pub(super) fn fields(&self) -> impl Iterator<Item = &'schema str> {
        self.parameters().map(|parameter| parameter.key).chain(self.constants.iter().copied()).chain(self.parts.iter().map(|part| part.field))
    }

    pub(super) fn qualified(&self, name: &str) -> String { self.module.into_iter().chain([name]).join(".") }

    pub(super) fn identity(&self) -> Option<(&'schema str, Option<&'schema str>)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Address(kind)) = parameter.conversion { Some((parameter.key, kind)) } else { None })
    }

    pub(super) fn is_recorded(&self) -> bool { matches!(self.identity(), Some((_, None))) }

    pub(super) fn child(&self) -> Option<(&Child<'schema>, Option<&Outputs>)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Children { child, outputs }) = &parameter.conversion { Some((child, outputs.as_ref())) } else { None })
    }

    pub(super) fn leading(&self) -> Option<&Parameter<'schema>> { self.arguments.last().filter(|argument| !argument.required && argument.accepted == Type(Form::Text)) }

    pub(super) fn contents(&self) -> impl Iterator<Item = &Parameter<'schema>> {
        self.arguments.iter().filter(move |argument| self.is_expression && matches!(argument.accepted.0, Form::Expression { .. } | Form::Tree(_)))
    }

    pub(super) fn encoding(&self) -> Option<Encoding> { Encoding::deserialize(StrDeserializer::<Error>::new(self.tag?)).ok() }

    pub(super) fn is_private(&self) -> bool { self.is_expression && self.contents().next().is_none() && self.encoding().is_some_and(|encoding| !encoding.is_public()) }

    pub(super) fn rows(&self) -> impl Iterator<Item = (&Parameter<'schema>, Rows<'schema>)> { self.parameters().filter_map(|parameter| Some((parameter, parameter.rows?))) }
}

#[derive(Debug)]
pub(super) struct Parameter<'schema> {
    pub(super) key: &'schema str,
    pub(super) argument: &'schema str,
    pub(super) description: Option<&'schema str>,
    pub(super) required: bool,
    pub(super) accepted: Type,
    pub(super) conversion: Option<Conversion<'schema>>,
    pub(super) rows: Option<Rows<'schema>>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Rows<'schema> {
    pub(super) word: &'schema str,
    pub(super) definition: Option<&'schema str>,
}

#[derive(Debug)]
pub(super) struct Part<'schema> {
    pub(super) field: &'schema str,
    pub(super) kind: String,
    pub(super) handle: String,
    pub(super) is_single: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Conversion<'schema> {
    Address(Option<&'schema str>),
    Children {
        #[serde(flatten)]
        child: Child<'schema>,
        #[serde(skip_serializing_if = "Option::is_none")]
        outputs: Option<Outputs>,
    },
    Copied {
        tag: &'schema str,
        dropped: Vec<&'schema str>,
    },
    Linked {
        tag: &'schema str,
        shape: &'schema str,
        child: Child<'schema>,
    },
    Recorded {
        tag: &'schema str,
        kind: &'schema str,
    },
    Sole(Child<'schema>),
    Tree(&'schema str),
}

// --- [RESOLUTION]

pub(super) struct Resolution<'node, 'schema> {
    definitions: &'node Definitions<'schema>,
    annotations: &'node Annotations<'schema>,
    lowering: Lowering<'schema>,
}

impl<'node, 'schema> Resolution<'node, 'schema> {
    pub(super) fn new(definitions: &'node Definitions<'schema>, annotations: &'node Annotations<'schema>) -> Self {
        let recorded = annotations.recorded.iter().flat_map(|own| own.kinds.keys().map(move |kind| own.handle(kind)));
        let handles = annotations.candidates.values().map(|candidate| candidate.handle.clone()).chain(recorded);
        Self { definitions, annotations, lowering: Lowering::new(definitions.0.keys().map(|&name| name.to_owned()).chain(handles), []) }
    }

    pub(super) fn finish(self) -> BTreeMap<String, Declaration<'schema>> { self.lowering.finish() }

    pub(super) fn builder(&mut self, place: Place<'schema>, candidate: &Candidate<'schema>) -> Result<Builder<'schema>, DeclarationError> {
        let Candidate { definition, tag, description, handle, fields, positional, .. } = candidate;
        let (source, annotations) = (candidate.source(), self.annotations);
        let arguments = positional.iter().map(|&key| {
            let node =
                fields.iter().find_map(|(name, node)| (*name == key).then_some(node)).ok_or_else(|| DeclarationError::new(source, format!("takes `{key}` by position and has no such field")))?;
            Ok(self.parameter(candidate, key, node))
        });
        let arguments = arguments.collect::<Result<Vec<_>, _>>()?;
        let declared = fields.iter().filter_map(|(_, field)| self.part(field)).counts_by(|(target, _)| target);
        let (parts, named): (Vec<_>, Vec<_>) = fields.iter().filter(|(key, _)| !positional.contains(key)).partition_map(|(field, node)| match self.part(node) {
            Some((target, is_single))
                if declared.get(target) == Some(&1)
                    && let Some(handle) = annotations.handle(target, None) =>
                Either::Left(Part { field, kind: function_name(target), handle: handle.to_owned(), is_single }),
            _ => Either::Right((*field, node)),
        });
        let (constants, options): (Vec<_>, Vec<_>) = named.into_iter().partition(|(_, node)| node.annotation == Some(Annotation::Version));
        let name = function_name(source);
        let kind = place.variant.map_or_else(|| name.clone(), |_| (*definition).to_owned());
        Ok(Builder {
            module: split_qualified(source).0,
            name,
            handle: handle.clone(),
            kind,
            source,
            tag: *tag,
            description: *description,
            arguments,
            options: options.into_iter().map(|(key, node)| self.parameter(candidate, key, node)).collect(),
            constants: constants.into_iter().map(|(key, _)| key).collect(),
            parts,
            shared: candidate.shared(),
            outputs: tag.or_else(|| candidate.identity().map(|(_, kind)| kind)).and_then(|producer| annotations.outputs(producer)).cloned(),
            is_expression: self.is_expression(definition),
        })
    }

    fn parameter(&mut self, candidate: &Candidate<'schema>, key: &'schema str, node: &Node<'schema>) -> Parameter<'schema> {
        let source = Source { contract: Contract::Definition(self.annotations), definitions: self.definitions };
        let rows = match (&node.annotation, &node.shape) {
            (&Some(Annotation::Rows(word)), Shape::Map(row)) => Some(Rows { word, definition: row.shape.reference().filter(|name| !self.is_expression(name)) }),
            _ => None,
        };
        Parameter {
            key,
            argument: if let Some(Annotation::Kind { part, .. }) = node.annotation { part } else { key },
            description: node.description,
            required: node.required,
            accepted: self.lowering.lower(source, node, &suffixed(&candidate.record, [key])),
            conversion: self.conversion(node),
            rows,
        }
    }

    fn conversion(&self, node: &Node<'schema>) -> Option<Conversion<'schema>> {
        match (&node.annotation, &node.shape) {
            (_, Shape::List { .. }) => None,
            (Some(Annotation::Reference(kinds)), _) => self.annotations.child(kinds).map(Conversion::Sole),
            (&Some(Annotation::Kind { word, .. }), _) => Some(Conversion::Address(Some(word))),
            (&Some(Annotation::Children { kind, .. }), _) => self.annotations.child(&[kind]).map(|child| Conversion::Children { child, outputs: self.annotations.outputs(kind).cloned() }),
            (&Some(Annotation::Copied(tag)), _) => {
                let kept = self.definitions.resolve(node).shape.fields();
                let dropped = self.annotations.tagged(tag)?.fields.iter().map(|(field, _)| *field).filter(|field| kept.is_some_and(|kept| !kept.contains_key(field))).collect();
                Some(Conversion::Copied { tag, dropped })
            }
            (_, Shape::Map(item)) => {
                let linked = self.annotations.link(self.definitions, item).map(|Link { tag, shape, child }| Conversion::Linked { tag, shape, child });
                linked.or_else(|| self.annotations.recording(self.definitions, item).map(|(tag, kind)| Conversion::Recorded { tag, kind }))
            }
            (_, &Shape::Reference(name)) => self.definitions.get(name).filter(|(_, target)| target.annotation == Some(Annotation::Tree)).map(|_| Conversion::Tree(name)),
            (_, Shape::Union { cases, .. }) => cases.iter().filter_map(|case| self.conversion(case)).find(|conversion| matches!(conversion, Conversion::Sole(_))),
            _ => None,
        }
    }

    fn part(&self, node: &Node<'schema>) -> Option<(&'schema str, bool)> {
        let (item, is_single) = if let Shape::List { item, .. } = &node.shape { (&**item, false) } else { (node, true) };
        item.shape.reference().filter(|name| self.annotations.handle(name, None).is_some()).map(|name| (name, is_single))
    }

    fn is_expression(&self, definition: &str) -> bool { self.definitions.get(definition).is_some_and(|(_, node)| matches!(node.annotation, Some(Annotation::Outputs(_)))) }
}
