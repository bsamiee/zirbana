//! The interface description as every generator reads it: each named shape as a type, each builder with where each field of its shape takes its value from,
//! and each identity with the shape of the things of its kind.

use core::iter;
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
    Repeat { module: String, builder: String },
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
    Repeated,
    /// It is required, and follows a field the builder takes by position and may leave out, which no language writes before a required parameter.
    #[display("is required, and follows a field taken by position that may be left out")]
    Order,
}

/// Why a builder makes nothing a generator writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbuilt {
    /// It makes a shape that is neither a record nor a word.
    #[display("makes a shape that is neither a record nor a word")]
    Shape,
    /// It makes a word and a record of one tag, and its record holds other than one plain field it takes by position.
    #[display("makes a word and a record of one tag, and its record holds other than one plain field it takes by position")]
    Word,
}

/// A node of the description that holds no shape a generator reads.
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
    least: u64,
    #[serde(borrow)]
    properties: Option<BTreeMap<&'description str, Node<'description>>>,
    #[serde(borrow, default)]
    required: Vec<&'description str>,
    #[serde(borrow, rename = "additionalProperties")]
    rest: Option<Rest<'description>>,
}

/// A JSON type a generator reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    Null,
    String,
    Integer,
    Array,
    Object,
}

/// `additionalProperties` of an object: closed, or the shape of each value of a map.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Rest<'description> {
    Closed(bool),
    Each(#[serde(borrow)] Box<Node<'description>>),
}

/// `x-zirbana` of a node: the builder it declares, the kernel value a field takes, the mark of a field that is the identity of what its builder makes,
/// or the kind an identity shape holds.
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
    Text,
    Count,
    /// One word of a closed set.
    Word(&'description str),
    List {
        item: Box<Node<'description>>,
        /// Whether it holds at least one item.
        filled: bool,
    },
    /// Text keys, each holding a value of one shape.
    Map(Box<Node<'description>>),
    Record(BTreeMap<&'description str, Field<'description>>),
    Union(Vec<Node<'description>>),
    /// A shape the description names under `$defs`.
    Named(&'description str),
}

/// One field of a record.
#[derive(Debug, Clone)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) node: Node<'description>,
}

impl<'description> TryFrom<Raw<'description>> for Node<'description> {
    type Error = Untyped;

    fn try_from(Raw { doc, role, mut types, word, words, reference, variants, items, least, properties, required, rest }: Raw<'description>) -> Result<Self, Untyped> {
        let typed = !types.is_empty();
        types.retain(|json| *json != Json::Null);
        let shape = match (reference, word, words, variants, &types, items, properties, rest) {
            (Some(reference), ..) => reference.strip_prefix("#/$defs/").map(Shape::Named).ok_or(Untyped)?,
            (None, Some(word), ..) => Shape::Word(word),
            (None, None, Some(words), ..) => Shape::Union(words.into_iter().map(Shape::Word).map(|shape| Self { doc: None, role: None, shape }).collect()),
            (None, None, None, Some(variants), ..) => match <[_; 1]>::try_from(variants.into_iter().filter(|variant| !matches!(variant.shape, Shape::Null)).collect::<Vec<_>>()) {
                Ok([Self { doc: _, role: None, shape }]) => shape,
                Ok(variants) => Shape::Union(variants.into()),
                Err(variants) => Shape::Union(variants),
            },
            (None, None, None, None, [], ..) if typed => Shape::Null,
            (None, None, None, None, [Json::String], ..) => Shape::Text,
            (None, None, None, None, [Json::Integer], ..) => Shape::Count,
            (None, None, None, None, [Json::Array], Some(item), ..) if least <= 1 => Shape::List { item, filled: least == 1 },
            (None, None, None, None, [Json::Object], _, Some(properties), None | Some(Rest::Closed(false))) =>
                Shape::Record(properties.into_iter().map(|(name, node)| (name, Field { required: required.contains(&name), node })).collect()),
            (None, None, None, None, [Json::Object], _, None, Some(Rest::Each(item))) => Shape::Map(item),
            (.., None | Some(Rest::Closed(_) | Rest::Each(_))) => return Err(Untyped),
        };
        Ok(Self { doc, role, shape })
    }
}

/// Where one field of a builder takes its value from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'description> {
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
    Record { tag: Option<Tag<'description>>, fields: Vec<(&'description str, Field<'description>, Place<'description>)> },
}

/// The one key a form with fields is tagged by.
#[derive(Debug)]
pub(crate) struct Tag<'description> {
    pub(crate) key: &'description str,
    /// Whether its union holds that key as a form with no field too, which the builder returns where its one argument is absent.
    pub(crate) word: bool,
}

/// One builder, its text borrowed from the description.
#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    /// The named shape of the value it returns.
    pub(crate) shape: &'description str,
    pub(crate) made: Made<'description>,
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
}

/// How many things a field that refers to things of one kind holds.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Count {
    One,
    List,
    /// A list of at least one.
    Filled,
}

/// What a field that refers to things of one kind holds.
pub(crate) struct Reference<'read> {
    pub(crate) kind: &'read Kind<'read>,
    pub(crate) count: Count,
    /// Whether each value is that thing alone, or a member of a union beside values a builder writes whole.
    pub(crate) alone: bool,
}

/// What a field of this shape refers to: none where it refers to no thing.
pub(crate) fn referred<'read>(read: &'read Description<'_>, shape: &Shape<'_>) -> Option<Reference<'read>> {
    let held = |inner: &Shape<'_>| match inner {
        Shape::Named(identity) => read.identities.get(*identity).map(|kind| (kind, true)),
        Shape::Union(members) => members
            .iter()
            .find_map(|member| match &member.shape {
                Shape::Named(identity) => read.identities.get(*identity),
                Shape::Null | Shape::Text | Shape::Count | Shape::Word(_) | Shape::List { item: _, filled: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) => None,
            })
            .map(|kind| (kind, false)),
        Shape::Null | Shape::Text | Shape::Count | Shape::Word(_) | Shape::List { item: _, filled: _ } | Shape::Map(_) | Shape::Record(_) => None,
    };
    match shape {
        Shape::List { item, filled } => held(&item.shape).map(|(kind, alone)| Reference { kind, count: if *filled { Count::Filled } else { Count::List }, alone }),
        Shape::Null | Shape::Text | Shape::Count | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named(_) =>
            held(shape).map(|(kind, alone)| Reference { kind, count: Count::One, alone }),
    }
}

/// The description as each generator reads it.
#[derive(Debug)]
pub(crate) struct Description<'description> {
    /// Each named shape but an identity, the root under its title, with the module that exports it: the module of its builder, else the first module.
    pub(crate) shapes: BTreeMap<&'description str, (&'description str, Node<'description>)>,
    /// Each module, with the builders it exports.
    pub(crate) modules: BTreeMap<&'description str, Vec<Builder<'description>>>,
    /// Each identity shape, by its name.
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
}

/// Reads every shape and builder the description declares, at its root and under `$defs`, each builder of a union among its variants.
pub(crate) fn read<'description>(description: &'description Value) -> Result<Description<'description>, CodegenError> {
    let Root { title, mut shapes } = serde_path_to_error::deserialize(description)?;
    shapes.insert(title, serde_path_to_error::deserialize(description)?);
    let kinds = shapes
        .iter()
        .filter_map(|(name, node)| match node.role {
            Some(Role::Kind(word)) => Some((*name, word)),
            Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity) | None => None,
        })
        .collect::<BTreeMap<_, _>>();
    // Places each field of the shape `node` holds as builder `name` declares it: the fields it takes by position first, then each key of its options and each kernel value.
    // A form of a `union`, empty for a node that is none, whose one key holds a record, inline or named, is tagged by that key, and its builder places that record's fields.
    // Where the union holds that key as a word too, the builder returns the word where it is given none of the one plain field it takes by position, and no other field.
    // A field taken by position that may be left out is followed by no required field, which no language writes after an optional parameter.
    let built = &|shape: &'description str,
                  node: &Node<'description>,
                  union: &[Node<'description>],
                  name: &'description str,
                  positional: &[&'description str]|
     -> Result<Builder<'description>, CodegenError> {
        let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
        let variant = !union.is_empty();
        let (tag, fields) = match &node.shape {
            Shape::Word(word) => return Ok(Builder { name, doc: node.doc, shape, made: Made::Word(word) }),
            Shape::Record(fields) => match fields.first_key_value() {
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
            },
            Shape::Null | Shape::Text | Shape::Count | Shape::List { item: _, filled: _ } | Shape::Map(_) | Shape::Union(_) | Shape::Named(_) =>
                return Err(CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Shape }),
        };
        let tag = tag.map(|key| Tag { key, word: union.iter().any(|member| matches!(member.shape, Shape::Word(word) if word == key)) });
        let arguments = positional.iter().enumerate().map(|(index, wanted)| match fields.get_key_value(wanted) {
            Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, Fault::Repeated)),
            Some(entry) => Ok((true, entry)),
            None => Err(refused(wanted, Fault::Absent)),
        });
        let fields = iter::chain(arguments, fields.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry))))
            .map(|entry| {
                let (argument, (field, placed)) = entry?;
                let place = match (argument, &placed.node.role) {
                    (true, Some(Role::Identity))
                        if let Shape::Named(identity) = &placed.node.shape
                            && let Some(word) = kinds.get(identity) =>
                        Ok(Place::Name(word)),
                    (true, Some(Role::Identity)) => Err(refused(field, Fault::Kindless)),
                    (false, Some(Role::Identity)) => Err(refused(field, Fault::Unnamed)),
                    (true, Some(Role::Fill(_))) => Err(refused(field, Fault::Filled)),
                    (false, Some(Role::Fill(fill))) => Ok(Place::Kernel(*fill)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_)) | None) => Ok(Place::Argument),
                    (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_)) | None) => Ok(Place::Option),
                };
                place.map(|place| (*field, placed.clone(), place))
            })
            .try_collect::<Vec<_>>()?;
        if let Some(Tag { key: _, word: true }) = tag
            && !matches!(&fields, [(_, _, Place::Argument)])
        {
            return Err(CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Word });
        }
        let mut later = fields.iter().skip_while(|(_, placed, place)| !matches!(place, Place::Argument) || placed.required).skip(1);
        if let Some((field, _, _)) = later.find(|(_, placed, place)| match place {
            Place::Name(_) => true,
            Place::Argument | Place::Option => placed.required,
            Place::Kernel(_) => false,
        }) {
            return Err(refused(field, Fault::Order));
        }
        Ok(Builder { name, doc: node.doc, shape, made: Made::Record { tag, fields } })
    };
    let builders = shapes
        .iter()
        .flat_map(|(shape, node)| {
            let variants = match &node.shape {
                Shape::Union(variants) => variants.as_slice(),
                Shape::Null | Shape::Text | Shape::Count | Shape::Word(_) | Shape::List { item: _, filled: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) => &[],
            };
            iter::once((node, &[][..])).chain(variants.iter().map(move |variant| (variant, variants))).filter_map(move |(node, union)| match &node.role {
                Some(Role::Builder { name, module, positional }) => Some(built(shape, node, union, name, positional).map(|builder| (*module, builder))),
                Some(Role::Fill(_) | Role::Identity | Role::Kind(_)) | None => None,
            })
        })
        .try_collect::<Vec<_>>()?;
    let makers = builders
        .iter()
        .flat_map(|(_, Builder { name: _, doc: _, shape, made })| {
            match made {
                Made::Word(_) => &[][..],
                Made::Record { tag: _, fields } => fields.as_slice(),
            }
            .iter()
            .filter_map(move |(field, _, place)| match place {
                Place::Name(word) => Some((*word, (*shape, *field))),
                Place::Argument | Place::Option | Place::Kernel(_) => None,
            })
        })
        .collect::<BTreeMap<_, _>>();
    let identities = kinds
        .iter()
        .map(|(name, word)| makers.get(word).map(|(shape, field)| (*name, Kind { word, shape, field })).ok_or_else(|| CodegenError::Kind { kind: (*word).to_owned() }))
        .try_collect::<BTreeMap<_, _>>()?;
    let homes = builders.iter().rev().map(|(module, builder)| (builder.shape, *module)).collect::<BTreeMap<_, _>>();
    let first = builders.iter().map(|(module, _)| *module).min();
    let modules = builders.into_iter().try_fold(BTreeMap::<_, Vec<Builder<'_>>>::new(), |mut modules, (module, builder)| {
        let held = modules.entry(module).or_default();
        if held.iter().any(|other| other.name == builder.name) {
            return Err(CodegenError::Repeat { module: module.to_owned(), builder: builder.name.to_owned() });
        }
        held.push(builder);
        Ok(modules)
    })?;
    let shapes = shapes.into_iter().filter(|(name, _)| !identities.contains_key(name)).filter_map(|(name, node)| homes.get(name).copied().or(first).map(|module| (name, (module, node)))).collect();
    Ok(Description { shapes, modules, identities })
}
