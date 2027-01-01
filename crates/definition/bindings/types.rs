use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::resource::message::{Integer, JsonTypeSet, Scalar};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANNOTATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Shape<Item> {
    Any,
    Scalar(Scalar),
    Formatted(String),
    Constants(Vec<Value>),
    Word { name: String, word: Word },
    List { item: Item, is_filled: bool },
    OneOrMany(Item),
    Tuple { name: String, items: Vec<Item> },
    Map { names: Option<String>, values: Item },
    Nullable(Item),
    Named(String),
    Applied { name: String, argument: Item },
    Parameter,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Type(pub Shape<Box<Self>>);

impl Type {
    pub fn parts(&self) -> Vec<&Self> {
        let parts: &[Box<Self>] = match &self.0 {
            Shape::List { item: part, .. } | Shape::OneOrMany(part) | Shape::Map { values: part, .. } | Shape::Nullable(part) | Shape::Applied { argument: part, .. } => slice::from_ref(part),
            Shape::Tuple { items, .. } => items,
            Shape::Any | Shape::Scalar(_) | Shape::Formatted(_) | Shape::Constants(_) | Shape::Word { .. } | Shape::Named(_) | Shape::Parameter => &[],
        };
        iter::once(self).chain(parts.iter().flat_map(|part| part.parts())).collect()
    }

    pub const fn declared(&self) -> Option<&String> { if let Shape::Named(name) | Shape::Applied { name, .. } = &self.0 { Some(name) } else { None } }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        let names = self.parts().into_iter();
        names.filter_map(|part| if let Shape::Named(name) | Shape::Applied { name, .. } | Shape::Map { names: Some(name), .. } = &part.0 { Some(name) } else { None })
    }

    pub fn render<Output>(&self, spell: &impl Fn(Shape<Output>) -> Output) -> Output {
        spell(match &self.0 {
            Shape::Any => Shape::Any,
            Shape::Scalar(scalar) => Shape::Scalar(*scalar),
            Shape::Formatted(format) => Shape::Formatted(format.clone()),
            Shape::Constants(values) => Shape::Constants(values.clone()),
            Shape::Word { name, word } => Shape::Word { name: name.clone(), word: word.clone() },
            Shape::List { item, is_filled } => Shape::List { item: item.render(spell), is_filled: *is_filled },
            Shape::OneOrMany(item) => Shape::OneOrMany(item.render(spell)),
            Shape::Tuple { name, items } => Shape::Tuple { name: name.clone(), items: items.iter().map(|item| item.render(spell)).collect() },
            Shape::Map { names, values } => Shape::Map { names: names.clone(), values: values.render(spell) },
            Shape::Nullable(value) => Shape::Nullable(value.render(spell)),
            Shape::Named(name) => Shape::Named(name.clone()),
            Shape::Applied { name, argument } => Shape::Applied { name: name.clone(), argument: argument.render(spell) },
            Shape::Parameter => Shape::Parameter,
        })
    }

    pub(crate) fn is_generic(&self) -> bool { self.parts().into_iter().any(|part| matches!(part.0, Shape::Parameter)) }

    pub(crate) fn nullable(self) -> Self {
        match self {
            Self(Shape::Any | Shape::Nullable(_) | Shape::Scalar(Scalar::Null)) => self,
            value => Self(Shape::Nullable(Box::new(value))),
        }
    }

    pub(crate) fn argument<'concrete>(&self, concrete: &'concrete Self) -> Option<&'concrete Self> {
        let place = self.parts().into_iter().position(|part| matches!(part.0, Shape::Parameter))?;
        let parts = concrete.parts();
        parts.get(place).or(parts.last()).copied()
    }
}

// --- [DECLARATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub description: Option<String>,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Record { fields: Vec<Field>, others: Others },
    Words { words: Vec<Word>, is_open: bool },
    Union(Union),
    Alias(Type),
    Recursive(Type),
}

impl Body {
    pub fn is_generic(&self) -> bool { self.annotations().into_iter().any(Type::is_generic) }
    pub fn cases(&self) -> &[Case] { if let Self::Union(union) = self { &union.cases } else { &[] } }
    pub fn fields(&self) -> Option<&[Field]> { if let Self::Record { fields, .. } = self { Some(fields) } else { None } }

    pub fn annotations(&self) -> Vec<&Type> {
        match self {
            Self::Record { fields, others } => fields.iter().map(|field| &field.annotation).chain(others.typed()).collect(),
            Self::Words { .. } => Vec::new(),
            Self::Union(union) => union.cases.iter().map(|case| &case.annotation).collect(),
            Self::Alias(target) | Self::Recursive(target) => vec![target],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub description: Option<String>,
    pub is_required: bool,
    pub is_deprecated: bool,
    pub has_default: bool,
    pub annotation: Type,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Others {
    Allowed,
    Refused,
    Typed(Type),
}

impl Others {
    pub const fn typed(&self) -> Option<&Type> { if let Self::Typed(value) = self { Some(value) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Word {
    pub text: String,
    pub description: Option<String>,
}

// --- [UNIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Union {
    pub cases: Vec<Case>,
    pub reading: Reading,
    pub is_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    Tag(String),
    Key,
    Mark,
    Trial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub label: String,
    pub annotation: Type,
    pub mark: Option<Mark>,
    pub(crate) is_owned: bool,
}

impl Case {
    pub(crate) const fn key(&self) -> Option<&String> { if let Some(Mark::Constant { key, .. }) = &self.mark { Some(key) } else { None } }
    pub(crate) const fn types(&self) -> Option<JsonTypeSet> { if let Some(Mark::Types { key: None, types }) = &self.mark { Some(*types) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    Constant { key: String, values: Vec<Value> },
    Property(BTreeSet<String>),
    Types { key: Option<String>, types: JsonTypeSet },
}

// --- [CATALOGS]

#[derive(Debug, Default)]
pub struct Types {
    pub declarations: BTreeMap<String, Declaration>,
    pub roots: Vec<Type>,
}

impl Types {
    pub(crate) fn new(declarations: BTreeMap<String, Declaration>, roots: Vec<Type>) -> Self {
        let keys = declarations.values().flat_map(|own| own.body.cases()).filter_map(|case| Some((case.annotation.declared()?.clone(), case.key()?.clone()))).collect::<BTreeMap<_, _>>();

        let aliases = declarations.iter().filter_map(|(name, declaration)| if let Body::Alias(target) = &declaration.body { Some((name.as_str(), target)) } else { None });
        let aliases = DiGraphMap::<_, ()>::from_edges(aliases.flat_map(|(name, target)| target.names().map(move |next| (name, next.as_str()))));
        let recursive = aliases.nodes().filter(|name| aliases.neighbors(*name).any(|next| has_path_connecting(&aliases, next, *name, None)));
        let recursive = recursive.map(str::to_owned).collect::<BTreeSet<_>>();

        let declarations = declarations.into_iter().map(|(name, declaration)| {
            let key = keys.get(&name);
            let body = match declaration.body {
                Body::Record { fields, others } =>
                    Body::Record { fields: fields.into_iter().map(|field| Field { is_required: field.is_required || key == Some(&field.key), ..field }).collect(), others },
                Body::Alias(target) if recursive.contains(&name) => Body::Recursive(target),
                body @ (Body::Words { .. } | Body::Union(_) | Body::Alias(_) | Body::Recursive(_)) => body,
            };
            (name, Declaration { body, ..declaration })
        });
        Self { declarations: declarations.collect(), roots }
    }

    pub fn resolved<'types>(&'types self, annotation: &'types Type) -> &'types Type {
        let target = annotation.declared().and_then(|name| if let Body::Alias(target) = &self.declarations.get(name)?.body { Some(target) } else { None });
        target.map_or(annotation, |target| self.resolved(target))
    }

    pub(crate) fn union_of(&self, case: &str) -> Option<(&str, &Union)> {
        let mut unions = self.declarations.iter().filter_map(|(name, own)| if let Body::Union(union) = &own.body { Some((name.as_str(), union)) } else { None });
        unions.find(|(_, union)| union.cases.iter().any(|own| own.is_owned && own.annotation.declared().is_some_and(|name| name == case)))
    }

    pub fn annotations(&self) -> impl Iterator<Item = &Type> { self.declarations.values().flat_map(|declaration| declaration.body.annotations()).chain(&self.roots).flat_map(Type::parts) }

    pub fn holds_json(&self) -> bool {
        let is_read = |declaration: &Declaration| matches!(&declaration.body, Body::Union(union) if union.is_open || union.reading == Reading::Mark);
        self.declarations.values().any(is_read) || self.annotations().any(|annotation| annotation.0 == Shape::Any)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn constant_type(values: &[Value]) -> Scalar {
    match values {
        [Value::String(_), ..] => Scalar::String,
        [Value::Bool(_), ..] => Scalar::Boolean,
        integers => Scalar::Integer(Integer { minimum: integers.iter().any(|integer| !integer.is_i64()).then_some(0), maximum: None }),
    }
}
