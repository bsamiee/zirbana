//! The interface description as every generator reads it: each named shape as a type, each builder with where each field of its shape takes its value from,
//! and each identity with the shape of the things of its kind.

use core::{iter, ptr};
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use serde_with::{OneOrMany, serde_as};

/// Each way the description fails to become builders.
#[derive(Debug, thiserror::Error)]
pub enum CodegenError {
    #[error("the description holds a shape no generator reads")]
    Shape {
        #[from]
        source: serde_path_to_error::Error<serde_json::Error>,
    },
    #[error("field `{field}` of builder `{builder}` {fault}")]
    Field { builder: String, field: String, fault: Fault },
    #[error("builder `{builder}` {fault}")]
    Unbuilt { builder: String, fault: Unbuilt },
    #[error("module `{module}` declares builder `{builder}` twice")]
    Duplicate { module: String, builder: String },
    #[error("the description declares kind `{kind}`, and no builder makes a thing of that kind")]
    Kind { kind: String },
    #[error("could not format the generated source of module `{module}`")]
    Format { module: String },
}

/// What is wrong with where one field of a builder takes its value from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Fault {
    /// The builder takes it by position, and its shape holds no such field.
    #[display("is taken by position, and the shape holds no such field")]
    Absent,
    /// The builder takes it by position, and the kernel fills it too.
    #[display("is taken by position, and the kernel fills it too")]
    Filled,
    /// It is the identity of what the builder makes, and the builder does not take its name by position.
    #[display("is an identity, and the builder does not take it by position")]
    Unnamed,
    /// It is marked as the identity of what the builder makes, and its shape holds no kind.
    #[display("is marked as an identity, and its shape holds no kind")]
    Kindless,
    /// The builder takes it by position more than once.
    #[display("is taken by position more than once")]
    Duplicate,
    /// It is required, and follows a field the builder takes by position and may leave out, which no language writes before a required parameter.
    #[display("is required, and follows a field taken by position that may be left out")]
    Order,
    /// It is a map marked to print the key a field holds each of its values under, and no builder whose record holds it holds that field as a map, with no list
    /// or map between.
    #[display("is marked to print keys of a field, and no builder whose record holds it holds that field as a map")]
    Unkeyed,
    /// It is a map marked to have a reference attached to each of its values, and the builder whose record holds it cannot make that reference of its own
    /// identity and a key.
    #[display("is marked to attach a reference its builder cannot make of its own identity and a key")]
    Unattached,
    /// It is marked to take a builder of a named shape uncalled, and a word it holds is no word or tag of a builder of that shape.
    #[display("is marked to take a builder uncalled, and a word it holds no builder of that shape makes")]
    Uncalled,
    /// The builder takes it by position, and its key names no JavaScript parameter: a word strict JavaScript reserves, or no identifier.
    #[display("is taken by position, and its key names no JavaScript parameter")]
    Unspelled,
}

/// Why a builder makes nothing a generator writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbuilt {
    /// It makes a shape that is neither a record nor a word.
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    /// It makes a word and a record of one tag, and its record holds other than one plain field it takes by position and options after it.
    #[display("makes a word and a record of one tag, and its record holds other than one plain field it takes by position and options after it")]
    Word,
}

/// A node of the description that holds no shape a generator reads, or a word, a key, or a kind holding a control character, which genco 0.20.1 escapes
/// wrongly in both languages.
#[derive(Debug, thiserror::Error)]
#[error("holds no shape a generator reads")]
struct Untyped;

/// The root of the description: the name of its shape, and the shapes it names under `$defs`.
#[derive(Debug, Deserialize)]
struct Root<'description> {
    title: &'description str,
    #[serde(borrow, rename = "$defs", default)]
    shapes: BTreeMap<&'description str, Node<'description>>,
}

/// One node of the description as JSON Schema writes it, before it is read: `type` is one JSON type, or several of which one is `null`.
#[serde_as]
#[derive(Debug, Deserialize)]
struct Raw<'description> {
    #[serde(borrow, rename = "description")]
    doc: Option<&'description str>,
    #[serde(borrow, rename = "x-zirbana")]
    role: Option<Role<'description>>,
    #[serde_as(as = "OneOrMany<_>")]
    #[serde(rename = "type", default)]
    types: Vec<Json>,
    #[serde(borrow, rename = "const")]
    word: Option<&'description str>,
    #[serde(borrow, rename = "enum")]
    words: Option<Vec<&'description str>>,
    #[serde(borrow, rename = "$ref")]
    reference: Option<&'description str>,
    #[serde(borrow, rename = "anyOf", alias = "oneOf")]
    variants: Option<Vec<Node<'description>>>,
    #[serde(borrow)]
    items: Option<Box<Node<'description>>>,
    #[serde(rename = "minItems", default)]
    min_items: u64,
    #[serde(borrow)]
    properties: Option<BTreeMap<&'description str, Node<'description>>>,
    #[serde(borrow, default)]
    required: Vec<&'description str>,
    #[serde(borrow, rename = "additionalProperties")]
    additional_properties: Option<AdditionalProperties<'description>>,
}

/// A JSON type a generator reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    Null,
    String,
    Integer,
    Boolean,
    Array,
    Object,
}

/// `additionalProperties` of an object: closed, or the shape of each value of a map.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AdditionalProperties<'description> {
    Closed(bool),
    Each(#[serde(borrow)] Box<Node<'description>>),
}

/// `x-zirbana` of a node: the builder it declares, the kernel value a field takes, the mark of a field that is the identity of what its builder makes,
/// the kind an identity shape holds, the field of the nearest builder holding it whose keys a map prints in place of its values, the shape the builder
/// whose record holds a map attaches to each of its values, or the named shape whose builders a field of words takes uncalled.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Role<'description> {
    Builder {
        name: &'description str,
        module: &'description str,
        #[serde(borrow)]
        positional: Vec<&'description str>,
    },
    Fill(Fill),
    Identity,
    Kind(&'description str),
    Key(&'description str),
    Attach(&'description str),
    Uncalled(&'description str),
}

/// A value the kernel of each language holds, exported under its word.
#[derive(Debug, Clone, Copy, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub(crate) enum Fill {
    /// Release of the declaring package, which a document states as its schema.
    Version,
}

/// One shape of the description as a generator reads it, with what it means.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "Raw<'description>")]
pub(crate) struct Node<'description> {
    pub(crate) doc: Option<&'description str>,
    role: Option<Role<'description>>,
    pub(crate) shape: Shape<'description>,
}

/// What values a node admits.
#[derive(Debug, Clone)]
pub(crate) enum Shape<'description> {
    Null,
    String,
    Integer,
    Boolean,
    /// One word of a closed set.
    Word(&'description str),
    List {
        item: Box<Node<'description>>,
        /// Whether it holds at least one item.
        non_empty: bool,
    },
    /// Text keys, each holding a value of one shape.
    Map(Box<Node<'description>>),
    Record(Fields<'description>),
    Union(Vec<Node<'description>>),
    /// A shape the description names under `$defs`.
    Named(&'description str),
}

/// The fields of a record, by key.
type Fields<'description> = BTreeMap<&'description str, Field<'description>>;

/// One field of a record.
#[derive(Debug, Clone)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) node: Node<'description>,
}

impl<'description> TryFrom<Raw<'description>> for Node<'description> {
    type Error = Untyped;

    fn try_from(Raw { doc, role, mut types, word, words, reference, variants, items, min_items, properties, required, additional_properties }: Raw<'description>) -> Result<Self, Untyped> {
        let kind = match role {
            Some(Role::Kind(kind)) => Some(kind),
            Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
        };
        let quoted = iter::chain(word, kind).chain(words.iter().flatten().copied()).chain(properties.iter().flat_map(BTreeMap::keys).copied());
        if quoted.into_iter().any(|text| text.contains(char::is_control)) {
            return Err(Untyped);
        }
        let typed = !types.is_empty();
        types.retain(|json| *json != Json::Null);
        let shape = match (reference, word, words, variants, &types, items, properties, additional_properties) {
            (Some(reference), ..) => reference.strip_prefix("#/$defs/").map(Shape::Named).ok_or(Untyped)?,
            (None, Some(word), ..) => Shape::Word(word),
            (None, None, Some(words), ..) => Shape::Union(words.into_iter().map(Shape::Word).map(|shape| Self { doc: None, role: None, shape }).collect()),
            (None, None, None, Some(variants), ..) => match <[_; 1]>::try_from(variants.into_iter().filter(|variant| !matches!(variant.shape, Shape::Null)).collect::<Vec<_>>()) {
                Ok([Self { doc: _, role: None, shape }]) => shape,
                Ok(variants) => Shape::Union(variants.into()),
                Err(variants) if variants.is_empty() => return Err(Untyped),
                Err(variants) => Shape::Union(variants),
            },
            (None, None, None, None, [], ..) if typed => Shape::Null,
            (None, None, None, None, [Json::String], ..) => Shape::String,
            (None, None, None, None, [Json::Integer], ..) => Shape::Integer,
            (None, None, None, None, [Json::Boolean], ..) => Shape::Boolean,
            (None, None, None, None, [Json::Array], Some(item), ..) if min_items <= 1 => Shape::List { item, non_empty: min_items == 1 },
            (None, None, None, None, [Json::Object], _, Some(properties), None | Some(AdditionalProperties::Closed(false))) =>
                Shape::Record(properties.into_iter().map(|(name, node)| (name, Field { required: required.contains(&name), node })).collect()),
            (None, None, None, None, [Json::Object], _, None, Some(AdditionalProperties::Each(item))) => Shape::Map(item),
            (.., None | Some(AdditionalProperties::Closed(_) | AdditionalProperties::Each(_))) => return Err(Untyped),
        };
        Ok(Self { doc, role, shape })
    }
}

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
    /// Each run of maps below one field of its record whose values it prints as keys of one of its fields: the field above them, the field whose
    /// keys it prints, and the keys from the field above to each map.
    pub(crate) keyed: Vec<(&'description str, &'description str, Vec<Vec<&'description str>>)>,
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
    /// Whether the builder of those things tags each by its vendor, so that the field sits under that tag.
    pub(crate) tagged: bool,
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
    /// A row a builder returned, whose attached reference, of this named shape, is printed.
    Row(&'read str),
}

/// Which values of a field stand for what a document prints.
pub(crate) enum Held<'read> {
    /// Each value.
    Alone(Stand<'read>),
    /// Each value that is one of these, rows first, beside values of a union printed whole.
    Among(Vec<Stand<'read>>),
}

/// What a field of this shape refers to, and how many it holds: none where it refers to no thing and takes no row.
pub(crate) fn referred<'read>(read: &'read Description<'_>, shape: &Shape<'_>) -> Option<(Held<'read>, Count)> {
    let stand = |member: &Shape<'_>| match member {
        Shape::Named(name) => read.attached.get_key_value(*name).map(|(reference, _)| Stand::Row(reference)).or_else(|| read.identities.get(*name).map(Stand::Thing)),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) => None,
    };
    let (each, count) = match shape {
        Shape::List { item, non_empty } => (&item.shape, if *non_empty { Count::NonEmpty } else { Count::List }),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named(_) => (shape, Count::One),
    };
    let held = match each {
        Shape::Union(members) => {
            let (rows, things): (Vec<_>, Vec<_>) = members.iter().filter_map(|member| stand(&member.shape)).partition(|stand| matches!(stand, Stand::Row(_)));
            Some(iter::chain(rows, things).collect::<Vec<_>>()).filter(|stands| !stands.is_empty()).map(Held::Among)
        }
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) =>
            stand(each).map(Held::Alone),
    };
    held.map(|held| (held, count))
}

/// The shape of each value a writer passes in the map `node` where a key role marks it, the shape of the values of the field that role names, which a
/// builder prints as their keys: none where no key role marks it.
pub(crate) fn valued<'read, 'description>(read: &'read Description<'description>, node: &Node<'_>) -> Option<&'read Node<'description>> {
    match node.role {
        Some(Role::Key(by)) => read.keys.get(by),
        Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
    }
}

/// Whether the builder whose record holds the map `node` attaches a reference to each of its values, as an attach role marks it.
pub(crate) const fn attaching(node: &Node<'_>) -> bool { matches!(node.role, Some(Role::Attach(_))) }

/// Each word `node` admits, through unions and named shapes.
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
pub(crate) fn uncalled<'read, 'description>(read: &'read Description<'description>, node: &Node<'description>) -> Option<Vec<(&'description str, &'description str, &'read Builder<'description>)>> {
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

/// Whether a builder that places `fields` may return a word where its argument and options are absent: it takes one argument, then options alone.
fn worded(fields: &[(&str, Field<'_>, ParameterKind<'_>)]) -> bool {
    matches!(fields, [(_, _, ParameterKind::Argument), options @ ..] if options.iter().all(|(_, _, place)| matches!(place, ParameterKind::Option)))
}

/// The record a builder of `node` places, with the key that tags it where `node` is a form of a union whose one key holds a record, inline or named: none where
/// `node` is no record.
fn placed<'shape, 'description>(
    shapes: &'shape BTreeMap<&'description str, Node<'description>>,
    node: &'shape Node<'description>,
    variant: bool,
) -> Option<(Option<&'description str>, &'shape Fields<'description>)> {
    let Shape::Record(fields) = &node.shape else { return None };
    Some(match fields.first_key_value() {
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Record(inner) = &field.node.shape =>
            (Some(*tag), inner),
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Named(target) = &field.node.shape
                && let Some(Node { doc: _, role: _, shape: Shape::Record(inner) }) = shapes.get(target) =>
            (Some(*tag), inner),
        Some(_) | None => (None, fields),
    })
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

/// Reads every shape and builder the description declares, at its root and under `$defs`, each builder of a union among its variants.
pub(crate) fn read<'description>(description: &'description Value) -> Result<Description<'description>, CodegenError> {
    /// Places each field of the shape `node` holds as builder `name` declares it, with each map below its record a key role marks: each its record
    /// prints the keys of, with the map and the values it prints, and each no other builder stands above, with its key. The fields it takes by
    /// position come first, then each key of its options and each kernel value.
    ///
    /// A form of a `union`, empty for a node that is none, whose one key holds a record, inline or named, is tagged by that key, and its builder
    /// places that record's fields. Where the union holds that key as a word too, the builder returns the word where it is given none of the one
    /// plain field it takes by position, and no other field. A field taken by position that may be left out is followed by no required field, which
    /// no language writes after an optional parameter. An attach role it cannot serve is refused.
    fn built<'shape, 'description>(
        shapes: &'shape BTreeMap<&'description str, Node<'description>>,
        kinds: &BTreeMap<&'description str, &'description str>,
        shape: &'description str,
        node: &'shape Node<'description>,
        union: &[Node<'description>],
        name: &'description str,
        positional: &[&'description str],
    ) -> Result<(Builder<'description>, Vec<(&'shape Node<'description>, &'description str, &'shape Node<'description>)>, Vec<(&'description str, &'shape Node<'description>)>), CodegenError> {
        /// Each map marked with a role that reads a builder at or below `node`, the value of `key` of a record where it is one, through records,
        /// unions, and named shapes but those of `named`, and through lists and maps with no path: the key it sits under, each key from the
        /// builder's record to it where no list or map stands between, the map, and the record of each other builder crossed on the way. `node`
        /// is a form of a union where `variant`, and its record joins `crossed` where it is a builder's.
        fn marks<'shape, 'description>(
            shapes: &'shape BTreeMap<&'description str, Node<'description>>,
            key: Option<&'description str>,
            node: &'shape Node<'description>,
            variant: bool,
            path: Option<&[&'description str]>,
            crossed: &[&'shape Fields<'description>],
            named: &[&'description str],
        ) -> Vec<(&'description str, Option<Vec<&'description str>>, &'shape Node<'description>, Vec<&'shape Fields<'description>>)> {
            let path = path.map(|path| [path, key.as_slice()].concat());
            let (marked, builder) = match (key, &node.role) {
                (Some(key), Some(Role::Key(_) | Role::Attach(_))) => (Some((key, path.clone(), node, crossed.to_vec())), None),
                (_, Some(Role::Builder { name: _, module: _, positional: _ })) => (None, placed(shapes, node, variant).map(|(_, record)| record)),
                (None, Some(Role::Key(_) | Role::Attach(_))) | (_, Some(Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Uncalled(_)) | None) => (None, None),
            };
            let (crossed, path) = (&[crossed, builder.as_slice()].concat(), path.as_deref());
            let below = match &node.shape {
                Shape::Record(fields) => fields.iter().flat_map(|(inner, field)| marks(shapes, Some(inner), &field.node, false, path, crossed, named)).collect(),
                Shape::Union(members) => members.iter().flat_map(|member| marks(shapes, None, member, true, path, crossed, named)).collect(),
                Shape::Named(name)
                    if !named.contains(name)
                        && let Some(target) = shapes.get(name) =>
                    marks(shapes, None, target, false, path, crossed, &[named, &[*name]].concat()),
                Shape::List { item, non_empty: _ } | Shape::Map(item) => marks(shapes, None, item, false, None, crossed, named),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named(_) => Vec::new(),
            };
            iter::chain(marked, below).collect()
        }
        /// The values of the map field `by` of `record` holds, where it holds one.
        fn values<'shape, 'description>(record: &'shape Fields<'description>, by: &str) -> Option<&'shape Node<'description>> {
            record.get(by).and_then(|field| match &field.node.shape {
                Shape::Map(item) => Some(&**item),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Record(_) | Shape::Union(_) | Shape::Named(_) => None,
            })
        }
        let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
        // Whether a word is reserved in a module's strict JavaScript, or is `arguments` or `eval`, which strict code names no parameter.
        let reserved = |word: &str| {
            matches!(
                word,
                "arguments"
                    | "await"
                    | "break"
                    | "case"
                    | "catch"
                    | "class"
                    | "const"
                    | "continue"
                    | "debugger"
                    | "default"
                    | "delete"
                    | "do"
                    | "else"
                    | "enum"
                    | "eval"
                    | "export"
                    | "extends"
                    | "false"
                    | "finally"
                    | "for"
                    | "function"
                    | "if"
                    | "implements"
                    | "import"
                    | "in"
                    | "instanceof"
                    | "interface"
                    | "let"
                    | "new"
                    | "null"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "return"
                    | "static"
                    | "super"
                    | "switch"
                    | "this"
                    | "throw"
                    | "true"
                    | "try"
                    | "typeof"
                    | "var"
                    | "void"
                    | "while"
                    | "with"
                    | "yield"
            )
        };
        if let Shape::Word(word) = node.shape {
            return Ok((Builder { name, doc: node.doc, shape, form: None, made: Made::Word(word), keyed: vec![], attached: vec![] }, vec![], vec![]));
        }
        let form = (!union.is_empty()).then(|| node.clone());
        let (tag, record) = placed(shapes, node, !union.is_empty()).ok_or_else(|| CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Shape })?;
        let tag = tag.map(|key| Tag { key, word: union.iter().find(|member| matches!(member.shape, Shape::Word(word) if word == key)).cloned() });
        let arguments = positional.iter().enumerate().map(|(index, wanted)| match record.get_key_value(wanted) {
            Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, Fault::Duplicate)),
            Some(entry) => Ok((true, entry)),
            None => Err(refused(wanted, Fault::Absent)),
        });
        let fields = iter::chain(arguments, record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry))))
            .map(|entry| {
                let (argument, (field, placed)) = entry?;
                let place = match (argument, &placed.node.role) {
                    (true, Some(Role::Identity))
                        if let Shape::Named(identity) = &placed.node.shape
                            && let Some(word) = kinds.get(identity) =>
                        Ok(ParameterKind::Name(word)),
                    (true, Some(Role::Identity)) => Err(refused(field, Fault::Kindless)),
                    (false, Some(Role::Identity)) => Err(refused(field, Fault::Unnamed)),
                    (true, Some(Role::Fill(_))) => Err(refused(field, Fault::Filled)),
                    (false, Some(Role::Fill(fill))) => Ok(ParameterKind::Kernel(*fill)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None)
                        if !identifier(field) || reserved(field) =>
                        Err(refused(field, Fault::Unspelled)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) => Ok(ParameterKind::Argument),
                    (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) => Ok(ParameterKind::Option),
                };
                place.map(|place| (*field, placed.clone(), place))
            })
            .try_collect::<Vec<_>>()?;
        if let Some(Tag { key: _, word: Some(_) }) = tag
            && !worded(&fields)
        {
            return Err(CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Word });
        }
        let mut later = fields.iter().skip_while(|(_, placed, place)| !matches!(place, ParameterKind::Argument) || placed.required).skip(1);
        if let Some((field, _, _)) = later.find(|(_, placed, place)| match place {
            ParameterKind::Name(_) => true,
            ParameterKind::Argument | ParameterKind::Option => placed.required,
            ParameterKind::Kernel(_) => false,
        }) {
            return Err(refused(field, Fault::Order));
        }
        // The reference of named shape `reference` this builder attaches to each value of the map `node`: none where it makes no identity, those values are no
        // named shape, or that shape is no record of two fields, one of this builder's identity and one of text.
        let made = Made::Record { tag, fields };
        let identity = naming(&made).and_then(|(_, _, word)| kinds.iter().find_map(|(identity, kind)| (*kind == word).then_some(*identity)));
        let attachment = |map: &Node<'description>, reference: &'description str| {
            let Shape::Map(Node { doc: _, role: _, shape: Shape::Named(row) }) = &map.shape else { return None };
            let Some(Node { doc: _, role: _, shape: Shape::Record(held) }) = shapes.get(reference) else { return None };
            let own = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::Named(kind) if Some(*kind) == identity).then_some(*key))?;
            let named = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::String if *key != own).then_some(*key))?;
            (held.len() == 2).then_some(Attach { shape: reference, row, identity: own, name: named })
        };
        let mut marked = record.iter().flat_map(|(key, field)| marks(shapes, Some(key), &field.node, false, Some(&[]), &[], &[shape]));
        let (keyed, attached, served, near) =
            marked.try_fold((Vec::<(&str, &str, Vec<Vec<&str>>)>::new(), Vec::new(), Vec::new(), Vec::new()), |(mut keyed, mut attached, mut served, mut near), (field, path, marked, crossed)| {
                match (&marked.role, path) {
                    (Some(Role::Key(by)), path) => {
                        near.extend(crossed.is_empty().then_some((field, marked)));
                        let open = !crossed.iter().any(|other| values(other, by).is_some());
                        let printed = path.as_deref().filter(|_| open).and_then(<[_]>::split_first).zip(values(record, by));
                        served.extend(printed.map(|(_, held)| (marked, *by, held)));
                        match (keyed.last_mut(), printed) {
                            (Some((last, of, runs)), Some(((above, steps), _))) if (*last, *of) == (*above, *by) => runs.push(steps.to_vec()),
                            (Some(_) | None, Some(((above, steps), _))) => keyed.push((*above, *by, vec![steps.to_vec()])),
                            (Some(_) | None, None) => (),
                        }
                    }
                    (Some(Role::Attach(reference)), Some(path))
                        if crossed.is_empty()
                            && path == [field]
                            && let Some(attach) = attachment(marked, reference) =>
                        attached.push((field, attach)),
                    (Some(Role::Attach(_)), _) if crossed.is_empty() => return Err(refused(field, Fault::Unattached)),
                    (Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Attach(_) | Role::Uncalled(_)) | None, _) => {}
                }
                Ok((keyed, attached, served, near))
            })?;
        Ok((Builder { name, doc: node.doc, shape, form, made, keyed, attached }, served, near))
    }
    let Root { title, mut shapes } = serde_path_to_error::deserialize(description)?;
    shapes.insert(title, serde_path_to_error::deserialize(description)?);
    let kinds = shapes
        .iter()
        .filter_map(|(name, node)| match node.role {
            Some(Role::Kind(word)) => Some((*name, word)),
            Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
        })
        .collect::<BTreeMap<_, _>>();
    let (named, kinds) = (&shapes, &kinds);
    let built = named
        .iter()
        .flat_map(|(shape, node)| {
            let variants = match &node.shape {
                Shape::Union(variants) => variants.as_slice(),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) => &[],
            };
            iter::once((node, &[][..])).chain(variants.iter().map(move |variant| (variant, variants))).filter_map(move |(node, union)| match &node.role {
                Some(Role::Builder { name, module, positional }) => Some(built(named, kinds, shape, node, union, name, positional).map(|built| (*module, built))),
                Some(Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
            })
        })
        .try_collect::<Vec<_>>()?;
    // A map a builder reaches with no other builder between is refused where no builder prints its values as keys.
    let served = built.iter().flat_map(|(_, (_, served, _))| served).collect::<Vec<_>>();
    let unserved = built.iter().flat_map(|(_, (builder, _, near))| near.iter().map(|(field, map)| (builder.name, *field, *map)));
    if let Some((builder, field, _)) = unserved.into_iter().find(|(_, _, map)| !served.iter().any(|(other, _, _)| ptr::eq(*other, *map))) {
        return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Unkeyed });
    }
    let keys = served.iter().map(|(_, by, values)| (*by, (*values).clone())).collect();
    let builders = built.into_iter().map(|(module, (builder, _, _))| (module, builder)).collect::<Vec<_>>();
    let attached = builders.iter().flat_map(|(_, builder)| builder.attached.iter().map(|(_, attach)| (attach.shape, attach.row))).collect();
    let makers = builders
        .iter()
        .flat_map(|(_, Builder { name: _, doc: _, shape, form: _, made, keyed: _, attached: _ })| {
            let tagged = matches!(made, Made::Record { tag: Some(_), fields: _ });
            placing(made).iter().filter_map(move |(field, _, place)| match place {
                ParameterKind::Name(word) => Some((*word, (*shape, *field, tagged))),
                ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => None,
            })
        })
        .collect::<BTreeMap<_, _>>();
    let identities = kinds
        .iter()
        .map(|(name, word)| makers.get(word).map(|(shape, field, tagged)| (*name, Kind { word, shape, field, tagged: *tagged })).ok_or_else(|| CodegenError::Kind { kind: (*word).to_owned() }))
        .try_collect::<BTreeMap<_, _>>()?;
    // A shape built in one module sits in it, and one built in several, which no vendor's module owns, sits in the first.
    let first = builders.iter().map(|(module, _)| *module).min();
    let home = |name: &str| {
        let mut homes = builders.iter().filter(|(_, builder)| builder.shape == name).map(|(module, _)| *module);
        homes.next().filter(|module| homes.all(|other| other == *module)).or(first)
    };
    let shapes = shapes.into_iter().filter(|(name, _)| !identities.contains_key(name)).filter_map(|(name, node)| home(name).map(|module| (name, (module, node)))).collect();
    // Two builders of one name in one module are one where one returns a word of its shape and the other, of another shape, a form tagged by that word with one
    // plain argument and options after it: that builder returns the word where its argument and options are absent. Any other two are refused.
    let joined = |said: &Builder<'description>, record: &mut Builder<'description>| match (&said.made, &mut record.made) {
        (Made::Word(word), Made::Record { tag: Some(Tag { key, word: held @ None }), fields }) if key == word && worded(fields) => {
            *held = Some(Node { doc: said.doc, role: None, shape: Shape::Word(word) });
            true
        }
        (Made::Word(_) | Made::Record { tag: _, fields: _ }, Made::Word(_) | Made::Record { tag: _, fields: _ }) => false,
    };
    let modules = builders.into_iter().try_fold(BTreeMap::<_, Vec<Builder<'_>>>::new(), |mut modules, (module, mut builder)| {
        let held = modules.entry(module).or_default();
        let found = held.iter().position(|other| other.name == builder.name);
        let Some((index, mut other)) = found.and_then(|index| held.try_remove(index).map(|other| (index, other))) else {
            held.push(builder);
            return Ok(modules);
        };
        if joined(&other, &mut builder) {
            held.insert(index, builder);
        } else if joined(&builder, &mut other) {
            held.insert(index, other);
        } else {
            return Err(CodegenError::Duplicate { module: module.to_owned(), builder: builder.name.to_owned() });
        }
        Ok(modules)
    })?;
    let read = Description { root: title, shapes, modules, identities, attached, keys };
    // A field that takes builders uncalled is refused where a word it holds no builder of that role's shape makes.
    let mut fields = read.modules.values().flatten().flat_map(|builder| placing(&builder.made).iter().map(move |(field, placed, _)| (builder.name, *field, &placed.node)));
    if let Some((builder, field, _)) = fields.find(|(_, _, node)| uncalled(&read, node).is_some_and(|found| found.is_empty() || found.len() != words(&read, node).len())) {
        return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Uncalled });
    }
    Ok(read)
}
