use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::NEVec;
use zirbana_document::contract::{Fill, Role};

use crate::declaration::schema::{Field, Node, Shape};
use crate::error::CodegenError;
use crate::{python, typescript};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    Python,
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Plain<'description> {
    Word(&'description str),
    Tag(&'description str),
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
    pub(crate) word: Option<Node<'description>>,
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) owner: Option<&'description str>,
    pub(crate) root: bool,
    pub(crate) form: Option<Node<'description>>,
    signature: [Vec<usize>; 2],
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

pub(crate) struct Step<'read, 'description> {
    pub(crate) list: bool,
    pub(crate) uncalled: bool,
    pub(crate) kinds: BTreeSet<&'description str>,
    pub(crate) rows: bool,
    pub(crate) builders: Vec<Uncalled<'read, 'description>>,
    pub(crate) words: Vec<&'description str>,
    pub(crate) tags: Vec<&'description str>,
    nested: &'read [Node<'description>],
}

impl<'read, 'description> Step<'read, 'description> {
    pub(crate) fn nested(&self, read: &'read Bindings<'description>) -> Option<Self> { self.nested.iter().filter_map(|member| member.shape.item()).find_map(|item| step(read, item)) }
}

#[derive(Debug)]
pub struct Bindings<'description> {
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, Node<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    pub(crate) narrowed: BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
    keys: BTreeMap<&'description str, Node<'description>>,
    makers: BTreeMap<(&'description str, &'description str), (Module<'description>, usize)>,
}

impl Bindings<'_> {
    pub fn render(&self, language: Language) -> Result<Vec<(PathBuf, String)>, NEVec<CodegenError>> {
        match language {
            Language::TypeScript => typescript::modules(self),
            Language::Python => python::modules(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn keyed_builder<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'_>) -> Option<&'read Builder<'description>> {
    match node.role.as_ref()? {
        Role::Key { field, tag: Some(tag) } => {
            let (shape, _) = read.keys.get(*field)?.shape.named()?;
            let (module, index) = read.makers.get(&(shape, tag))?;
            read.modules.get(module)?.get(*index)
        }
        _ => None,
    }
}

pub(crate) fn exclusive<'description>(read: &Bindings<'description>, builder: &Builder<'_>, argument: &str) -> Option<&'description str> {
    let (_, node) = read.shapes.get(builder.owner?)?;
    match node.exclusive? {
        [first, second] if first == argument => Some(second),
        [first, second] if second == argument => Some(first),
        _ => None,
    }
}

pub(crate) fn requires_argument(read: &Bindings<'_>, builder: &Builder<'_>, field: &str, argument: &str) -> bool {
    builder.owner.and_then(|owner| read.shapes.get(owner))
        .and_then(|(_, node)| node.dependencies.get(field)).is_some_and(|requirements| requirements.contains(&argument))
}

pub(crate) fn alternatives<'read, 'description>(declared: &'read Node<'description>, inferred: Option<&'read Node<'description>>, referred: bool) -> impl Iterator<Item = &'read Node<'description>> {
    iter::chain((inferred.is_none() || !referred).then_some(declared), inferred)
}

pub(crate) fn valued<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role.as_ref()? {
        Role::Key { field, tag: None } => read.keys.get(*field),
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

pub(crate) fn step<'read, 'description>(read: &'read Bindings<'description>, node: &'read Node<'description>) -> Option<Step<'read, 'description>> {
    let item = node.shape.item();
    let list = item.is_some();
    let item = item.unwrap_or(node);
    match uncalled(read, node) {
        Some(builders) => (!builders.is_empty()).then_some(Step { list: false, uncalled: true, builders, kinds: BTreeSet::new(), rows: false, words: Vec::new(), tags: Vec::new(), nested: &[] }),
        None => {
            let (members, union) = match &item.shape {
                Shape::Union(members) => (members.as_slice(), true),
                _ => (slice::from_ref(item), false),
            };
            let inner = |member: &'read Node<'description>| union.then(|| member.shape.item()).flatten().unwrap_or(member);
            let mut kinds = BTreeSet::new();
            let mut rows = false;
            let mut builders = Vec::new();
            let mut words = Vec::new();
            let mut tags = Vec::new();
            members.iter().for_each(|member| {
                let shape = &inner(member).shape;
                let uncalled = uncalled(read, member);
                match shape.named() {
                    Some((name, _)) if read.attached.contains_key(name) => rows = true,
                    Some((name, _)) if let Some(kind) = read.identities.get(name) => {
                        kinds.insert(kind.word);
                    }
                    _ if uncalled.is_none() => plain(read, shape).into_iter().for_each(|held| match held {
                        Plain::Word(word) => words.push(word),
                        Plain::Tag(tag) => tags.push(tag),
                    }),
                    _ => {}
                }
                builders.extend(uncalled.into_iter().flatten());
            });
            (!kinds.is_empty() || rows || !builders.is_empty()).then_some(Step { list, uncalled: false, kinds, rows, builders, words, tags, nested: if union { members } else { &[] } })
        }
    }
}

fn plain<'description>(read: &Bindings<'description>, shape: &Shape<'description>) -> Vec<Plain<'description>> {
    match shape {
        Shape::Word(word) => vec![Plain::Word(word)],
        Shape::Record(fields) => fields.keys().next().filter(|_| fields.len() == 1).copied().map(Plain::Tag).into_iter().collect(),
        Shape::Union(members) => members.iter().flat_map(|member| plain(read, &member.shape)).collect(),
        Shape::Named { name, required: _ } => read.shapes.get(name).map_or_default(|(_, named)| plain(read, &named.shape)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) => Vec::new(),
    }
}

pub(crate) fn words<'description>(read: &Bindings<'description>, node: &Node<'description>) -> Vec<&'description str> {
    let said = plain(read, &node.shape).into_iter().filter_map(|member| match member {
        Plain::Word(word) => Some(word),
        Plain::Tag(_) => None,
    });
    said.collect()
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
    pub(crate) fn parameters(&self) -> [Vec<&RecordField<'description>>; 2] {
        let fields = placing(&self.made);
        self.signature.each_ref().map(|positions| positions.iter().map(|&position| &fields[position]).collect())
    }
}

pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod read;
pub(crate) mod schema;
