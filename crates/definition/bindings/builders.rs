use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::schema::Annotation;

use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) name: &'static str,
    pub(crate) parameters: fn(&Builder<'_>) -> Vec<String>,
    pub(crate) files: fn(Site<'_, '_>) -> Vec<(PathBuf, String)>,
}

impl Language {
    pub const PYTHON: Self = python::LANGUAGE;
    pub const TYPESCRIPT: Self = typescript::LANGUAGE;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub source: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Site<'read, 'description> {
    pub(crate) read: &'read Bindings<'description>,
    pub(crate) module: Option<&'description str>,
    pub(crate) package: &'read str,
    pub(crate) version: &'read str,
}

impl<'read, 'description> Site<'read, 'description> {
    pub(crate) fn builders(self) -> impl Iterator<Item = &'read Builder<'description>> { self.read.builders.iter().filter(move |built| built.module == self.module) }

    pub(crate) fn shapes(self) -> impl Iterator<Item = (&'description str, &'read SchemaNode<'description>)> {
        self.read.shapes.iter().map(|(&name, node)| (name, node)).filter(move |(name, node)| homed(name).0 == self.module && !matches!(node.role, Some(Annotation::Kind { .. })))
    }

    pub(crate) fn children(self) -> impl Iterator<Item = Child<'description>> { self.read.builders.iter().filter_map(Builder::child).filter(move |child| homed(child.row).0 == self.module) }
}

// --- [BUILDERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParameterKind<'description> {
    Argument,
    Option,
    Version,
    Declarations { shape: &'description str, single: bool },
}

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) required: bool,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) kind: ParameterKind<'description>,
}

impl<'description> Parameter<'description> {
    pub(crate) const fn argument(&self) -> &'description str { if let Some(Annotation::Kind { part, .. }) = self.node.role { part } else { self.key } }
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) module: Option<&'description str>,
    pub(crate) name: String,
    pub(crate) shape: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) record: String,
    pub(crate) parameters: Vec<Parameter<'description>>,
}

impl<'description> Builder<'description> {
    pub(crate) fn of(&self, kind: ParameterKind<'description>) -> impl Iterator<Item = &Parameter<'description>> { self.parameters.iter().filter(move |parameter| parameter.kind == kind) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'description str, &'description str, bool)> {
        self.parameters.iter().filter_map(|parameter| if let ParameterKind::Declarations { shape, single } = parameter.kind { Some((parameter.key, shape, single)) } else { None })
    }

    pub(crate) fn child(&self) -> Option<Child<'description>> {
        self.parameters.iter().find_map(|parameter| match (&parameter.node.role, &parameter.node.shape) {
            (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) => {
                let row = item.shape.named()?;
                Some(Child { kind, implied, field: parameter.key, row, handle: format!("{row}Handle"), builder: self.name.clone() })
            }
            _ => None,
        })
    }

    pub(crate) fn qualified(&self, name: &str) -> String { self.module.into_iter().chain([name]).join(".") }

    pub(crate) fn leading(&self) -> Option<&Parameter<'description>> { self.of(ParameterKind::Argument).last().filter(|parameter| !parameter.required && parameter.node.shape == SchemaType::String) }

    pub(crate) fn naming(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let Some(Annotation::Kind { word, .. }) = parameter.node.role { Some((parameter.key, word)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.role { Some((parameter.key, kind)) } else { None })
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Child<'description> {
    pub(crate) kind: &'description str,
    pub(crate) implied: &'description str,
    pub(crate) field: &'description str,
    pub(crate) row: &'description str,
    #[serde(skip)]
    pub(crate) handle: String,
    pub(crate) builder: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Conversion<'description> {
    Children(Child<'description>),
    Linked { tag: &'description str, shape: &'description str, child: Child<'description> },
    Sole(Child<'description>),
    Copied { tag: &'description str, dropped: Vec<&'description str> },
}

// --- [COMPILED_SCHEMA]

#[derive(Debug)]
pub struct Bindings<'description> {
    pub(crate) shapes: BTreeMap<&'description str, SchemaNode<'description>>,
    pub(crate) builders: Vec<Builder<'description>>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let Root { title, mut shapes } = decoded(schema)?;
        shapes.insert(title, decoded(schema)?);
        let stated = Self { shapes, builders: Vec::new() };
        let making = stated.shapes.iter().flat_map(|(&shape, node)| {
            let members = node.members().iter().map(move |member| SchemaNode { name: Some(variant(shape, member)), ..member.clone() });
            iter::once(node.clone()).chain(members).filter(|made| made.positional().is_some()).map(move |made| (shape, made))
        });
        let (builders, unbuilt): (Vec<_>, Vec<_>) = making.map(|(shape, made)| stated.builder(shape, made)).partition_result();
        let read = Self { builders, ..stated };
        let repeated = read.builders.iter().duplicates_by(|built| (built.module, &built.name)).map(|built| refused(built.shape, format!("makes a second builder `{}`", built.name)));
        let alike = read.builders.iter().flat_map(|built| {
            [Language::TYPESCRIPT, Language::PYTHON].into_iter().flat_map(move |language| {
                let names = (language.parameters)(built).into_iter().duplicates();
                names.map(move |name| refused(built.tag.unwrap_or(built.shape), format!("gives two parameters the name `{name}` in {}", language.name)))
            })
        });
        let nodes = read.shapes.iter().flat_map(|(&at, shape)| shape.nested().map(move |node| (at, node)));
        let unresolved = nodes.filter_map(|(at, node)| Some(refused(at, format!("refers to `{}`, which nothing declares", read.unresolved(node)?))));
        NEVec::try_from_vec(unbuilt.into_iter().chain(repeated).chain(alike).chain(unresolved).collect()).map_or(Ok(read), Err)
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> Vec<Artifact> {
        let modules = self.modules().into_iter().flat_map(|module| (language.files)(Site { read: self, module, package, version }));
        modules.map(|(path, source)| Artifact { path, source: [language.header, &source].concat() }).collect()
    }

    pub(crate) fn modules(&self) -> BTreeSet<Option<&'description str>> { self.shapes.keys().map(|name| homed(name).0).chain(self.builders.iter().map(|built| built.module)).collect() }

    pub(crate) fn maker(&self, node: &SchemaNode<'_>) -> Option<&Builder<'description>> {
        self.builders.iter().find(|built| if built.node.name.is_some() { built.node.name == node.name } else { node.shape.named() == Some(built.shape) })
    }

    pub(crate) fn expanded(&self, name: &str) -> Option<SchemaNode<'description>> { self.shapes.get(name).map(|node| self.typed(node, name)) }

    pub(crate) fn copied(&self, node: &SchemaNode<'description>) -> Option<&Builder<'description>> { if let Some(Annotation::Copied(tag)) = node.role { self.tagged(tag) } else { None } }

    pub(crate) fn returned(&self, built: &Builder<'description>) -> SchemaNode<'description> {
        built.node.name.as_ref().map_or_else(|| SchemaNode::bare(SchemaType::Named(built.shape)), |name| self.typed(&built.node, name))
    }

    pub(crate) fn accepted(&self, built: &Builder<'description>, parameter: &Parameter<'description>) -> SchemaNode<'description> {
        match (&parameter.node.role, self.copied(&parameter.node)) {
            (_, Some(source)) => self.returned(source),
            (Some(Annotation::Children { .. } | Annotation::Kind { .. }), None) => SchemaNode::bare(parameter.node.shape.clone()),
            _ => self.typed(&parameter.node, &suffixed(&built.record, [parameter.key])),
        }
    }

    pub(crate) fn conversion(&self, node: &SchemaNode<'description>) -> Option<Conversion<'description>> {
        let referred = |target: &SchemaNode<'description>| match &target.role {
            Some(Annotation::Reference(kinds)) if !matches!(target.shape, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        };
        match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, .. }), _) => self.child(kind).map(Conversion::Children),
            (&Some(Annotation::Copied(tag)), SchemaType::Named(copied)) => {
                let kept = self.shapes.get(copied)?.shape.record()?;
                Some(Conversion::Copied { tag, dropped: self.tagged(tag)?.parameters.iter().map(|parameter| parameter.key).filter(|key| !kept.contains_key(key)).collect() })
            }
            (_, SchemaType::Map(item)) => {
                let shape = item.shape.named()?;
                self.shapes.get(shape)?.members().iter().filter(|member| member.role.is_none()).find_map(|member| {
                    let (&tag, field) = member.shape.record()?.first_key_value()?;
                    let child = referred(self.shapes.get(field.node.shape.named()?)?)?;
                    Some(Conversion::Linked { tag, shape, child })
                })
            }
            _ => iter::chain([node], node.members()).find_map(referred).map(Conversion::Sole),
        }
    }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.builders.iter().filter_map(Builder::child).find(|child| child.kind == kind) }

    fn tagged(&self, tag: &str) -> Option<&Builder<'description>> { self.builders.iter().find(|built| built.tag == Some(tag)) }

    fn identified<'held>(&'held self, key: &str, node: &'held SchemaNode<'description>) -> &'held SchemaNode<'description> {
        node.shape.named().filter(|_| key == "id").and_then(|name| self.shapes.get(name)).filter(|named| matches!(named.role, Some(Annotation::Kind { .. }))).unwrap_or(node)
    }

    fn declaration(&self, node: &SchemaNode<'description>) -> Option<(&'description str, bool)> {
        let (item, single) = if let SchemaType::List { item, .. } = &node.shape { (&**item, false) } else { (node, true) };
        item.shape.named().filter(|name| self.shapes.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, single))
    }

    fn builder(&self, shape: &'description str, node: SchemaNode<'description>) -> Result<Builder<'description>, DeclarationError> {
        let label = node.name.as_deref().unwrap_or(shape);
        let tagged = node.tagged().filter(|_| node.name.is_some()).and_then(|(tag, held)| {
            let (record, payload) = match held.shape.named() {
                Some(name) => (name.to_owned(), self.shapes.get(name)?),
                None => (suffixed(label, ["fields"]), held),
            };
            Some((Some(tag), record, payload.doc, payload.shape.record()?))
        });
        let whole = || Some((None, label.to_owned(), None, node.shape.record()?));
        let (tag, record, doc, fields) = tagged.or_else(whole).ok_or_else(|| refused(shape, "has a builder and no fields".to_owned()))?;
        let source = tag.unwrap_or(shape);

        let positional = node.positional().unwrap_or_default();
        let stated = positional.iter().map(|&key| fields.get_key_value(key).ok_or_else(|| refused(source, format!("takes `{key}` by position and has no such field"))));
        let rest = fields.iter().filter(|(key, _)| !positional.contains(key)).map(Ok);
        let declared = fields.values().filter_map(|field| self.declaration(&field.node)).counts_by(|(target, _)| target);
        let parameters = stated.chain(rest).map_ok(|(&key, Field { required, node: held })| {
            let held = self.identified(key, held);
            let kind = match self.declaration(held) {
                _ if positional.contains(&key) => ParameterKind::Argument,
                Some((target, single)) if declared.get(target) == Some(&1) => ParameterKind::Declarations { shape: target, single },
                _ if held.role == Some(Annotation::Version) => ParameterKind::Version,
                _ => ParameterKind::Option,
            };
            Parameter { key, required: *required, node: held.clone(), kind }
        });
        let parameters = parameters.collect::<Result<Vec<_>, _>>()?;
        Ok(Builder { module: homed(source).0, name: function_name(source), shape, tag, node: SchemaNode { doc: node.doc.or(doc), ..node }, record, parameters })
    }

    fn unresolved(&self, node: &SchemaNode<'description>) -> Option<&'description str> {
        let is_missing = |kind: &&'description str| self.targets(kind).is_empty();
        match &node.role {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(is_missing),
            &Some(Annotation::Children { kind, .. }) => Some(kind).filter(is_missing),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(tag).filter(|name| self.tagged(name).is_none()),
            _ => node.shape.named().filter(|name| !self.shapes.contains_key(name)),
        }
    }

    fn targets(&self, kind: &str) -> Vec<SchemaNode<'description>> {
        let own = self.builders.iter().filter(|built| built.shared().or_else(|| built.naming().filter(|_| built.tag.is_none())).is_some_and(|(_, held)| held == kind));
        let parts = self.builders.iter().filter_map(|built| Some((built, built.child().filter(|child| child.kind == kind)?)));
        let parts = parts.flat_map(|(built, child)| [self.returned(built), SchemaNode::bare(SchemaType::Handle(child.handle))]);
        own.map(|built| self.returned(built)).chain(parts).collect()
    }

    fn typed(&self, node: &SchemaNode<'description>, name: &str) -> SchemaNode<'description> {
        let within = |held: &SchemaNode<'description>, word: &str| self.typed(held, &suffixed(name, [word]));
        match (&node.role, &node.shape) {
            (role, SchemaType::List { item, non_empty }) => {
                let item = SchemaNode { role: role.as_ref().or(item.role.as_ref()).cloned(), ..SchemaNode::clone(item) };
                SchemaNode::bare(SchemaType::List { item: within(&item, "item").into(), non_empty: *non_empty })
            }
            (Some(Annotation::Reference(kinds)), _) => SchemaNode::union(kinds.iter().flat_map(|kind| self.targets(kind))),
            (Some(Annotation::Key(tag)), _) => SchemaNode::union(iter::once(SchemaNode::bare(SchemaType::String)).chain(self.tagged(tag).map(|built| self.returned(built)))),
            (&Some(Annotation::Kind { word, .. }), _) => SchemaNode::bare(SchemaType::Identifier(word)),
            (&Some(Annotation::Children { kind, .. }), _) if let Some(child) = self.child(kind) => SchemaNode::bare(SchemaType::Map(SchemaNode::bare(SchemaType::Handle(child.handle)).into())),
            (_, SchemaType::Named(shape)) if let Some(&SchemaNode { role: Some(Annotation::Kind { word, .. }), .. }) = self.shapes.get(shape) =>
                NEVec::try_from_vec(self.targets(word)).map_or_else(|| SchemaNode::bare(SchemaType::Identifier(word)), SchemaNode::union),
            (_, SchemaType::Map(item)) => {
                let linked = if let Some(Conversion::Linked { child, .. }) = self.conversion(node) { self.targets(child.kind) } else { Vec::new() };
                SchemaNode::bare(SchemaType::Map(SchemaNode::union(iter::once(within(item, "value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let is_payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
                let fields = fields.iter().map(|(&key, Field { required, node: held })| {
                    let held = self.identified(key, held);
                    (key, Field { required: *required, node: SchemaNode { doc: held.doc, ..within(held, if is_payload { "fields" } else { key }) } })
                });
                SchemaNode { doc: node.doc, name: Some(name.to_owned()), ..SchemaNode::bare(SchemaType::Record(fields.collect())) }
            }
            (_, SchemaType::Union(members)) => SchemaNode::union(members.iter().map(|member| self.typed(member, &variant(name, member)))),
            (_, shape) => SchemaNode::bare(shape.clone()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded<'description, T: Deserialize<'description>>(schema: &'description schemars::Schema) -> Result<T, NEVec<DeclarationError>> {
    serde_path_to_error::deserialize(schema.as_value()).map_err(|source| NEVec::new(refused(&source.path().to_string(), source.inner().to_string())))
}

fn refused(at: &str, reason: String) -> DeclarationError { DeclarationError { at: at.to_owned(), reason } }

pub(crate) fn homed(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

pub(crate) fn is_identifier(key: &str) -> bool { key.starts_with(|first: char| first.is_ascii_lowercase()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }

pub(crate) fn function_name(source: &str) -> String { homed(source).1.to_lower_camel_case() }

fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String { iter::once(name.to_owned()).chain(words.into_iter().map(|word| word.as_ref().to_upper_camel_case())).collect() }

fn variant(name: &str, member: &SchemaNode<'_>) -> String { suffixed(name, member.shape.record().into_iter().flatten().filter(|(_, field)| field.required).map(|(key, _)| key)) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
