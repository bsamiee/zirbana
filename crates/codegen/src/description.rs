//! The interface description as every generator reads it: each named shape as a type, each builder with where each field of its shape takes its value from,
//! and each identity with the shape of the things of its kind.

mod read;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use crate::schema::{Field, Fill, Node, Role, Shape};

/// Where one field of a builder takes its value from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    /// The first arguments, in call order: the name of what the builder makes, which its identity of this kind holds.
    Name(&'description str),
    /// An argument, in call order.
    Argument,
    /// A key of the one options object that follows the arguments.
    Option,
    /// A value of the kernel.
    Kernel(Fill),
}

/// What a builder returns.
#[derive(Debug)]
pub(crate) enum Made<'description> {
    /// A form that takes no field, as its word.
    Word(&'description str),
    /// A record of each placed field, the arguments first in call order, under the tag of a form with fields where it is one.
    Record { tag: Option<Tag<'description>>, fields: Vec<(&'description str, Field<'description>, ParameterKind<'description>)> },
}

/// The one key a form with fields is tagged by.
#[derive(Debug)]
pub(crate) struct Tag<'description> {
    pub(crate) key: &'description str,
    /// The form with no field that holds that key as its word, which the builder returns where its one argument and every option are absent, where one
    /// does: in the union of the form it tags, or in another shape whose builder of that word shares its name and module.
    pub(crate) word: Option<Node<'description>>,
}

/// One builder, its text borrowed from the description.
#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    /// The named shape of the value it returns.
    pub(crate) shape: &'description str,
    /// The form with fields of that shape's union it makes, where it makes one.
    pub(crate) form: Option<Node<'description>>,
    pub(crate) made: Made<'description>,
    /// Each run of values below one field of its record it prints as keys of one of its fields: the field above them, the field whose keys it prints,
    /// and the steps from the field above to each value, a key of a record or each value of a map, a keyed map's own values last.
    pub(crate) keyed: Vec<(&'description str, &'description str, Vec<Vec<Option<&'description str>>>)>,
    /// Each map of its record it attaches a reference to each value of, with that reference.
    pub(crate) attached: Vec<(&'description str, Attach<'description>)>,
}

/// A reference a builder attaches to each value of a map of its record, of its own identity and the value's key.
#[derive(Debug)]
pub(crate) struct Attach<'description> {
    /// Named shape of the reference.
    pub(crate) shape: &'description str,
    /// Named shape of each value it is attached to.
    pub(crate) row: &'description str,
    /// Field of the reference the builder's identity fills.
    pub(crate) identity: &'description str,
    /// Field of the reference each key fills.
    pub(crate) name: &'description str,
}

/// A kind of thing a document declares, as an identity shape holds it.
#[derive(Debug)]
pub(crate) struct Kind<'description> {
    /// Word that opens each identity of this kind.
    pub(crate) word: &'description str,
    /// Named shape of the things of this kind, which a reference to one takes.
    pub(crate) shape: &'description str,
    /// Field of that shape that holds its identity.
    pub(crate) field: &'description str,
    /// Each tag a builder of those things holds the field under, by its vendor: none where no builder tags them.
    pub(crate) tags: BTreeSet<&'description str>,
}

/// How many things a field that refers to things holds.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Count {
    One,
    List,
    /// A list of at least one.
    NonEmpty,
}

/// What a writer passes in place of a value a document prints.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Stand<'read> {
    /// A thing of this kind, whose identity field is printed.
    Thing(&'read Kind<'read>),
    /// A row a builder returned, whose attached reference is printed.
    Row,
}

/// A builder a field takes uncalled, with the word of the field it prints and the module that exports it.
pub(crate) type Uncalled<'read, 'description> = (&'description str, &'description str, &'read Builder<'description>);

/// Which values of a field stand for what a document prints.
pub(crate) enum Held<'read, 'description> {
    /// Each value.
    Alone(Stand<'read>),
    /// Each value that is one of these, rows first, or one of these builders passed uncalled, beside values of a union printed whole, each item of a
    /// list among them printed alike.
    Among(Vec<Stand<'read>>, Vec<Uncalled<'read, 'description>>),
}

/// What a builder prints of a field a writer passes: the step each language's kernel takes for it, which refuses a value no builder of its kind returned.
pub(crate) enum Step<'read, 'description> {
    /// The thing or the row each value stands for, alone or beside values of a union printed whole, and how many the field holds.
    Refer(Held<'read, 'description>, Count),
    /// The word of the builder passed uncalled, one of these, each with the module that exports it.
    Uncalled(Vec<Uncalled<'read, 'description>>),
}

/// The description as each generator reads it.
#[derive(Debug)]
pub(crate) struct Description<'description> {
    /// Title of the root shape, the document a definition declares, whose Python builder returns the kernel's `Declared`, the type the runner finds it by.
    pub(crate) root: &'description str,
    /// Each named shape but an identity, the root under its title, with the module that exports it: the module of its builder, else the first module.
    pub(crate) shapes: BTreeMap<&'description str, (&'description str, Node<'description>)>,
    /// Each module, with the builders it exports.
    pub(crate) modules: BTreeMap<&'description str, Vec<Builder<'description>>>,
    /// Each identity shape, by its name.
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    /// Each shape a builder attaches to the values of a map of its record, by its name, with the named shape of those values, which a field taking it takes.
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    /// Each field a key role names, with the shape of each value of its map, which a writer passes in the map marked with that role.
    keys: BTreeMap<&'description str, Node<'description>>,
}

/// The shape of each value a writer passes in the map `node` where a key role marks it, the shape of the values of the field that role names, which a
/// builder prints as their keys: none where no key role marks it.
pub(crate) fn valued<'read, 'description>(read: &'read Description<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role {
        Some(Role::Key(by)) => read.keys.get(by),
        Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
    }
}

/// The step a builder takes for a field of `node`: the word of each builder it takes uncalled, else what it refers to, alone, as the item of a list, or
/// beside values of a union printed whole, rows first, and each builder a member of that union takes uncalled, and how many it holds, none where it
/// prints the value a writer passes as passed.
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

/// Each word `node` admits, through unions and named shapes, none of which holds itself once `read` refused each that does.
fn words<'description>(read: &Description<'description>, node: &Node<'description>) -> Vec<&'description str> {
    match &node.shape {
        Shape::Word(word) => vec![*word],
        Shape::Union(members) => members.iter().flat_map(|member| words(read, member)).collect(),
        Shape::Named(name) => read.shapes.get(name).map_or_else(Vec::new, |(_, named)| words(read, named)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => Vec::new(),
    }
}

/// The builders a field `node` takes uncalled, where an uncalled role marks it, each with the word of the field it prints and the module that exports
/// it, in the order the field holds its words: none where no uncalled role marks it, and each word no builder of that role's shape makes left out.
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

/// Whether `name` is a JavaScript identifier of ASCII alone, which a key or a member access writes bare.
pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

/// The first item whose name an item before it holds, or the kernel's, under which each module of every language imports it: none where each is alone.
pub(crate) fn repeated<Item>(items: impl IntoIterator<Item = (Item, String)>) -> Option<Item> {
    let mut seen = BTreeSet::from(["_kernel".to_owned()]);
    items.into_iter().find_map(|(item, name)| (!seen.insert(name)).then_some(item))
}

/// The fields a builder places, in call order: none where it makes a word.
pub(crate) fn placing<'made, 'description>(made: &'made Made<'description>) -> &'made [(&'description str, Field<'description>, ParameterKind<'description>)] {
    match made {
        Made::Word(_) => &[],
        Made::Record { tag: _, fields } => fields,
    }
}

/// The field that holds the identity of what a builder makes, with the word that opens it: none where it makes no identity.
pub(crate) fn naming<'made, 'description>(made: &'made Made<'description>) -> Option<(&'description str, &'made Field<'description>, &'description str)> {
    placing(made).iter().find_map(|(field, placed, place)| match place {
        ParameterKind::Name(word) => Some((*field, placed, *word)),
        ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => None,
    })
}

/// The fields a writer passes a builder, in call order: those it takes by position, then the keys of its options.
pub(crate) fn passed<'made, 'description>(made: &'made Made<'description>) -> [Vec<&'made (&'description str, Field<'description>, ParameterKind<'description>)>; 2] {
    placing(made).iter().filter(|(_, _, place)| !matches!(place, ParameterKind::Kernel(_))).partition::<Vec<_>, _>(|(_, _, place)| !matches!(place, ParameterKind::Option)).into()
}

/// The word a builder returns where its one argument and every option are absent, with that word's doc: none where it returns none.
pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}
