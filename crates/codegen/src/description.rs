mod read;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use crate::schema::{Field, Fill, Node, Role, Shape};

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Name(&'description str),
    Argument,
    Option,
    Kernel(Fill),
}

#[derive(Debug)]
pub(crate) enum Made<'description> {
    Word(&'description str),
    Record { tag: Option<Tag<'description>>, fields: Vec<(&'description str, Field<'description>, ParameterKind<'description>)> },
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
    pub(crate) form: Option<Node<'description>>,
    pub(crate) made: Made<'description>,
    pub(crate) keyed: Vec<(&'description str, &'description str, Vec<Vec<Option<&'description str>>>)>,
    pub(crate) attached: Vec<(&'description str, Attach<'description>)>,
}

#[derive(Debug)]
pub(crate) struct Attach<'description> {
    pub(crate) shape: &'description str,
    pub(crate) row: &'description str,
    pub(crate) identity: &'description str,
    pub(crate) name: &'description str,
}

#[derive(Debug)]
pub(crate) struct Kind<'description> {
    pub(crate) word: &'description str,
    pub(crate) shape: &'description str,
    pub(crate) field: &'description str,
    pub(crate) tags: BTreeSet<&'description str>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Count {
    One,
    List,
    NonEmpty,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Stand<'read> {
    Thing(&'read Kind<'read>),
    Row,
}

pub(crate) type Uncalled<'read, 'description> = (&'description str, &'description str, &'read Builder<'description>);

pub(crate) enum Held<'read, 'description> {
    Alone(Stand<'read>),
    Among(Vec<Stand<'read>>, Vec<Uncalled<'read, 'description>>),
}

pub(crate) enum Step<'read, 'description> {
    Refer(Held<'read, 'description>, Count),
    Uncalled(Vec<Uncalled<'read, 'description>>),
}

#[derive(Debug)]
pub(crate) struct Description<'description> {
    pub(crate) root: &'description str,
    pub(crate) shapes: BTreeMap<&'description str, (&'description str, Node<'description>)>,
    pub(crate) modules: BTreeMap<&'description str, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    keys: BTreeMap<&'description str, Node<'description>>,
}

pub(crate) fn valued<'read, 'description>(read: &'read Description<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role {
        Some(Role::Key(by)) => read.keys.get(by),
        Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
    }
}

pub(crate) fn step<'read, 'description>(read: &'read Description<'description>, node: &Node<'description>) -> Option<Step<'read, 'description>> {
    let stand = |member: &Shape<'_>| match member {
        Shape::Named(name) =>
            if read.attached.contains_key(*name) {
                Some(Stand::Row)
            } else {
                read.identities.get(*name).map(Stand::Thing)
            },
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) => None,
    };
    let (each, count) = match &node.shape {
        Shape::List { item, non_empty } => (&item.shape, if *non_empty { Count::NonEmpty } else { Count::List }),
        shape @ (Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named(_)) => (shape, Count::One),
    };
    let held = match each {
        Shape::Union(members) => {
            let (rows, things): (Vec<_>, Vec<_>) = members.iter().filter_map(|member| stand(&member.shape)).partition(|stand| matches!(stand, Stand::Row));
            let words = members.iter().filter_map(|member| uncalled(read, member)).flatten().collect::<Vec<_>>();
            let stands = iter::chain(rows, things).collect::<Vec<_>>();
            (!stands.is_empty() || !words.is_empty()).then_some(Held::Among(stands, words))
        }
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) =>
            stand(each).map(Held::Alone),
    };
    uncalled(read, node).map(Step::Uncalled).or_else(|| held.map(|held| Step::Refer(held, count)))
}

fn words<'description>(read: &Description<'description>, node: &Node<'description>) -> Vec<&'description str> {
    match &node.shape {
        Shape::Word(word) => vec![*word],
        Shape::Union(members) => members.iter().flat_map(|member| words(read, member)).collect(),
        Shape::Named(name) => read.shapes.get(name).map_or_else(Vec::new, |(_, named)| words(read, named)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => Vec::new(),
    }
}

pub(crate) fn uncalled<'read, 'description>(read: &'read Description<'description>, node: &Node<'description>) -> Option<Vec<Uncalled<'read, 'description>>> {
    let Some(Role::Uncalled(shape)) = node.role else { return None };
    let makes = |builder: &Builder<'_>, word: &str| match &builder.made {
        Made::Word(made) => *made == word,
        Made::Record { tag: Some(Tag { key, word: _ }), fields: _ } => *key == word,
        Made::Record { tag: None, fields: _ } => false,
    };
    let builders = read.modules.iter().flat_map(|(module, builders)| builders.iter().filter(move |builder| builder.shape == shape).map(move |builder| (*module, builder)));
    Some(words(read, node).into_iter().filter_map(|word| builders.clone().find(|(_, builder)| makes(builder, word)).map(|(module, builder)| (word, module, builder))).collect())
}

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

pub(crate) fn repeated<Item>(items: impl IntoIterator<Item = (Item, String)>) -> Option<Item> {
    let mut seen = BTreeSet::from(["_kernel".to_owned()]);
    items.into_iter().find_map(|(item, name)| (!seen.insert(name)).then_some(item))
}

pub(crate) fn placing<'made, 'description>(made: &'made Made<'description>) -> &'made [(&'description str, Field<'description>, ParameterKind<'description>)] {
    match made {
        Made::Word(_) => &[],
        Made::Record { tag: _, fields } => fields,
    }
}

pub(crate) fn naming<'made, 'description>(made: &'made Made<'description>) -> Option<(&'description str, &'made Field<'description>, &'description str)> {
    placing(made).iter().find_map(|(field, placed, place)| match place {
        ParameterKind::Name(word) => Some((*field, placed, *word)),
        ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => None,
    })
}

pub(crate) fn passed<'made, 'description>(made: &'made Made<'description>) -> [Vec<&'made (&'description str, Field<'description>, ParameterKind<'description>)>; 2] {
    placing(made).iter().filter(|(_, _, place)| !matches!(place, ParameterKind::Kernel(_))).partition::<Vec<_>, _>(|(_, _, place)| !matches!(place, ParameterKind::Option)).into()
}

pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}
