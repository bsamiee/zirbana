use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use serde::Serialize;
use zirbana::schema::{Annotation, Outputs};

use crate::declarations::{Case, Form, Type, split_qualified};
use crate::schema::{DeclarationError, Definitions, Members, Node, Shape, suffixed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place<'schema> {
    pub(crate) definition: &'schema str,
    pub(crate) variant: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Child<'schema> {
    pub(crate) kind: &'schema str,
    pub(crate) implied: &'schema str,
    pub(crate) field: &'schema str,
    #[serde(rename = "row")]
    pub(crate) definition: &'schema str,
    pub(crate) builder: String,
}

impl Child<'_> {
    pub(crate) fn handle(&self) -> String { format!("{}Handle", self.definition) }
}

#[derive(Debug, Clone)]
pub(crate) struct Link<'schema> {
    pub(crate) tag: &'schema str,
    pub(crate) shape: &'schema str,
    pub(crate) child: Child<'schema>,
}

#[derive(Debug)]
pub(crate) struct Recorded<'schema> {
    pub(crate) definition: &'schema str,
    pub(crate) description: Option<&'schema str>,
    pub(crate) module: &'schema str,
    pub(crate) kinds: BTreeMap<String, Outputs>,
    bound: BTreeSet<String>,
}

impl Recorded<'_> {
    pub(crate) fn handle(&self, kind: &str) -> String { format!("{}.{}", self.module, kind.to_upper_camel_case()) }
}

#[derive(Debug)]
pub(crate) struct Candidate<'schema> {
    pub(crate) definition: &'schema str,
    pub(crate) tag: Option<&'schema str>,
    pub(crate) description: Option<&'schema str>,
    pub(crate) handle: String,
    pub(crate) record: String,
    pub(crate) fields: Vec<(&'schema str, Node<'schema>)>,
    pub(crate) positional: Vec<&'schema str>,
}

impl<'schema> Candidate<'schema> {
    fn new(definitions: &Definitions<'schema>, Place { definition, variant }: Place<'schema>, node: &Node<'schema>, positional: &[&'schema str]) -> Result<Self, DeclarationError> {
        let label = variant.map_or_else(|| definition.to_owned(), |_| [definition, &node.label()].concat());
        let sole = node.shape.fields().filter(|_| variant.is_some()).and_then(|fields| fields.iter().exactly_one().ok());
        let tagged = sole.and_then(|(&tag, payload)| {
            let target = definitions.resolve(payload);
            let record = payload.shape.reference().map_or_else(|| suffixed(&label, ["fields"]), str::to_owned);
            Some((Some(tag), record, target.description, target.shape.fields().and(target.shape.members())?))
        });
        let own = || Some((None, label.clone(), None, node.shape.fields().and(node.shape.members())?));
        let (tag, record, description, members) = tagged.or_else(own).ok_or_else(|| DeclarationError::new(definition, "has a builder and no fields".to_owned()))?;
        Ok(Self {
            definition,
            tag,
            description: node.description.or(description),
            handle: handle_name(definitions, tag.unwrap_or(definition), variant.map(|_| label.as_str())),
            record,
            fields: members.ordered().map(|(key, field)| (key, identified(definitions, key, field))).collect(),
            positional: positional.to_vec(),
        })
    }

    pub(crate) fn source(&self) -> &'schema str { self.tag.unwrap_or(self.definition) }

    pub(crate) fn identity(&self) -> Option<(&'schema str, &'schema str)> {
        self.fields.iter().find_map(|(key, field)| if let Some(Annotation::Kind { word, .. }) = field.annotation { Some((*key, word)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'schema str, &'schema str)> {
        self.fields.iter().find_map(|(key, field)| if let Some(Annotation::Named(kind)) = field.annotation { Some((*key, kind)) } else { None })
    }

    fn child(&self) -> Option<Child<'schema>> {
        self.fields.iter().find_map(|(field, node)| match (&node.annotation, &node.shape) {
            (&Some(Annotation::Children { kind, implied }), Shape::Map(row)) => Some(Child { kind, implied, field, definition: row.shape.reference()?, builder: function_name(self.source()) }),
            _ => None,
        })
    }

    fn rows(&self) -> impl Iterator<Item = (&'schema str, &'schema str)> {
        self.fields.iter().filter_map(|(_, node)| match (&node.annotation, &node.shape) {
            (&Some(Annotation::Rows(word)), Shape::Map(row)) => Some((row.shape.reference()?, word)),
            _ => None,
        })
    }

    fn kind(&self) -> Option<&'schema str> { self.shared().or_else(|| self.identity().filter(|_| self.tag.is_none())).map(|(_, kind)| kind) }
}

#[derive(Debug)]
pub(crate) struct Annotations<'schema> {
    pub(crate) candidates: BTreeMap<Place<'schema>, Candidate<'schema>>,
    pub(crate) recorded: Option<Recorded<'schema>>,
    pub(crate) outputs: BTreeMap<String, Outputs>,
    tags: HashMap<&'schema str, Place<'schema>>,
    handles: HashMap<&'schema str, Vec<String>>,
    children: HashMap<&'schema str, Child<'schema>>,
}

impl<'schema> Annotations<'schema> {
    pub(crate) fn new(definitions: &Definitions<'schema>) -> (Self, Vec<DeclarationError>) {
        let forms = definitions.0.iter().flat_map(|(&definition, node)| {
            let variants = node.shape.cases().iter().enumerate().map(move |(index, case)| (Place { definition, variant: Some(index) }, case));
            iter::once((Place { definition, variant: None }, node)).chain(variants)
        });
        let declared = forms.filter_map(|(place, node)| {
            let Some(Annotation::Builder(positional)) = &node.annotation else { return None };
            Some(Candidate::new(definitions, place, node, positional).map(|candidate| (place, candidate)))
        });
        let (candidates, errors): (BTreeMap<_, _>, Vec<_>) = declared.partition_result();

        let words = candidates.values().flat_map(Candidate::rows).into_group_map();
        let handles = candidates.values().flat_map(|candidate| {
            let child = candidate.child();
            let part = child.as_ref().map(|child| (child.kind, child.handle()));
            let own = candidate.kind().into_iter().chain(words.get(candidate.definition).into_iter().flatten().copied()).chain(child.map(|child| child.kind));
            own.map(|word| (word, candidate.handle.clone())).chain(part).collect::<Vec<_>>()
        });
        let handles = handles.into_group_map();
        let tags = candidates.iter().filter_map(|(&place, candidate)| Some((candidate.tag?, place))).collect();
        let children = candidates.values().filter_map(Candidate::child).map(|child| (child.kind, child)).collect();
        let outputs = definitions.0.values().find_map(|node| if let Some(Annotation::Outputs(producers)) = &node.annotation { Some(producers.clone()) } else { None });
        let recorded = definitions.0.iter().find_map(|(&definition, node)| {
            let Some(Annotation::Recorded { module, bound, kinds }) = &node.annotation else { return None };
            Some(Recorded { definition, description: node.description, module, kinds: kinds.clone(), bound: bound.clone() })
        });
        (Self { candidates, recorded, outputs: outputs.unwrap_or_default(), tags, handles, children }, errors)
    }

    pub(crate) fn handle(&self, definition: &'schema str, variant: Option<usize>) -> Option<&str> { self.candidates.get(&Place { definition, variant }).map(|candidate| candidate.handle.as_str()) }

    pub(crate) fn cases(&self, kinds: &[&'schema str], child: Option<&Child<'schema>>) -> Vec<Case<'schema>> {
        let handles = |kind: &str| self.handles.get(kind).map_or(&[][..], Vec::as_slice);
        let cases = kinds.iter().flat_map(|kind| handles(kind)).map(|handle| {
            let owner = child.filter(|child| handles(child.kind).contains(handle) && *handle != child.handle());
            Case { name: split_qualified(owner.map_or(handle, |child| child.definition)).1.to_owned(), description: None, value: Type(Form::Handle(handle.clone())) }
        });
        cases.collect()
    }

    pub(crate) fn bound(&self) -> Vec<Case<'schema>> {
        let case = |own: &Recorded<'schema>, kind: &str| Case { name: kind.to_upper_camel_case(), description: None, value: Type(Form::Handle(own.handle(kind))) };
        self.recorded.iter().flat_map(|own| own.bound.iter().map(move |kind| case(own, kind))).collect()
    }

    pub(crate) fn tagged(&self, tag: &str) -> Option<&Candidate<'schema>> { self.candidates.get(self.tags.get(tag)?) }

    pub(crate) fn child(&self, kinds: &[&'schema str]) -> Option<Child<'schema>> {
        kinds.iter().filter_map(|kind| self.children.get(kind)).find(|child| !kinds.contains(&child.builder.as_str())).cloned()
    }

    pub(crate) fn outputs(&self, producer: &str) -> Option<&Outputs> { self.outputs.get(producer) }

    pub(crate) fn link(&self, definitions: &Definitions<'schema>, item: &Node<'schema>) -> Option<Link<'schema>> {
        let (shape, target) = definitions.get(item.shape.reference()?)?;
        target.shape.cases().iter().filter(|case| case.annotation.is_none()).find_map(|case| {
            let (&tag, field) = case.shape.fields()?.first_key_value()?;
            let Some(Annotation::Reference(kinds)) = &definitions.resolve(field).annotation else { return None };
            Some(Link { tag, shape, child: self.child(kinds)? })
        })
    }

    pub(crate) fn recording(&self, definitions: &Definitions<'schema>, item: &Node<'schema>) -> Option<(&'schema str, &'schema str)> {
        let ((_, target), own) = definitions.get(item.shape.reference()?).zip(self.recorded.as_ref())?;
        target.shape.cases().iter().find_map(|case| {
            let (&tag, field) = case.shape.fields()?.first_key_value()?;
            matches!(definitions.resolve(field).annotation, Some(Annotation::Recorded { .. })).then_some((tag, own.module))
        })
    }

    // --- [FAULTS]

    pub(crate) fn faults(&self, definitions: &Definitions<'schema>) -> Vec<DeclarationError> {
        definitions.0.iter().filter(|(_, node)| node.annotation != Some(Annotation::Tree)).flat_map(|(at, node)| self.faults_within(definitions, at, node)).collect()
    }

    fn faults_within(&self, definitions: &Definitions<'schema>, at: &str, node: &Node<'schema>) -> Vec<DeclarationError> {
        let is_flattened = matches!(node.shape, Shape::Union { base: Some(_), .. }) || node.shape.members().is_some_and(Members::is_flattened);
        let shape = match &node.shape {
            _ if node.nullable => Some("admits an empty value, which no builder writes. Leave the field out of `required` in its place"),
            Shape::Null => Some("holds an empty value, which no builder writes"),
            Shape::Never | Shape::Parameter => Some("admits no value a builder can write"),
            Shape::Tuple(_) => Some("holds a list whose items differ in type. Declare a record in its place"),
            Shape::Literal(value) if !value.is_string() => Some("states a value other than text"),
            _ if is_flattened => Some("flattens an enum or a map. Give it a field of its own"),
            _ => None,
        };
        let missing = match &node.annotation {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(|kind| !self.handles.contains_key(kind)),
            &Some(Annotation::Children { kind, .. }) => Some(kind).filter(|kind| !self.handles.contains_key(kind)),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(tag).filter(|tag| !self.tags.contains_key(tag)),
            _ => node.shape.reference().filter(|name| definitions.get(name).is_none()),
        };
        let own = shape.map(str::to_owned).into_iter().chain(missing.map(|name| format!("refers to `{name}`, which nothing declares")));
        let own = own.map(|reason| DeclarationError::new(at, reason));
        let below = node.children().into_iter().flat_map(|(key, child)| self.faults_within(definitions, &if key.is_empty() { at.to_owned() } else { format!("{at}.{key}") }, child));
        own.chain(below).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn function_name(source: &str) -> String { split_qualified(source).1.to_lower_camel_case() }

fn handle_name(definitions: &Definitions<'_>, source: &str, variant: Option<&str>) -> String {
    let qualified = |local: &str| split_qualified(source).0.into_iter().chain([local]).join(".");
    let local = function_name(source).to_upper_camel_case();
    let name = qualified(&local);
    let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
    let is_taken = is_reserved || definitions.0.get(name.as_str()).is_some_and(|node| node.shape.fields().is_none());
    variant.filter(|_| is_taken).map_or(name, |variant| qualified(split_qualified(variant).1))
}

fn identified<'schema>(definitions: &Definitions<'schema>, key: &str, node: &Node<'schema>) -> Node<'schema> {
    let address = Some(definitions.resolve(node)).filter(|target| key == "id" && matches!(target.annotation, Some(Annotation::Kind { .. })));
    Node { required: node.required, ..address.unwrap_or(node).clone() }
}
