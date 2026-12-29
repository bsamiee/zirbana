use core::iter;
use std::collections::{BTreeMap, HashMap};

use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::Serialize;
use zirbana::schema::{Annotation, Outputs};

use super::definitions::{Node, Shape};
use super::{function_name, split_qualified};
use crate::schema::{DeclarationError, suffixed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Type<'schema> {
    Boolean,
    Integer,
    Null,
    Number,
    String,
    Literal(String),
    Identifier(&'schema str),
    Definition(&'schema str),
    Expression { name: &'schema str, admitted: Admitted },
    Handle(String),
    List { item: Box<Self>, non_empty: bool },
    Map(Box<Self>),
    Record(Record<'schema>),
    Tree { name: String, value: Box<Self> },
    Union(Vec<Self>),
}

impl<'schema> Type<'schema> {
    fn admitting(self, admitted: Admitted) -> Self { if let Self::Expression { name, .. } = self { Self::Expression { name, admitted } } else { self } }

    fn union(members: impl IntoIterator<Item = Self>) -> Self { members.into_iter().unique().exactly_one().unwrap_or_else(|members| Self::Union(members.collect())) }

    pub(super) const fn record(&self) -> Option<&Record<'schema>> { if let Self::Record(record) = self { Some(record) } else { None } }

    pub(super) fn children(&self) -> Vec<&Self> {
        match self {
            Self::List { item, .. } | Self::Map(item) | Self::Tree { value: item, .. } => vec![item],
            Self::Record(record) => record.fields.values().map(|property| &property.value).collect(),
            Self::Union(members) => members.iter().collect(),
            Self::Boolean | Self::Integer | Self::Null | Self::Number | Self::String | Self::Literal(_) | Self::Identifier(_) | Self::Definition(_) | Self::Expression { .. } | Self::Handle(_) =>
                Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Admitted {
    Named,
    Public,
    Unnamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Record<'schema> {
    pub(super) name: String,
    pub(super) description: Option<&'schema str>,
    pub(super) fields: BTreeMap<&'schema str, Property<'schema>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Property<'schema> {
    pub(super) description: Option<&'schema str>,
    pub(super) required: bool,
    pub(super) value: Type<'schema>,
}

#[derive(Debug)]
pub(super) struct Definition<'schema> {
    pub(super) description: Option<&'schema str>,
    pub(super) value: Type<'schema>,
    pub(super) is_expression: bool,
}

// --- [BUILDERS]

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
    pub(super) fn parameters(&self) -> impl Iterator<Item = &Parameter<'schema>> { iter::chain(&self.arguments, &self.options) }

    pub(super) fn fields(&self) -> impl Iterator<Item = &'schema str> {
        self.parameters().map(|parameter| parameter.key).chain(self.constants.iter().copied()).chain(self.parts.iter().map(|part| part.field))
    }

    pub(super) fn qualified(&self, name: &str) -> String { self.module.into_iter().chain([name]).join(".") }

    pub(super) fn identity(&self) -> Option<(&'schema str, &'schema str)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Address(kind)) = parameter.conversion { Some((parameter.key, kind)) } else { None })
    }

    pub(super) fn child(&self) -> Option<(&Child<'schema>, Option<&Outputs>)> {
        self.parameters().find_map(|parameter| if let Some(Conversion::Children { child, outputs }) = &parameter.conversion { Some((child, outputs.as_ref())) } else { None })
    }

    pub(super) fn leading(&self) -> Option<&Parameter<'schema>> { self.arguments.last().filter(|argument| !argument.required && argument.accepted == Type::String) }

    pub(super) fn rows(&self) -> impl Iterator<Item = (&Parameter<'schema>, Rows<'schema>)> { self.parameters().filter_map(|parameter| Some((parameter, parameter.rows?))) }
}

#[derive(Debug)]
pub(super) struct Parameter<'schema> {
    pub(super) key: &'schema str,
    pub(super) argument: &'schema str,
    pub(super) description: Option<&'schema str>,
    pub(super) required: bool,
    pub(super) accepted: Type<'schema>,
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
    pub(super) handle: Type<'schema>,
    pub(super) is_single: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Child<'schema> {
    pub(super) kind: &'schema str,
    pub(super) implied: &'schema str,
    pub(super) field: &'schema str,
    #[serde(rename = "row")]
    pub(super) definition: &'schema str,
    pub(super) builder: String,
}

impl Child<'_> {
    pub(super) fn handle(&self) -> String { format!("{}Handle", self.definition) }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Conversion<'schema> {
    Address(&'schema str),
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
    Sole(Child<'schema>),
    Tree(&'schema str),
}

// --- [ANNOTATED_NODES]

struct Binding<'schema> {
    argument: Type<'schema>,
    field: Type<'schema>,
    conversion: Option<Conversion<'schema>>,
}

impl<'schema> From<Type<'schema>> for Binding<'schema> {
    fn from(value: Type<'schema>) -> Self { Self { argument: value.clone(), field: value, conversion: None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place<'schema> {
    definition: &'schema str,
    variant: Option<usize>,
}

#[derive(Debug)]
struct Candidate<'schema> {
    definition: &'schema str,
    tag: Option<&'schema str>,
    description: Option<&'schema str>,
    handle: String,
    record: String,
    fields: BTreeMap<&'schema str, Node<'schema>>,
    positional: Vec<&'schema str>,
}

impl<'schema> Candidate<'schema> {
    fn new(nodes: &Nodes<'schema>, Place { definition, variant }: Place<'schema>, node: &Node<'schema>) -> Result<Self, DeclarationError> {
        let label = variant.map_or_else(|| definition.to_owned(), |_| variant_name(definition, node));
        let tagged = variant.and_then(|_| node.tagged()).and_then(|(tag, payload)| {
            let target = nodes.resolve(payload);
            let record = payload.shape.reference().map_or_else(|| suffixed(&label, ["fields"]), str::to_owned);
            Some((Some(tag), record, target.description, target.shape.fields()?))
        });
        let own = || Some((None, label.clone(), None, node.shape.fields()?));
        let (tag, record, description, fields) = tagged.or_else(own).ok_or_else(|| DeclarationError::new(definition, "has a builder and no fields".to_owned()))?;
        Ok(Self {
            definition,
            tag,
            description: node.description.or(description),
            handle: nodes.handle_name(tag.unwrap_or(definition), variant.map(|_| label.as_str())),
            record,
            fields: fields.iter().map(|(&key, field)| (key, nodes.identified(key, field))).collect(),
            positional: node.positional().unwrap_or_default().to_vec(),
        })
    }

    fn source(&self) -> &'schema str { self.tag.unwrap_or(self.definition) }

    fn identity(&self) -> Option<(&'schema str, &'schema str)> {
        self.fields.iter().find_map(|(&key, field)| if let Some(Annotation::Kind { word, .. }) = field.annotation { Some((key, word)) } else { None })
    }

    fn shared(&self) -> Option<(&'schema str, &'schema str)> {
        self.fields.iter().find_map(|(&key, field)| if let Some(Annotation::Named(kind)) = field.annotation { Some((key, kind)) } else { None })
    }

    fn child(&self) -> Option<Child<'schema>> {
        self.fields.iter().find_map(|(&field, node)| match (&node.annotation, &node.shape) {
            (&Some(Annotation::Children { kind, implied }), Shape::Map(row)) => Some(Child { kind, implied, field, definition: row.shape.reference()?, builder: function_name(self.source()) }),
            _ => None,
        })
    }

    fn rows(&self) -> impl Iterator<Item = (&'schema str, &'schema str)> {
        self.fields.values().filter_map(|node| match (&node.annotation, &node.shape) {
            (&Some(Annotation::Rows(word)), Shape::Map(row)) => Some((row.shape.reference()?, word)),
            _ => None,
        })
    }

    fn kind(&self) -> Option<&'schema str> { self.shared().or_else(|| self.identity().filter(|_| self.tag.is_none())).map(|(_, kind)| kind) }
}

#[derive(Debug)]
struct Nodes<'schema>(BTreeMap<&'schema str, Node<'schema>>);

impl<'schema> Nodes<'schema> {
    fn resolve<'node>(&'node self, node: &'node Node<'schema>) -> &'node Node<'schema> { node.shape.reference().and_then(|name| self.0.get(name)).unwrap_or(node) }

    fn identified(&self, key: &str, node: &Node<'schema>) -> Node<'schema> {
        let address = Some(self.resolve(node)).filter(|target| key == "id" && matches!(target.annotation, Some(Annotation::Kind { .. })));
        Node { required: node.required, ..address.unwrap_or(node).clone() }
    }

    fn handle_name(&self, source: &str, variant: Option<&str>) -> String {
        let qualified = |local: &str| split_qualified(source).0.into_iter().chain([local]).join(".");
        let local = function_name(source).to_upper_camel_case();
        let name = qualified(&local);
        let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
        let is_taken = is_reserved || self.0.get(name.as_str()).is_some_and(|node| node.shape.fields().is_none());
        variant.filter(|_| is_taken).map_or(name, |variant| qualified(split_qualified(variant).1))
    }
}

#[derive(Debug)]
pub(super) struct Schema<'schema> {
    nodes: Nodes<'schema>,
    candidates: BTreeMap<Place<'schema>, Candidate<'schema>>,
    tags: HashMap<&'schema str, Place<'schema>>,
    targets: HashMap<&'schema str, Vec<Type<'schema>>>,
    children: HashMap<&'schema str, Child<'schema>>,
    outputs: BTreeMap<String, Outputs>,
}

impl<'schema> Schema<'schema> {
    pub(super) fn new(nodes: BTreeMap<&'schema str, Node<'schema>>) -> (Self, Vec<DeclarationError>) {
        let nodes = Nodes(nodes);
        let forms = nodes.0.iter().flat_map(|(&definition, node)| {
            let variants = node.members().iter().enumerate().map(move |(index, member)| (Place { definition, variant: Some(index) }, member));
            iter::once((Place { definition, variant: None }, node)).chain(variants)
        });
        let declared = forms.filter(|(_, node)| node.positional().is_some()).map(|(place, node)| Candidate::new(&nodes, place, node).map(|candidate| (place, candidate)));
        let (candidates, errors): (BTreeMap<_, _>, Vec<_>) = declared.partition_result();

        let words = candidates.values().flat_map(Candidate::rows).into_group_map();
        let targets = candidates.values().flat_map(|candidate| {
            let child = candidate.child();
            let part = child.as_ref().map(|child| (child.kind, child.handle()));
            let own = candidate.kind().into_iter().chain(words.get(candidate.definition).into_iter().flatten().copied()).chain(child.map(|child| child.kind));
            own.map(move |word| (word, candidate.handle.clone())).chain(part)
        });
        let targets = targets.map(|(word, handle)| (word, Type::Handle(handle))).into_group_map();
        let tags = candidates.iter().filter_map(|(&place, candidate)| Some((candidate.tag?, place))).collect();
        let children = candidates.values().filter_map(Candidate::child).map(|child| (child.kind, child)).collect();
        let outputs = nodes.0.values().find_map(|node| if let Some(Annotation::Outputs(producers)) = &node.annotation { Some(producers.clone()) } else { None });
        (Self { nodes, candidates, tags, targets, children, outputs: outputs.unwrap_or_default() }, errors)
    }

    pub(super) fn builders(&self) -> impl Iterator<Item = Result<Builder<'schema>, DeclarationError>> { self.candidates.iter().map(|(place, candidate)| self.builder(*place, candidate)) }

    pub(super) fn definitions(&self) -> impl Iterator<Item = (&'schema str, Definition<'schema>)> {
        let declared = self.nodes.0.iter().filter(|(_, node)| !matches!(node.annotation, Some(Annotation::Kind { .. })));
        declared.map(|(&name, node)| (name, Definition { description: node.description, value: self.declared(name, node), is_expression: self.is_expression(name) }))
    }

    fn declared(&self, definition: &'schema str, node: &Node<'schema>) -> Type<'schema> {
        let (Some(Annotation::Outputs(_)) | None, Shape::Union(members)) = (&node.annotation, &node.shape) else { return self.bind(node, definition).field };
        Type::union(members.iter().enumerate().filter_map(|(index, member)| match self.candidates.get(&Place { definition, variant: Some(index) }) {
            Some(candidate) => Some(Type::Handle(candidate.handle.clone())),
            None if self.is_expression(definition) && member.shape.fields().is_some() => None,
            None => Some(self.bind(member, &variant_name(definition, member)).field),
        }))
    }

    pub(super) fn unresolved(&self) -> impl Iterator<Item = DeclarationError> {
        let nullable = self.nodes.0.iter().filter(|(_, node)| node.annotation != Some(Annotation::Tree) && admits_null(node));
        let nullable = nullable.map(|(&at, _)| DeclarationError::new(at, "admits an empty value, which no builder writes. Leave the field out of `required` in its place".to_owned()));
        let missing = self.nodes.0.iter().flat_map(|(&at, node)| self.missing(node).into_iter().map(move |name| DeclarationError::new(at, format!("refers to `{name}`, which nothing declares"))));
        missing.chain(nullable)
    }

    // --- [INDEX]

    fn tagged(&self, tag: &str) -> Option<&Candidate<'schema>> { self.candidates.get(self.tags.get(tag)?) }

    fn targets(&self, kind: &str) -> impl Iterator<Item = Type<'schema>> { self.targets.get(kind).into_iter().flatten().cloned() }

    fn is_expression(&self, definition: &str) -> bool { self.nodes.0.get(definition).is_some_and(|node| matches!(node.annotation, Some(Annotation::Outputs(_)))) }

    // --- [NODES]

    fn missing(&self, node: &Node<'schema>) -> Vec<&'schema str> {
        let is_missing = |kind: &&'schema str| !self.targets.contains_key(kind);
        let own = match &node.annotation {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(is_missing),
            &Some(Annotation::Children { kind, .. }) => Some(kind).filter(is_missing),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(tag).filter(|tag| !self.tags.contains_key(tag)),
            Some(
                Annotation::Builder(_)
                | Annotation::Version
                | Annotation::Tree
                | Annotation::Public
                | Annotation::Unnamed
                | Annotation::Outputs(_)
                | Annotation::Rows(_)
                | Annotation::Kind { .. }
                | Annotation::Named(_),
            )
            | None => node.shape.reference().filter(|name| !self.nodes.0.contains_key(name)),
        };
        own.into_iter().chain(node.children().into_iter().flat_map(|child| self.missing(child))).collect()
    }

    // --- [ANNOTATIONS]

    fn bind(&self, node: &Node<'schema>, name: &str) -> Binding<'schema> {
        match (&node.annotation, &node.shape) {
            (_, Shape::List { .. })
            | (Some(Annotation::Builder(_) | Annotation::Version | Annotation::Public | Annotation::Unnamed | Annotation::Outputs(_) | Annotation::Rows(_) | Annotation::Named(_)) | None, _) =>
                self.bind_shape(node, name),
            (Some(Annotation::Reference(kinds)), _) => Binding {
                conversion: kinds.iter().find_map(|kind| self.children.get(kind).cloned()).map(Conversion::Sole),
                ..Binding::from(Type::union(kinds.iter().flat_map(|kind| self.targets(kind))))
            },
            (Some(Annotation::Key(tag)), _) => Binding::from(Type::union(iter::once(Type::String).chain(self.tagged(tag).map(|candidate| Type::Handle(candidate.handle.clone()))))),
            (&Some(Annotation::Kind { word, .. }), _) => Binding { argument: Type::String, field: Type::Identifier(word), conversion: Some(Conversion::Address(word)) },
            (&Some(Annotation::Children { kind, .. }), _) => {
                let shape = self.bind_shape(node, name);
                match self.children.get(kind).cloned() {
                    Some(child) =>
                        Binding { field: Type::Map(Box::new(Type::Handle(child.handle()))), conversion: Some(Conversion::Children { child, outputs: self.outputs.get(kind).cloned() }), ..shape },
                    None => shape,
                }
            }
            (&Some(Annotation::Copied(tag)), _) => {
                let shape = self.bind_shape(node, name);
                match self.tagged(tag) {
                    Some(source) => {
                        let copied = self.nodes.resolve(node).shape.fields();
                        let dropped = source.fields.keys().copied().filter(|field| copied.is_some_and(|copied| !copied.contains_key(field))).collect();
                        Binding { argument: Type::Handle(source.handle.clone()), conversion: Some(Conversion::Copied { tag, dropped }), ..shape }
                    }
                    None => shape,
                }
            }
            (Some(Annotation::Tree), _) => {
                let value = node.members().iter().find_map(|member| member.shape.reference()).map_or(Type::String, |expression| self.bind_reference(expression));
                Binding::from(Type::Tree { name: name.to_owned(), value: Box::new(value) })
            }
        }
    }

    fn bind_shape(&self, node: &Node<'schema>, name: &str) -> Binding<'schema> {
        let within = |inner: &Node<'schema>, word: &str| self.bind(inner, &suffixed(name, [word])).field;
        match &node.shape {
            Shape::Boolean => Binding::from(Type::Boolean),
            Shape::Integer => Binding::from(Type::Integer),
            Shape::Null => Binding::from(Type::Null),
            Shape::Number => Binding::from(Type::Number),
            Shape::String => Binding::from(Type::String),
            Shape::Literal(text) => Binding::from(Type::Literal(text.clone())),
            &Shape::Reference(reference) => {
                let is_tree = self.nodes.0.get(reference).is_some_and(|target| target.annotation == Some(Annotation::Tree));
                Binding { conversion: is_tree.then_some(Conversion::Tree(reference)), ..Binding::from(self.bind_reference(reference)) }
            }
            Shape::List { item, non_empty } => {
                let item = Node { annotation: node.annotation.as_ref().or(item.annotation.as_ref()).cloned(), ..Node::clone(item) };
                Binding::from(Type::List { item: Box::new(within(&item, "item")), non_empty: *non_empty })
            }
            Shape::Map(item) => {
                let linked = self.linked(item);
                let targets = linked.iter().flat_map(|(_, _, child)| self.targets(child.kind));
                let admitted = match node.annotation {
                    Some(Annotation::Public) => Admitted::Public,
                    Some(Annotation::Rows(_) | Annotation::Unnamed) => Admitted::Unnamed,
                    _ => Admitted::Named,
                };
                let map = Binding::from(Type::Map(Box::new(Type::union(iter::once(within(item, "value").admitting(admitted)).chain(targets)))));
                Binding { conversion: linked.map(|(tag, shape, child)| Conversion::Linked { tag, shape, child }), ..map }
            }
            Shape::Record(fields) => {
                let is_payload = node.tagged().is_some_and(|(_, payload)| payload.shape.fields().is_some());
                let fields = fields.iter().map(|(&key, field)| {
                    let field = self.nodes.identified(key, field);
                    let value = within(&field, if is_payload { "fields" } else { key });
                    (key, Property { description: field.description, required: field.required, value })
                });
                Binding::from(Type::Record(Record { name: name.to_owned(), description: node.description, fields: fields.collect() }))
            }
            Shape::Union(members) => {
                let members = members.iter().map(|member| self.bind(member, &variant_name(name, member))).collect::<Vec<_>>();
                let conversion = members.iter().filter_map(|member| member.conversion.as_ref()).find(|conversion| matches!(conversion, Conversion::Sole(_))).cloned();
                Binding { conversion, ..Binding::from(Type::union(members.into_iter().map(|member| member.field))) }
            }
        }
    }

    fn bind_reference(&self, name: &'schema str) -> Type<'schema> {
        let own = self.candidates.get(&Place { definition: name, variant: None });
        match self.nodes.0.get(name).and_then(|node| node.annotation.as_ref()) {
            Some(&Annotation::Kind { word, .. }) => NEVec::try_from_vec(self.targets(word).collect()).map_or(Type::Identifier(word), Type::union),
            Some(Annotation::Outputs(_)) => Type::Expression { name, admitted: Admitted::Named },
            _ => own.map_or(Type::Definition(name), |candidate| Type::Handle(candidate.handle.clone())),
        }
    }

    fn linked(&self, item: &Node<'schema>) -> Option<(&'schema str, &'schema str, Child<'schema>)> {
        let shape = item.shape.reference()?;
        self.nodes.0.get(shape)?.members().iter().filter(|member| member.annotation.is_none()).find_map(|member| {
            let (&tag, field) = member.shape.fields()?.first_key_value()?;
            match &self.nodes.0.get(field.shape.reference()?)?.annotation {
                Some(Annotation::Reference(kinds)) => Some((tag, shape, kinds.iter().find_map(|kind| self.children.get(kind).cloned())?)),
                _ => None,
            }
        })
    }

    // --- [BUILDERS]

    fn builder(&self, place: Place<'schema>, candidate: &Candidate<'schema>) -> Result<Builder<'schema>, DeclarationError> {
        let Candidate { definition, tag, description, handle, record, fields, positional } = candidate;
        let source = candidate.source();
        let parameter = |key: &'schema str, node: &Node<'schema>| {
            let Binding { argument: accepted, conversion, .. } = self.bind(node, &suffixed(record, [key]));
            let rows = match (&node.annotation, &node.shape) {
                (&Some(Annotation::Rows(word)), Shape::Map(row)) => Some(Rows { word, definition: row.shape.reference().filter(|name| !self.is_expression(name)) }),
                _ => None,
            };
            let argument = if let Some(Annotation::Kind { part, .. }) = node.annotation { part } else { key };
            Parameter { key, argument, description: node.description, required: node.required, accepted, conversion, rows }
        };
        let arguments =
            positional.iter().map(|&key| fields.get(key).map(|field| parameter(key, field)).ok_or_else(|| DeclarationError::new(source, format!("takes `{key}` by position and has no such field"))));
        let arguments = arguments.collect::<Result<Vec<_>, _>>()?;
        let declared = fields.values().filter_map(|field| self.part(field)).counts_by(|(target, _)| target);
        let (parts, named): (Vec<_>, Vec<_>) = fields.iter().filter(|(key, _)| !positional.contains(key)).partition_map(|(&field, node)| match self.part(node) {
            Some((target, is_single)) if declared.get(target) == Some(&1) => Either::Left(Part { field, kind: function_name(target), handle: self.bind_reference(target), is_single }),
            _ => Either::Right((field, node)),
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
            options: options.into_iter().map(|(key, node)| parameter(key, node)).collect(),
            constants: constants.into_iter().map(|(key, _)| key).collect(),
            parts,
            shared: candidate.shared(),
            outputs: tag.or_else(|| candidate.identity().map(|(_, kind)| kind)).and_then(|producer| self.outputs.get(producer)).cloned(),
            is_expression: self.is_expression(definition),
        })
    }

    fn part(&self, node: &Node<'schema>) -> Option<(&'schema str, bool)> {
        let (item, is_single) = if let Shape::List { item, .. } = &node.shape { (&**item, false) } else { (node, true) };
        item.shape.reference().filter(|name| self.nodes.0.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, is_single))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn admits_null(node: &Node<'_>) -> bool { matches!(node.shape, Shape::Null) || node.children().into_iter().any(admits_null) }

fn variant_name(name: &str, member: &Node<'_>) -> String { suffixed(name, member.shape.fields().into_iter().flatten().filter(|(_, field)| field.required).map(|(key, _)| key)) }
