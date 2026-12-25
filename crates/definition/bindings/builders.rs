use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::schema::Annotation;

use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [VALUES] --------------------------------------------------------------------------

const IDENTITY: &str = "id";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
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
        self.read.shapes.iter().map(|(&name, node)| (name, node)).filter(move |(name, _)| homed(name).0 == self.module)
    }

    pub(crate) fn children(self) -> impl Iterator<Item = Child<'description>> { self.read.children().filter(move |child| homed(child.row).0 == self.module) }
}

// --- [BUILDERS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Version,
    Name { kind: &'description str, part: &'description str },
    Declarations { shape: &'description str, single: bool },
    Argument,
    Option,
}

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) required: bool,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) kind: ParameterKind<'description>,
}

impl<'description> Parameter<'description> {
    pub(crate) const fn argument(&self) -> &'description str { if let ParameterKind::Name { part, .. } = self.kind { part } else { self.key } }
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) module: Option<&'description str>,
    pub(crate) name: String,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) owner: Option<&'description str>,
    member: Option<SchemaNode<'description>>,
    record: String,
    pub(crate) parameters: Vec<Parameter<'description>>,
}

impl<'description> Builder<'description> {
    pub(crate) fn arguments(&self) -> impl Iterator<Item = &Parameter<'description>> {
        self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &Parameter<'description>> { self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Option)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'description str, &'description str, bool)> {
        self.parameters.iter().filter_map(|parameter| if let ParameterKind::Declarations { shape, single } = parameter.kind { Some((parameter.key, shape, single)) } else { None })
    }

    pub(crate) fn children(&self) -> impl Iterator<Item = Child<'description>> {
        self.parameters.iter().filter_map(move |parameter| match (&parameter.node.role, &parameter.node.shape) {
            (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) =>
                Some(Child { kind, implied, field: parameter.key, row: item.shape.named()?, parent: self.shape, builder: self.name.clone() }),
            _ => None,
        })
    }

    pub(crate) fn kind(&self) -> &str { if self.member.is_some() { self.shape } else { &self.name } }

    pub(crate) fn leading(&self) -> Option<&Parameter<'description>> { self.arguments().last().filter(|parameter| !parameter.required && parameter.node.shape == SchemaType::String) }

    pub(crate) fn naming(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let ParameterKind::Name { kind, .. } = parameter.kind { Some((parameter.key, kind)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.role { Some((parameter.key, kind)) } else { None })
    }
}

#[derive(Debug, Clone, Copy)]
struct Identity<'description> {
    kind: &'description str,
    part: &'description str,
    doc: Option<&'description str>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Child<'description> {
    pub(crate) kind: &'description str,
    pub(crate) implied: &'description str,
    pub(crate) field: &'description str,
    pub(crate) row: &'description str,
    #[serde(skip)]
    parent: &'description str,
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
    shapes: BTreeMap<&'description str, SchemaNode<'description>>,
    kinds: BTreeMap<&'description str, Identity<'description>>,
    builders: Vec<Builder<'description>>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let Root { title, mut shapes } = decoded(schema)?;
        shapes.insert(title, decoded(schema)?);
        let kinds = shapes.iter().filter_map(|(&name, node)| if let Some(Annotation::Kind { word, part }) = node.role { Some((name, Identity { kind: word, part, doc: node.doc })) } else { None });
        let kinds = kinds.collect::<BTreeMap<_, _>>();
        shapes.retain(|name, _| !kinds.contains_key(name));
        let stated = Self { shapes, kinds, builders: Vec::new() };

        let targets = stated.nodes().filter_map(|(at, node)| Some((at, node.shape.named()?)));
        let undefined = targets.filter(|(_, name)| !stated.shapes.contains_key(name) && !stated.kinds.contains_key(name)).unique();
        let undefined = undefined.map(|(at, name)| refused(at, format!("refers to `{name}`, which `$defs` does not hold")));
        let making = stated.shapes.iter().flat_map(|(&shape, node)| {
            let members = node.members().iter().map(move |member| SchemaNode { name: Some((shape, variant(shape, member))), ..member.clone() });
            iter::once(node.clone()).chain(members).filter(|made| made.positional().is_some()).map(move |made| (shape, made))
        });
        let (builders, unbuilt): (Vec<_>, Vec<_>) = making.map(|(shape, made)| stated.builder(shape, made)).partition_result();
        let repeated = builders.iter().duplicates_by(|built| (built.module, &built.name));
        let repeated = repeated.map(|built| {
            refused(built.tag.unwrap_or(built.shape), format!("makes a second builder `{}`. The tag of a variant with fields names its builder, and the definition any other", built.name))
        });
        settled(undefined.chain(unbuilt).chain(repeated))?;

        let read = Self { builders, ..stated };
        settled(read.nodes().filter_map(|(at, node)| Some(refused(at, read.unmade(node)?))))?;
        Ok(read)
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> Vec<Artifact> {
        let modules = self.modules().into_iter().flat_map(|module| (language.files)(Site { read: self, module, package, version }));
        modules.map(|(path, source)| Artifact { path, source: [language.header, &source].concat() }).collect()
    }

    pub(crate) fn modules(&self) -> BTreeSet<Option<&'description str>> { self.shapes.keys().map(|name| homed(name).0).chain(self.builders.iter().map(|built| built.module)).collect() }

    pub(crate) fn builders(&self) -> impl Iterator<Item = &Builder<'description>> { self.builders.iter() }

    pub(crate) fn maker(&self, node: &SchemaNode<'_>) -> Option<&Builder<'description>> {
        self.builders.iter().find(|built| built.member.as_ref().map_or_else(|| node.shape.named() == Some(built.shape), |member| member.name == node.name))
    }

    pub(crate) fn shape(&self, name: &str) -> Option<&SchemaNode<'description>> { self.shapes.get(name) }

    pub(crate) fn expanded(&self, name: &'description str) -> Option<SchemaNode<'description>> { self.shape(name).map(|node| self.typed(node, name, name)) }

    pub(crate) fn children(&self) -> impl Iterator<Item = Child<'description>> { self.builders.iter().flat_map(Builder::children) }

    pub(crate) fn copied(&self, node: &SchemaNode<'description>) -> Option<&Builder<'description>> { if let Some(Annotation::Copied(tag)) = node.role { self.tagged(tag) } else { None } }

    pub(crate) fn returned(&self, built: &Builder<'description>) -> SchemaNode<'description> {
        match &built.member {
            Some(member @ SchemaNode { name: Some((_, name)), .. }) => self.typed(member, built.shape, name),
            _ => SchemaNode::bare(SchemaType::Named(built.shape)),
        }
    }

    pub(crate) fn accepted(&self, built: &Builder<'description>, parameter: &Parameter<'description>) -> SchemaNode<'description> {
        match (&parameter.node.role, self.copied(&parameter.node)) {
            (_, Some(source)) => self.returned(source),
            (Some(Annotation::Children { .. }), None) => SchemaNode::bare(parameter.node.shape.clone()),
            _ => self.typed(&parameter.node, built.shape, &suffixed(&built.record, [parameter.key])),
        }
    }

    pub(crate) fn conversion(&self, node: &SchemaNode<'description>, beside: &[Parameter<'description>]) -> Option<Conversion<'description>> {
        let referred = |target: &SchemaNode<'description>| match &target.role {
            Some(Annotation::Reference(kinds)) if !matches!(target.shape, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        };
        match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, .. }), _) => self.child(kind).map(Conversion::Children),
            (&Some(Annotation::Copied(tag)), SchemaType::Named(copied)) => {
                let kept = self.shapes.get(copied)?.shape.record()?;
                Some(Conversion::Copied { tag, dropped: beside.iter().map(|parameter| parameter.key).filter(|key| kept.contains_key(key)).collect() })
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

    fn nodes(&self) -> impl Iterator<Item = (&'description str, &SchemaNode<'description>)> { self.shapes.iter().flat_map(|(&at, shape)| shape.nested().map(move |node| (at, node))) }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.children().find(|child| child.kind == kind) }

    fn tagged(&self, tag: &str) -> Option<&Builder<'description>> { self.builders.iter().find(|built| built.tag == Some(tag)) }

    fn identity(&self, key: &str, node: &SchemaNode<'description>) -> Option<&Identity<'description>> { self.kinds.get(node.shape.named().filter(|_| key == IDENTITY)?) }

    fn declaration(&self, node: &SchemaNode<'description>) -> Option<(&'description str, bool)> {
        let (item, single) = if let SchemaType::List { item, .. } = &node.shape { (&**item, false) } else { (node, true) };
        item.shape.named().filter(|name| self.shapes.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, single))
    }

    fn builder(&self, shape: &'description str, node: SchemaNode<'description>) -> Result<Builder<'description>, DeclarationError> {
        let tagged = node.tagged().filter(|_| node.name.is_some()).and_then(|(tag, held)| {
            let owner = held.shape.named();
            let payload = owner.map_or(Some(held), |name| self.shapes.get(name))?;
            Some((Some(tag), owner, payload.doc, payload.shape.record()?))
        });
        let whole = || Some((None, node.name.is_none().then_some(shape), None, node.shape.record()?));
        let (tag, owner, doc, fields) = tagged.or_else(whole).ok_or_else(|| refused(shape, "has a builder and no fields. Move `x-builder` to an object with `properties`".to_owned()))?;
        let source = tag.unwrap_or(shape);
        let label = node.name.as_ref().map_or(shape, |(_, name)| name.as_str());
        let record = owner.map_or_else(|| suffixed(label, tag.map(|_| "fields")), str::to_owned);

        let positional = node.positional().unwrap_or_default();
        let stated = positional.iter().map(|&key| fields.get_key_value(key).ok_or_else(|| refused(source, format!("takes `{key}` by position and has no such field"))));
        let stated = stated.collect::<Result<Vec<_>, _>>()?.into_iter().map(|field| (true, field));
        let rest = fields.iter().filter(|(key, _)| !positional.contains(key)).map(|field| (false, field));
        let declared = fields.values().filter_map(|field| self.declaration(&field.node)).counts_by(|(target, _)| target);
        let parameters = stated.chain(rest).map(|(is_positional, (&key, Field { required, node: held }))| {
            let identity = self.identity(key, held);
            let kind = match (identity, self.declaration(held)) {
                (Some(&Identity { kind, part, .. }), _) => ParameterKind::Name { kind, part },
                _ if is_positional => ParameterKind::Argument,
                (_, Some((target, single))) if declared.get(target) == Some(&1) => ParameterKind::Declarations { shape: target, single },
                _ if held.role == Some(Annotation::Version) => ParameterKind::Version,
                _ => ParameterKind::Option,
            };
            Parameter { key, required: *required, node: SchemaNode { doc: held.doc.or_else(|| identity?.doc), ..held.clone() }, kind }
        });
        let parameters = parameters.collect();
        Ok(Builder { module: homed(source).0, name: function_name(source), doc: node.doc.or(doc), shape, tag, owner, member: node.name.is_some().then_some(node), record, parameters })
    }

    fn unmade(&self, node: &SchemaNode<'description>) -> Option<String> {
        match &node.role {
            Some(Annotation::Reference(kinds)) => kinds.iter().find(|kind| self.targets(kind).is_empty()).map(|kind| format!("refers to kind `{kind}`, which no builder declares")),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) if self.tagged(tag).is_none() =>
                Some(format!("takes what the builder of variant `{tag}` returns, and no variant with that tag has one")),
            &Some(Annotation::Children { kind, .. }) if self.child(kind).is_none() => Some(format!("holds each `{kind}` by name, which takes a map of one definition among the fields of a builder")),
            _ => None,
        }
    }

    fn targets(&self, kind: &str) -> Vec<SchemaNode<'description>> {
        let own = self.builders.iter().find(|built| built.tag.map_or_else(|| built.naming(), |_| built.shared()).is_some_and(|(_, held)| held == kind));
        let child = self.child(kind).into_iter().flat_map(|child| [SchemaType::Named(child.parent), SchemaType::Handle(child.row)]);
        own.map(|built| self.returned(built)).into_iter().chain(child.map(SchemaNode::bare)).collect()
    }

    fn typed(&self, node: &SchemaNode<'description>, home: &'description str, name: &str) -> SchemaNode<'description> {
        let within = |held: &SchemaNode<'description>, word: &str| self.typed(held, home, &suffixed(name, [word]));
        match (&node.role, &node.shape) {
            (Some(Annotation::Reference(kinds)), shape) => {
                let targets = SchemaNode::union(kinds.iter().flat_map(|kind| self.targets(kind)));
                if let &SchemaType::List { non_empty, .. } = shape { SchemaNode::bare(SchemaType::List { item: targets.into(), non_empty }) } else { targets }
            }
            (Some(Annotation::Key(tag)), _) => SchemaNode::union(iter::once(SchemaNode::bare(SchemaType::String)).chain(self.tagged(tag).map(|built| self.returned(built)))),
            (Some(Annotation::Children { .. }), SchemaType::Map(item)) if let Some(row) = item.shape.named() => SchemaNode::bare(SchemaType::Map(SchemaNode::bare(SchemaType::Handle(row)).into())),
            (_, SchemaType::Named(shape)) if let Some(&Identity { kind, .. }) = self.kinds.get(shape) =>
                NEVec::try_from_vec(self.targets(kind)).map_or_else(|| SchemaNode::bare(SchemaType::Identifier(kind)), SchemaNode::union),
            (_, SchemaType::List { item, non_empty }) => SchemaNode::bare(SchemaType::List { item: within(item, "item").into(), non_empty: *non_empty }),
            (_, SchemaType::Map(item)) => {
                let linked = if let Some(Conversion::Linked { child, .. }) = self.conversion(node, &[]) { self.targets(child.kind) } else { Vec::new() };
                SchemaNode::bare(SchemaType::Map(SchemaNode::union(iter::once(within(item, "value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let is_payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
                let fields = fields.iter().map(|(&key, Field { required, node: held })| {
                    let typed = match self.identity(key, held) {
                        Some(&Identity { kind, doc, .. }) => SchemaNode { doc, ..SchemaNode::bare(SchemaType::Identifier(kind)) },
                        None => SchemaNode { doc: held.doc, ..within(held, if is_payload { "fields" } else { key }) },
                    };
                    (key, Field { required: *required, node: typed })
                });
                SchemaNode { doc: node.doc, name: Some((home, name.to_owned())), ..SchemaNode::bare(SchemaType::Record(fields.collect())) }
            }
            (_, SchemaType::Union(members)) => SchemaNode::union(members.iter().map(|member| self.typed(member, home, &variant(name, member)))),
            (_, shape) => SchemaNode::bare(shape.clone()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded<'description, T: Deserialize<'description>>(schema: &'description schemars::Schema) -> Result<T, NEVec<DeclarationError>> {
    serde_path_to_error::deserialize(schema.as_value()).map_err(|source| NEVec::new(refused(&source.path().to_string(), source.inner().to_string())))
}

fn refused(at: &str, reason: String) -> DeclarationError { DeclarationError { at: at.to_owned(), reason } }

fn settled(faults: impl Iterator<Item = DeclarationError>) -> Result<(), NEVec<DeclarationError>> { NEVec::try_from_vec(faults.collect()).map_or(Ok(()), Err) }

pub(crate) fn homed(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

pub(crate) fn function_name(source: &str) -> String { AsLowerCamelCase(homed(source).1).to_string() }

fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String { iter::once(name.to_owned()).chain(words.into_iter().map(|word| AsUpperCamelCase(word).to_string())).collect() }

fn variant(name: &str, member: &SchemaNode<'_>) -> String { suffixed(name, member.shape.record().into_iter().flatten().filter(|(_, field)| field.required).map(|(key, _)| key)) }

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
