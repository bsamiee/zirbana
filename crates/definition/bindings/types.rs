use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::resource::message::{Integer, JsonTypeSet, Scalar};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANNOTATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Shape<Item, Name = String> {
    Any,
    Scalar(Scalar),
    Formatted(String),
    Constants(Vec<Value>),
    Word { name: Name, word: Word },
    List { item: Item, is_filled: bool },
    OneOrMany(Item),
    Tuple { name: Name, items: Vec<Item> },
    Map { names: Option<Name>, values: Item },
    Nullable(Item),
    Named(Name),
    Applied { name: Name, argument: Item },
    Parameter,
}

impl<Item, Name> Shape<Item, Name> {
    pub(crate) fn map<Output, Renamed>(&self, rename: impl Fn(&Name) -> Renamed, mut each: impl FnMut(&Item) -> Output) -> Shape<Output, Renamed> {
        match self {
            Self::Any => Shape::Any,
            Self::Scalar(scalar) => Shape::Scalar(*scalar),
            Self::Formatted(format) => Shape::Formatted(format.clone()),
            Self::Constants(values) => Shape::Constants(values.clone()),
            Self::Word { name, word } => Shape::Word { name: rename(name), word: word.clone() },
            Self::List { item, is_filled } => Shape::List { item: each(item), is_filled: *is_filled },
            Self::OneOrMany(item) => Shape::OneOrMany(each(item)),
            Self::Tuple { name, items } => Shape::Tuple { name: rename(name), items: items.iter().map(each).collect() },
            Self::Map { names, values } => Shape::Map { names: names.as_ref().map(rename), values: each(values) },
            Self::Nullable(value) => Shape::Nullable(each(value)),
            Self::Named(name) => Shape::Named(rename(name)),
            Self::Applied { name, argument } => Shape::Applied { name: rename(name), argument: each(argument) },
            Self::Parameter => Shape::Parameter,
        }
    }

    fn parts(&self) -> &[Item] {
        match self {
            Self::List { item: part, .. } | Self::OneOrMany(part) | Self::Map { values: part, .. } | Self::Nullable(part) | Self::Applied { argument: part, .. } => slice::from_ref(part),
            Self::Tuple { items, .. } => items,
            Self::Any | Self::Scalar(_) | Self::Formatted(_) | Self::Constants(_) | Self::Word { .. } | Self::Named(_) | Self::Parameter => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Type<Name = String>(pub Shape<Box<Self>, Name>);

impl Type {
    pub fn render<Output>(&self, spell: &impl Fn(Shape<Output>) -> Output) -> Output { spell(self.0.map(String::clone, |part| part.render(spell))) }
}

impl<Name> Type<Name> {
    pub(crate) fn named<Renamed>(&self, rename: &impl Fn(&Name) -> Renamed) -> Type<Renamed> { Type(self.0.map(rename, |part| Box::new(part.named(rename)))) }

    pub fn parts(&self) -> Vec<&Self> { iter::once(self).chain(self.0.parts().iter().flat_map(|part| part.parts())).collect() }

    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let names = self.parts().into_iter();
        names.filter_map(|part| if let Shape::Named(name) | Shape::Applied { name, .. } | Shape::Map { names: Some(name), .. } = &part.0 { Some(name) } else { None })
    }

    pub const fn declared(&self) -> Option<&Name> { if let Shape::Named(name) | Shape::Applied { name, .. } = &self.0 { Some(name) } else { None } }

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
pub struct Declaration<Name = String> {
    pub description: Option<String>,
    pub is_generic: bool,
    pub union: Option<String>,
    pub body: Body<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body<Name = String> {
    Record { fields: Vec<Field<Name>>, others: Others<Name> },
    Words { words: Vec<Word>, is_open: bool },
    Union(Union<Name>),
    Alias(Type<Name>),
    Recursive(Type<Name>),
}

impl<Name> Body<Name> {
    pub(crate) fn named<Renamed>(self, rename: &impl Fn(&Name) -> Renamed) -> Body<Renamed> {
        match self {
            Self::Record { fields, others } => {
                let fields = fields.into_iter().map(|field| Field { annotation: field.annotation.named(rename), ..field });
                let others = match others {
                    Others::Allowed => Others::Allowed,
                    Others::Refused => Others::Refused,
                    Others::Typed(value) => Others::Typed(value.named(rename)),
                };
                Body::Record { fields: fields.collect(), others }
            }
            Self::Words { words, is_open } => Body::Words { words, is_open },
            Self::Union(union) => Body::Union(Union { cases: union.cases.into_iter().map(|case| Case { annotation: case.annotation.named(rename), ..case }).collect(), ..union }),
            Self::Alias(target) => Body::Alias(target.named(rename)),
            Self::Recursive(target) => Body::Recursive(target.named(rename)),
        }
    }

    pub fn cases(&self) -> &[Case<Name>] { if let Self::Union(union) = self { &union.cases } else { &[] } }

    pub fn fields(&self) -> Option<&[Field<Name>]> { if let Self::Record { fields, .. } = self { Some(fields) } else { None } }

    pub fn annotations(&self) -> Vec<&Type<Name>> {
        match self {
            Self::Record { fields, others } => fields.iter().map(|field| &field.annotation).chain(others.typed()).collect(),
            Self::Words { .. } => Vec::new(),
            Self::Union(union) => union.cases.iter().map(|case| &case.annotation).collect(),
            Self::Alias(target) | Self::Recursive(target) => vec![target],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field<Name = String> {
    pub key: String,
    pub description: Option<String>,
    pub is_required: bool,
    pub is_deprecated: bool,
    pub has_default: bool,
    pub annotation: Type<Name>,
}

impl<Name> Field<Name> {
    pub const fn new(key: String, description: Option<String>, is_required: bool, annotation: Type<Name>) -> Self {
        Self { key, description, is_required, is_deprecated: false, has_default: false, annotation }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Others<Name = String> {
    Allowed,
    Refused,
    Typed(Type<Name>),
}

impl<Name> Others<Name> {
    pub const fn typed(&self) -> Option<&Type<Name>> { if let Self::Typed(value) = self { Some(value) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Word {
    pub text: String,
    pub description: Option<String>,
}

// --- [UNIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Union<Name = String> {
    pub cases: Vec<Case<Name>>,
    pub reading: Reading,
    pub is_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    Tag(String),
    Key,
    Type,
    Mark,
    Trial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case<Name = String> {
    pub label: String,
    pub annotation: Type<Name>,
    pub mark: Option<Mark>,
    pub(crate) is_owned: bool,
}

impl<Name> Case<Name> {
    pub(crate) const fn key(&self) -> Option<&String> { if let Some(Mark::Constant { key, .. }) = &self.mark { Some(key) } else { None } }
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
        let cases = declarations.iter().flat_map(|(union, declaration)| declaration.body.cases().iter().filter_map(move |case| Some((case.annotation.declared()?, union, case)))).collect_vec();
        let unions = cases.iter().filter(|(_, _, case)| case.is_owned).map(|&(name, union, _)| (name.clone(), union.clone())).collect::<BTreeMap<_, _>>();
        let keys = cases.iter().filter_map(|(name, _, case)| Some(((*name).clone(), case.key()?.clone()))).collect::<BTreeMap<_, _>>();

        let aliases = declarations.iter().filter_map(|(name, declaration)| if let Body::Alias(target) = &declaration.body { Some((name.as_str(), target)) } else { None });
        let aliases = DiGraphMap::<_, ()>::from_edges(aliases.flat_map(|(name, target)| target.names().map(move |next| (name, next.as_str()))));
        let recursive = aliases.nodes().filter(|name| aliases.neighbors(*name).any(|next| has_path_connecting(&aliases, next, *name, None)));
        let recursive = recursive.map(str::to_owned).collect::<BTreeSet<_>>();

        let declarations = declarations.into_iter().map(|(name, declaration)| {
            let (key, union) = (keys.get(&name), unions.get(&name).cloned());
            let body = match declaration.body {
                Body::Record { fields, others } =>
                    Body::Record { fields: fields.into_iter().map(|field| Field { is_required: field.is_required || key == Some(&field.key), ..field }).collect(), others },
                Body::Alias(target) if recursive.contains(&name) => Body::Recursive(target),
                body @ (Body::Words { .. } | Body::Union(_) | Body::Alias(_) | Body::Recursive(_)) => body,
            };
            (name, Declaration { union, body, ..declaration })
        });
        Self { declarations: declarations.collect(), roots }
    }

    pub fn resolved<'types>(&'types self, annotation: &'types Type) -> &'types Type {
        let target = annotation.declared().and_then(|name| if let Body::Alias(target) = &self.declarations.get(name)?.body { Some(target) } else { None });
        target.map_or(annotation, |target| self.resolved(target))
    }

    pub fn union_of(&self, case: &str) -> Option<(&str, &Union)> {
        let union = self.declarations.get(case)?.union.as_ref()?;
        if let Body::Union(body) = &self.declarations.get(union)?.body { Some((union, body)) } else { None }
    }

    pub fn annotations(&self) -> impl Iterator<Item = &Type> { self.declarations.values().flat_map(|declaration| declaration.body.annotations()).chain(&self.roots).flat_map(Type::parts) }

    pub fn holds_json(&self) -> bool {
        let is_read = |declaration: &Declaration| matches!(&declaration.body, Body::Union(union) if union.is_open || union.reading == Reading::Mark);
        self.declarations.values().any(is_read) || self.annotations().any(|annotation| annotation.0 == Shape::Any)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn constant_type(values: &[Value]) -> Scalar {
    match values {
        [Value::String(_), ..] => Scalar::String,
        [Value::Bool(_), ..] => Scalar::Boolean,
        integers => Scalar::Integer(Integer { minimum: integers.iter().any(|integer| !integer.is_i64()).then_some(0), maximum: None }),
    }
}
