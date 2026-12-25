use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::schema::Annotation;

use crate::schema::{Root, SchemaNode, SchemaType};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) name: &'static str,
    pub(crate) identifier: fn(&str) -> String,
    pub(crate) options: Option<&'static str>,
    pub(crate) files: fn(Site<'_, '_>) -> Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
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

    pub(crate) fn children(self) -> impl Iterator<Item = Child<'description>> { self.read.children().map(|(_, child)| child).filter(move |child| homed(child.row).0 == self.module) }
}

// --- [BUILDERS]

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) argument: &'description str,
    pub(crate) node: SchemaNode<'description>,
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) module: Option<&'description str>,
    pub(crate) name: String,
    pub(crate) shape: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) record: String,
    pub(crate) fields: Vec<&'description str>,
    pub(crate) arguments: Vec<Parameter<'description>>,
    pub(crate) options: Vec<Parameter<'description>>,
    pub(crate) constants: Vec<Parameter<'description>>,
    pub(crate) declarations: Vec<(&'description str, &'description str, bool)>,
}

impl<'description> Builder<'description> {
    pub(crate) fn parameters(&self) -> impl Iterator<Item = &Parameter<'description>> { iter::chain(&self.arguments, &self.options) }

    pub(crate) fn child(&self) -> Option<Child<'description>> {
        self.parameters().find_map(|Parameter { key, node, .. }| match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) if let Some(row) = item.shape.named() =>
                Some(Child { kind, implied, field: key, row, handle: format!("{row}Handle"), builder: self.name.clone() }),
            _ => None,
        })
    }

    pub(crate) fn qualified(&self, name: &str) -> String { self.module.into_iter().chain([name]).join(".") }

    pub(crate) fn leading(&self) -> Option<&Parameter<'description>> { self.arguments.last().filter(|parameter| !parameter.node.required && parameter.node.shape == SchemaType::String) }

    pub(crate) fn naming(&self) -> Option<(&'description str, &'description str)> {
        self.parameters().find_map(|parameter| if let Some(Annotation::Kind { word, .. }) = parameter.node.role { Some((parameter.key, word)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'description str, &'description str)> {
        self.parameters().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.role { Some((parameter.key, kind)) } else { None })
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
        let alike = read.builders.iter().cartesian_product([Language::TYPESCRIPT, Language::PYTHON]).flat_map(|(built, language)| {
            let apart = built.options.iter().filter(|_| language.options.is_none());
            let joined = if built.declarations.is_empty() { language.options.filter(|_| !built.options.is_empty()) } else { Some("declarations") };
            let names = built.arguments.iter().chain(apart).map(|parameter| (language.identifier)(parameter.argument)).chain(joined.map(str::to_owned)).duplicates();
            names.map(|name| refused(built.tag.unwrap_or(built.shape), format!("gives two parameters the name `{name}` in {}", language.name))).collect::<Vec<_>>()
        });
        let names = read.shapes.iter().flat_map(|(&at, shape)| read.unresolved(shape).into_iter().map(move |name| (at, name)));
        let unresolved = names.map(|(at, name)| refused(at, format!("refers to `{name}`, which nothing declares")));
        NEVec::try_from_vec(unbuilt.into_iter().chain(repeated).chain(alike).chain(unresolved).collect()).map_or(Ok(read), Err)
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let files = self.modules().into_iter().flat_map(|module| (language.files)(Site { read: self, module, package, version }));
        files.map(|(path, source)| (path, [language.header, &source].concat())).collect()
    }

    pub(crate) fn modules(&self) -> BTreeSet<Option<&'description str>> { self.shapes.keys().map(|name| homed(name).0).chain(self.builders.iter().map(|built| built.module)).collect() }

    pub(crate) fn maker(&self, node: &SchemaNode<'_>) -> Option<&Builder<'description>> {
        self.builders.iter().find(|built| if built.node.name.is_some() { built.node.name == node.name } else { node.shape.named() == Some(built.shape) })
    }

    pub(crate) fn expanded(&self, name: &str) -> Option<SchemaNode<'description>> { self.shapes.get(name).map(|node| self.typed(node, name)) }

    pub(crate) fn returned(&self, built: &Builder<'description>) -> SchemaNode<'description> {
        built.node.name.as_ref().map_or_else(|| SchemaNode::bare(SchemaType::Named(built.shape)), |name| self.typed(&built.node, name))
    }

    pub(crate) fn accepted(&self, built: &Builder<'description>, Parameter { key, node, .. }: &Parameter<'description>) -> (SchemaNode<'description>, Option<Conversion<'description>>) {
        let typed = || self.typed(node, &suffixed(&built.record, [key]));
        match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, .. }), shape) => (SchemaNode::bare(shape.clone()), self.child(kind).map(Conversion::Children)),
            (Some(Annotation::Kind { .. }), shape) => (SchemaNode::bare(shape.clone()), None),
            (&Some(Annotation::Copied(tag)), _) if let Some(source) = self.tagged(tag) => {
                let kept = self.resolved(node).shape.record();
                let dropped = source.fields.iter().copied().filter(|field| kept.is_some_and(|kept| !kept.contains_key(field))).collect();
                (self.returned(source), Some(Conversion::Copied { tag, dropped }))
            }
            (_, SchemaType::Map(item)) => (typed(), self.linked(item)),
            _ => (typed(), iter::chain([node], node.members()).find_map(|target| self.referred(target)).map(Conversion::Sole)),
        }
    }

    fn linked(&self, item: &SchemaNode<'description>) -> Option<Conversion<'description>> {
        let shape = item.shape.named()?;
        self.shapes.get(shape)?.members().iter().filter(|member| member.role.is_none()).find_map(|member| {
            let (&tag, field) = member.shape.record()?.first_key_value()?;
            Some(Conversion::Linked { tag, shape, child: self.referred(self.shapes.get(field.shape.named()?)?)? })
        })
    }

    fn referred(&self, target: &SchemaNode<'description>) -> Option<Child<'description>> {
        match &target.role {
            Some(Annotation::Reference(kinds)) if !matches!(target.shape, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        }
    }

    fn children(&self) -> impl Iterator<Item = (&Builder<'description>, Child<'description>)> { self.builders.iter().filter_map(|built| Some((built, built.child()?))) }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.children().map(|(_, child)| child).find(|child| child.kind == kind) }

    pub(crate) fn tagged(&self, tag: &str) -> Option<&Builder<'description>> { self.builders.iter().find(|built| built.tag == Some(tag)) }

    fn resolved<'held>(&'held self, node: &'held SchemaNode<'description>) -> &'held SchemaNode<'description> { node.shape.named().and_then(|name| self.shapes.get(name)).unwrap_or(node) }

    fn identified(&self, key: &str, node: &SchemaNode<'description>) -> SchemaNode<'description> {
        let address = Some(self.resolved(node)).filter(|target| key == "id" && matches!(target.role, Some(Annotation::Kind { .. })));
        SchemaNode { required: node.required, ..address.unwrap_or(node).clone() }
    }

    fn declaration(&self, node: &SchemaNode<'description>) -> Option<(&'description str, bool)> {
        let (item, single) = if let SchemaType::List { item, .. } = &node.shape { (&**item, false) } else { (node, true) };
        item.shape.named().filter(|name| self.shapes.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, single))
    }

    fn builder(&self, shape: &'description str, node: SchemaNode<'description>) -> Result<Builder<'description>, DeclarationError> {
        let label = node.name.as_deref().unwrap_or(shape);
        let tagged = node.tagged().filter(|_| node.name.is_some()).map(|(tag, held)| {
            let record = held.shape.named().map_or_else(|| suffixed(label, ["fields"]), str::to_owned);
            (Some(tag), record, self.resolved(held))
        });
        let (tag, record, held) = tagged.filter(|(.., held)| held.shape.record().is_some()).unwrap_or_else(|| (None, label.to_owned(), &node));
        let fields = held.shape.record().ok_or_else(|| refused(shape, "has a builder and no fields".to_owned()))?;
        let (source, doc) = (tag.unwrap_or(shape), node.doc.or(held.doc));

        let positional = node.positional().unwrap_or_default();
        let parameter = |key: &'description str, field: &SchemaNode<'description>| {
            let taken = self.identified(key, field);
            Parameter { key, argument: if let Some(Annotation::Kind { part, .. }) = taken.role { part } else { key }, node: taken }
        };
        let arguments = positional.iter().map(|&key| {
            let taken = fields.get(key).map(|field| parameter(key, field));
            taken.ok_or_else(|| refused(source, format!("takes `{key}` by position and has no such field")))
        });
        let arguments = arguments.collect::<Result<Vec<_>, _>>()?;
        let declared = fields.values().filter_map(|field| self.declaration(field)).counts_by(|(target, _)| target);
        let (declarations, stated): (Vec<_>, Vec<Parameter<'_>>) = fields.iter().filter(|(key, _)| !positional.contains(key)).partition_map(|(&key, field)| match self.declaration(field) {
            Some((target, single)) if declared.get(target) == Some(&1) => Either::Left((key, target, single)),
            _ => Either::Right(parameter(key, field)),
        });
        let (constants, options) = stated.into_iter().partition(|option| option.node.role == Some(Annotation::Version));
        let (fields, node) = (fields.keys().copied().collect(), SchemaNode { doc, ..node });
        Ok(Builder { module: homed(source).0, name: function_name(source), shape, tag, node, record, fields, arguments, options, constants, declarations })
    }

    fn unresolved(&self, node: &SchemaNode<'description>) -> Vec<&'description str> {
        let is_missing = |kind: &&'description str| self.targets(kind).is_empty();
        let own = match &node.role {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(is_missing),
            &Some(Annotation::Children { kind, .. }) => Some(kind).filter(is_missing),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(tag).filter(|name| self.tagged(name).is_none()),
            _ => node.shape.named().filter(|name| !self.shapes.contains_key(name)),
        };
        own.into_iter().chain(node.children().into_iter().flat_map(|child| self.unresolved(child))).collect()
    }

    fn targets(&self, kind: &str) -> Vec<SchemaNode<'description>> {
        let own = self.builders.iter().filter(|built| built.shared().or_else(|| built.naming().filter(|_| built.tag.is_none())).is_some_and(|(_, held)| held == kind));
        let parts = self.children().filter(|(_, child)| child.kind == kind).flat_map(|(built, child)| [self.returned(built), SchemaNode::bare(SchemaType::Handle(child.handle))]);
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
            (_, SchemaType::Named(_)) if let Some(Annotation::Kind { word, .. }) = self.resolved(node).role =>
                NEVec::try_from_vec(self.targets(word)).map_or_else(|| SchemaNode::bare(SchemaType::Identifier(word)), SchemaNode::union),
            (_, SchemaType::Map(item)) => {
                let linked = if let Some(Conversion::Linked { child, .. }) = self.linked(item) { self.targets(child.kind) } else { Vec::new() };
                SchemaNode::bare(SchemaType::Map(SchemaNode::union(iter::once(within(item, "value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let is_payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
                let fields = fields.iter().map(|(&key, field)| {
                    let held = self.identified(key, field);
                    (key, SchemaNode { doc: held.doc, required: held.required, ..within(&held, if is_payload { "fields" } else { key }) })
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
