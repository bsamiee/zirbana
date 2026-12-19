use core::slice;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_document::{Fill, Role};

use crate::schema::{Field, Node, Shape};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Count {
    One,
    List,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Taken {
    Uncalled,
    Thing,
    Row,
    Among,
}

#[derive(Debug, Clone, Copy)]
enum Stand<'read, 'description> {
    Thing(&'read Kind<'description>),
    Row,
}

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
    pub(crate) item: &'read Node<'description>,
    pub(crate) count: Count,
    pub(crate) taken: Taken,
    pub(crate) kinds: BTreeMap<&'description str, &'read Kind<'description>>,
    pub(crate) rows: bool,
    pub(crate) builders: Vec<Uncalled<'read, 'description>>,
    pub(crate) words: Vec<&'description str>,
    pub(crate) tags: Vec<&'description str>,
    pub(crate) listed: bool,
}

impl<'read, 'description> Step<'read, 'description> {
    pub(crate) fn nested(&self, read: &'read Description<'description>) -> Option<Self> {
        self.listed.then_some(())?;
        read::members(self.item).iter().find_map(|member| match &member.shape {
            Shape::List { item: inner, non_empty: _ } => step(read, inner),
            Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named { name: _, required: _ } => None,
        })
    }
}

#[derive(Debug)]
pub struct Description<'description> {
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, Node<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    pub(crate) narrowed: BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
    keys: BTreeMap<&'description str, Node<'description>>,
    makers: BTreeMap<(&'description str, &'description str), (Module<'description>, usize)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn keyed_builder<'read, 'description>(read: &'read Description<'description>, node: &Node<'_>) -> Option<&'read Builder<'description>> {
    match node.role.as_ref()? {
        Role::Key { field, tag: Some(tag) } => {
            let (shape, _) = read.keys.get(*field)?.shape.named()?;
            let (module, index) = read.makers.get(&(shape, tag))?;
            read.modules.get(module)?.get(*index)
        }
        _ => None,
    }
}

pub(crate) fn exclusive<'description>(read: &Description<'description>, builder: &Builder<'_>, argument: &str) -> Option<&'description str> {
    let (_, node) = read.shapes.get(builder.owner?)?;
    match node.exclusive? {
        [first, second] if first == argument => Some(second),
        [first, second] if second == argument => Some(first),
        _ => None,
    }
}

pub(crate) fn valued<'read, 'description>(read: &'read Description<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role.as_ref()? {
        Role::Key { field, tag: None } => read.keys.get(*field),
        Role::Key { field: _, tag: Some(_) } => keyed_builder(read, node)?.form.as_ref(),
        Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_) => None,
    }
}

pub(crate) fn lines<'node>(node: &'node Node<'_>) -> Vec<Cow<'node, str>> { node.doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

pub(crate) fn step<'read, 'description>(read: &'read Description<'description>, node: &'read Node<'description>) -> Option<Step<'read, 'description>> {
    let stand = |shape: &Shape<'description>| match shape {
        Shape::Named { name, required: _ } => read.attached.get(*name).map(|_| Stand::Row).or_else(|| read.identities.get(*name).map(Stand::Thing)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) => None,
    };
    let (item, count) = match &node.shape {
        Shape::List { item, non_empty: _ } => (&**item, Count::List),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named { name: _, required: _ } =>
            (node, Count::One),
    };
    let called = uncalled(read, node);
    let (members, united) = match &item.shape {
        Shape::Union(members) => (members.as_slice(), true),
        Shape::Null
        | Shape::String
        | Shape::Integer
        | Shape::Boolean
        | Shape::Word(_)
        | Shape::List { item: _, non_empty: _ }
        | Shape::Map(_)
        | Shape::Record(_)
        | Shape::Named { name: _, required: _ } => (slice::from_ref(item), false),
    };
    let (members, united) = if called.is_some() { (&[][..], false) } else { (members, united) };
    let each = |member: &'read Node<'description>| match &member.shape {
        Shape::List { item: inner, non_empty: _ } if united => &inner.shape,
        shape @ (Shape::Null
        | Shape::String
        | Shape::Integer
        | Shape::Boolean
        | Shape::Word(_)
        | Shape::List { item: _, non_empty: _ }
        | Shape::Map(_)
        | Shape::Record(_)
        | Shape::Union(_)
        | Shape::Named { name: _, required: _ }) => shape,
    };
    let stood = members.iter().map(|member| (member, stand(each(member)))).collect::<Vec<_>>();
    let kinds = stood.iter().filter_map(|(_, held)| match held {
        Some(Stand::Thing(kind)) => Some((kind.word, *kind)),
        Some(Stand::Row) | None => None,
    });
    let kinds = kinds.collect::<BTreeMap<_, _>>();
    let rows = stood.iter().any(|(_, held)| matches!(held, Some(Stand::Row)));
    let taken = match (&called, united, rows) {
        (Some(_), _, _) => Taken::Uncalled,
        (None, true, _) => Taken::Among,
        (None, false, true) => Taken::Row,
        (None, false, false) => Taken::Thing,
    };
    let builders = called.unwrap_or_else(|| members.iter().filter_map(|member| uncalled(read, member)).flatten().collect());
    let unheld = stood.iter().filter(|(member, held)| held.is_none() && uncalled(read, member).is_none());
    let (words, tags): (Vec<_>, Vec<_>) = unheld.flat_map(|(member, _)| plain(read, each(member))).partition(|said| matches!(said, Plain::Word(_)));
    let spelled = |said: Plain<'description>| match said {
        Plain::Word(spelled) | Plain::Tag(spelled) => spelled,
    };
    let listed = united && members.iter().any(|member| matches!(member.shape, Shape::List { item: _, non_empty: _ }));
    let (words, tags) = (words.into_iter().map(spelled).collect(), tags.into_iter().map(spelled).collect());
    (!kinds.is_empty() || rows || !builders.is_empty()).then_some(Step { item, count, taken, kinds, rows, builders, words, tags, listed })
}

fn plain<'description>(read: &Description<'description>, shape: &Shape<'description>) -> Vec<Plain<'description>> {
    match shape {
        Shape::Word(word) => vec![Plain::Word(word)],
        Shape::Record(fields) => fields.keys().next().filter(|_| fields.len() == 1).copied().map(Plain::Tag).into_iter().collect(),
        Shape::Union(members) => members.iter().flat_map(|member| plain(read, &member.shape)).collect(),
        Shape::Named { name, required: _ } => read.shapes.get(name).map_or_default(|(_, named)| plain(read, &named.shape)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) => Vec::new(),
    }
}

pub(crate) fn words<'description>(read: &Description<'description>, node: &Node<'description>) -> Vec<&'description str> {
    let said = plain(read, &node.shape).into_iter().filter_map(|member| match member {
        Plain::Word(word) => Some(word),
        Plain::Tag(_) => None,
    });
    said.collect()
}

pub(crate) fn uncalled<'read, 'description>(read: &'read Description<'description>, node: &Node<'description>) -> Option<Vec<Uncalled<'read, 'description>>> {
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

pub(crate) fn passed<'made, 'description>(made: &'made Made<'description>) -> [Vec<&'made RecordField<'description>>; 2] {
    placing(made).iter().filter(|entry| !matches!(entry.kind, ParameterKind::Kernel(_))).partition::<Vec<_>, _>(|entry| !matches!(entry.kind, ParameterKind::Option)).into()
}

pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod read;
