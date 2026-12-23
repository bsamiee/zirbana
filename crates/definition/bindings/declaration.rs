use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use zirbana::contract::{Fill, Role};

use crate::declaration::schema::{Field, Node, Shape};
use crate::{Artifact, DeclarationError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Language {
    TypeScript,
    Python,
}

impl Language {
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::TypeScript => "// --- [DECLARATIONS] -------------------------------------------------------------------\n\n",
            Self::Python => "# --- [DECLARATIONS] --------------------------------------------------------------------\n\n",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions<'version> {
    pub version: Option<&'version str>,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const KERNEL: &str = "_kernel";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Module<'description> {
    pub(crate) package: &'description str,
    pub(crate) segments: Vec<&'description str>,
}

impl<'description> Module<'description> {
    pub(crate) fn vendor(&self) -> Option<&'description str> { self.segments.last().copied() }

    pub(crate) fn last(&self) -> &'description str { self.vendor().unwrap_or(self.package) }
}

impl<'description> From<&'description str> for Module<'description> {
    fn from(value: &'description str) -> Self {
        match value.split_once('/') {
            Some((package, rest)) => Self { package, segments: rest.split('/').collect() },
            None => Self { package: value, segments: Vec::new() },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Name { word: &'description str, part: &'description str },
    Argument,
    Option,
    Kernel(Fill),
}

#[derive(Debug)]
pub(crate) enum Made<'description> {
    Word(&'description str),
    Record { tag: Option<Tag<'description>>, fields: Vec<RecordField<'description>> },
}

#[derive(Debug, Clone)]
pub(crate) struct RecordField<'description> {
    pub(crate) key: &'description str,
    pub(crate) field: Field<'description>,
    pub(crate) kind: ParameterKind<'description>,
    pub(crate) step: Option<Step<'description>>,
    pub(crate) project: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Naming<'made, 'description> {
    pub(crate) entry: &'made RecordField<'description>,
    pub(crate) word: &'description str,
    pub(crate) part: &'description str,
}

#[derive(Debug)]
pub(crate) struct Tag<'description> {
    pub(crate) key: &'description str,
    pub(crate) word: Option<Box<Node<'description>>>,
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) owner: Option<&'description str>,
    pub(crate) root: bool,
    pub(crate) form: Option<Node<'description>>,
    pub(crate) made: Made<'description>,
    pub(crate) keyed: Vec<Keyed<'description>>,
    pub(crate) attached: Vec<Attach<'description>>,
}

#[derive(Debug)]
pub(crate) struct Keyed<'description> {
    pub(crate) field: &'description str,
    pub(crate) by: &'description str,
    pub(crate) paths: Vec<Vec<Option<&'description str>>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Uncalled<'read, 'description> {
    pub(crate) word: &'description str,
    pub(crate) module: &'read Module<'description>,
    pub(crate) builder: &'read Builder<'description>,
}

#[derive(Debug)]
pub(crate) struct Attach<'description> {
    pub(crate) field: &'description str,
    pub(crate) shape: &'description str,
    pub(crate) row: &'description str,
    pub(crate) identity: &'description str,
    pub(crate) name: &'description str,
}

#[derive(Debug)]
pub(crate) struct Kind<'description> {
    pub(crate) word: &'description str,
    pub(crate) shape: &'description str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Constructor<'description> {
    pub(crate) word: &'description str,
    pub(crate) module: Module<'description>,
    pub(crate) name: &'description str,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Step<'description> {
    pub(crate) uncalled: bool,
    pub(crate) kinds: BTreeSet<&'description str>,
    pub(crate) rows: bool,
    pub(crate) builders: Vec<Constructor<'description>>,
    pub(crate) words: Vec<&'description str>,
    pub(crate) tags: Vec<&'description str>,
    pub(crate) nested: Option<Box<Self>>,
}

impl<'description> Step<'description> {
    fn active(&self) -> bool { !self.kinds.is_empty() || self.rows || !self.builders.is_empty() || self.nested.as_deref().is_some_and(Self::active) }

    fn populated(&self) -> bool { self.active() || !self.words.is_empty() || !self.tags.is_empty() || self.nested.as_deref().is_some_and(Self::populated) }

    fn push_word(&mut self, word: &'description str) {
        if !self.words.contains(&word) {
            self.words.push(word);
        }
    }

    fn push_tag(&mut self, tag: &'description str) {
        if !self.tags.contains(&tag) {
            self.tags.push(tag);
        }
    }

    fn push_builder(&mut self, candidate: Constructor<'description>) {
        if !self.builders.contains(&candidate) {
            self.builders.push(candidate);
        }
    }

    fn joined(mut self, other: Self) -> Self {
        self.kinds.extend(other.kinds);
        other.builders.into_iter().for_each(|candidate| self.push_builder(candidate));
        other.words.into_iter().for_each(|word| self.push_word(word));
        other.tags.into_iter().for_each(|tag| self.push_tag(tag));
        self.rows |= other.rows;
        self.uncalled &= other.uncalled;
        self.nested = match (self.nested, other.nested) {
            (Some(first), Some(second)) => Some(Box::new(first.joined(*second))),
            (first, second) => first.or(second),
        };
        self
    }
}

impl<'description> From<Uncalled<'_, 'description>> for Constructor<'description> {
    fn from(held: Uncalled<'_, 'description>) -> Self { Self { word: held.word, module: held.module.clone(), name: held.builder.name } }
}

#[derive(Debug)]
pub struct Bindings<'description> {
    title: &'description str,
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, Node<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    pub(crate) narrowed: BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
    keys: BTreeMap<usize, (Node<'description>, Option<&'description str>)>,
    makers: BTreeMap<(&'description str, &'description str), (Module<'description>, usize)>,
}

impl<'description> Bindings<'description> {
    #[must_use]
    pub const fn title(&self) -> &'description str { self.title }

    pub fn shape_names(&self) -> impl Iterator<Item = &'description str> { self.shapes.keys().copied() }

    pub fn builder_names(&self) -> impl Iterator<Item = &'description str> { self.modules.values().flatten().map(|builder| builder.name) }

    pub fn render(&self, language: Language, options: &RenderOptions<'_>) -> Result<Vec<Artifact>, NEVec<DeclarationError>> {
        match language {
            Language::TypeScript => typescript::modules(self),
            Language::Python => python::modules(self, options.version.unwrap_or(env!("CARGO_PKG_VERSION"))),
        }
        .map(|files| files.into_iter().map(|(path, source)| Artifact { path, source }).collect())
    }

    pub fn render_all(&self, languages: impl IntoIterator<Item = Language>, options: &RenderOptions<'_>) -> Result<Vec<(Language, Vec<Artifact>)>, NEVec<DeclarationError>> {
        languages
            .into_iter()
            .map(|language| match self.render(language, options) {
                Ok(files) => validated::Validated::Good((language, files)),
                Err(faults) => validated::Validated::Fail(faults),
            })
            .collect::<validated::Validated<Vec<_>, _>>()
            .ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn keyed_builder<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'_>) -> Option<&'read Builder<'description>> {
    match node.role.as_ref()? {
        Role::Key { field: _, tag: Some(tag) } => {
            let (shape, _) = read.keys.get(&node.key?)?.0.shape.named()?;
            let (module, index) = read.makers.get(&(shape, tag))?;
            read.modules.get(module)?.get(*index)
        }
        _ => None,
    }
}

fn constraint_nodes<'read>(read: &'read Bindings<'_>, builder: &'read Builder<'_>) -> impl Iterator<Item = &'read Node<'read>> {
    let shaped = builder.owner.and_then(|owner| read.shapes.get(owner)).map(|(_, node)| node);
    let inline = match (&builder.made, &builder.form) {
        (Made::Record { tag: Some(Tag { key, word: _ }), fields: _ }, Some(form)) => form.shape.record().and_then(|fields| fields.get(key)).map(|field| &field.node),
        (Made::Record { tag: None, fields: _ }, Some(form)) => Some(form),
        (Made::Word(_), _) | (Made::Record { tag: _, fields: _ }, None) => None,
    };
    iter::chain(shaped, inline)
}

pub(crate) fn exclusive<'read>(read: &'read Bindings<'_>, builder: &'read Builder<'_>, argument: &str) -> Option<&'read str> {
    constraint_nodes(read, builder)
        .flat_map(|node| &node.exclusive)
        .filter(|fields| fields.len() == 2 && fields.contains(argument))
        .find_map(|fields| fields.iter().copied().find(|field| *field != argument))
}

pub(crate) fn requires_argument(read: &Bindings<'_>, builder: &Builder<'_>, field: &str, argument: &str) -> bool {
    constraint_nodes(read, builder).any(|node| node.dependencies.get(field).is_some_and(|requirements| requirements.contains(&argument)))
}

pub(crate) fn alternatives<'read, 'description>(declared: &'read Node<'description>, inferred: Option<&'read Node<'description>>, referred: bool) -> impl Iterator<Item = &'read Node<'description>> {
    iter::chain((inferred.is_none() || !referred).then_some(declared), inferred)
}

pub(crate) fn valued<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role.as_ref()? {
        Role::Key { field: _, tag: None } => read.keys.get(&node.key?).map(|(values, _)| values),
        Role::Key { field: _, tag: Some(_) } => keyed_builder(read, node)?.form.as_ref(),
        Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_) => None,
    }
}

pub(crate) fn projected_map<'description>(read: &Bindings<'description>, node: &Node<'description>) -> BTreeSet<&'description str> {
    fn collect<'description>(read: &Bindings<'description>, shape: &Shape<'description>, seen: &mut BTreeSet<&'description str>, attached: &mut BTreeSet<&'description str>) {
        match shape {
            Shape::Named { name, .. } if read.attached.contains_key(name) => {
                attached.insert(name);
            }
            Shape::Named { name, .. } if seen.insert(name) => {
                read.shapes.get(name).iter().for_each(|(_, node)| collect(read, &node.shape, seen, attached));
            }
            Shape::Union(members) => members.iter().for_each(|member| collect(read, &member.shape, seen, attached)),
            _ => {}
        }
    }

    let mut attached = BTreeSet::new();
    node.shape.map_value().into_iter().for_each(|item| collect(read, &item.shape, &mut BTreeSet::new(), &mut attached));
    attached
}

pub(crate) fn lines<'node>(node: &'node Node<'_>) -> Vec<Cow<'node, str>> { node.doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

fn step<'description>(read: &Bindings<'description>, node: &Node<'description>) -> Option<Step<'description>> {
    fn collect<'description>(read: &Bindings<'description>, node: &Node<'description>, seen: &mut BTreeSet<&'description str>, out: &mut Step<'description>) {
        if let Some(builders) = uncalled(read, node) {
            builders.into_iter().map(Constructor::from).for_each(|candidate| out.push_builder(candidate));
            return;
        }
        match &node.shape {
            Shape::Named { name, required: _ } if read.attached.contains_key(name) => out.rows = true,
            Shape::Named { name, required: _ } if let Some(kind) = read.identities.get(name) => {
                out.kinds.insert(kind.word);
            }
            Shape::Named { name, required: _ }
                if !seen.contains(name)
                    && let Some((_, target)) = read.shapes.get(name) =>
            {
                seen.insert(*name);
                collect(read, target, seen, out);
                seen.remove(name);
            }
            Shape::Union(members) => members.iter().for_each(|member| collect(read, member, seen, out)),
            Shape::List { item, non_empty: _ } => {
                let mut child = Step::default();
                collect(read, item, seen, &mut child);
                if child.populated() {
                    out.nested = Some(match out.nested.take() {
                        Some(existing) => Box::new(existing.joined(child)),
                        None => Box::new(child),
                    });
                }
            }
            Shape::Word(word) => out.push_word(word),
            Shape::Record(fields) =>
                if let Some(tag) = fields.keys().next().filter(|_| fields.len() == 1) {
                    out.push_tag(tag);
                },
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Map(_) | Shape::Named { name: _, required: _ } => {}
        }
    }

    if let Some(builders) = uncalled(read, node) {
        return (!builders.is_empty()).then(|| Step { uncalled: true, builders: builders.into_iter().map(Constructor::from).collect(), ..Step::default() });
    }
    let mut found = Step::default();
    collect(read, node, &mut BTreeSet::new(), &mut found);
    found.active().then_some(found)
}

pub(crate) fn words<'description>(read: &Bindings<'description>, node: &Node<'description>) -> Vec<&'description str> {
    fn collect<'description>(read: &Bindings<'description>, node: &Node<'description>, seen: &mut BTreeSet<&'description str>, words: &mut Vec<&'description str>) {
        match &node.shape {
            Shape::Word(word) => words.push(word),
            Shape::Union(members) => members.iter().for_each(|member| collect(read, member, seen, words)),
            Shape::Named { name, .. }
                if seen.insert(name)
                    && let Some((_, named)) = read.shapes.get(name) =>
                collect(read, named, seen, words),
            _ => {}
        }
    }
    let mut words = Vec::new();
    collect(read, node, &mut BTreeSet::new(), &mut words);
    words
}

pub(crate) fn uncalled<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'description>) -> Option<Vec<Uncalled<'read, 'description>>> {
    let shape = match node.role.as_ref()? {
        Role::Uncalled(shape) => Some(*shape),
        Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Key { .. } | Role::Attach(_) => None,
    }?;
    let made = |word: &'description str| {
        let (module, index) = read.makers.get(&(shape, word))?;
        let (home, builders) = read.modules.get_key_value(module)?;
        builders.get(*index).map(|builder| Uncalled { word, module: home, builder })
    };
    Some(words(read, node).into_iter().filter_map(made).collect())
}

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

pub(crate) fn placing<'made, 'description>(made: &'made Made<'description>) -> &'made [RecordField<'description>] {
    match made {
        Made::Word(_) => &[],
        Made::Record { tag: _, fields } => fields,
    }
}

pub(crate) fn naming<'made, 'description>(made: &'made Made<'description>) -> Option<Naming<'made, 'description>> {
    placing(made).iter().find_map(|entry| match entry.kind {
        ParameterKind::Name { word, part } => Some(Naming { entry, word, part }),
        ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => None,
    })
}

impl<'description> Builder<'description> {
    pub(crate) fn arguments(&self) -> impl Iterator<Item = &RecordField<'description>> {
        placing(&self.made).iter().filter(|entry| matches!(entry.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &RecordField<'description>> { placing(&self.made).iter().filter(|entry| matches!(entry.kind, ParameterKind::Option)) }
}

pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod compile;
mod python;
mod schema;
mod typescript;
