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
pub enum Shape<Item> {
    Any,
    Scalar(Scalar),
    Formatted(String),
    Constants(Vec<Value>),
    Word { name: String, word: String },
    List { item: Item, is_filled: bool },
    Tuple { name: String, items: Vec<Item> },
    Map { names: Option<String>, values: Item },
    Nullable(Item),
    Named(String),
    Applied { name: String, argument: Item },
    Parameter,
}

impl<Item> Shape<Item> {
    fn map<Output>(&self, mut each: impl FnMut(&Item) -> Output) -> Shape<Output> {
        match self {
            Self::Any => Shape::Any,
            Self::Scalar(scalar) => Shape::Scalar(*scalar),
            Self::Formatted(format) => Shape::Formatted(format.clone()),
            Self::Constants(values) => Shape::Constants(values.clone()),
            Self::Word { name, word } => Shape::Word { name: name.clone(), word: word.clone() },
            Self::List { item, is_filled } => Shape::List { item: each(item), is_filled: *is_filled },
            Self::Tuple { name, items } => Shape::Tuple { name: name.clone(), items: items.iter().map(each).collect() },
            Self::Map { names, values } => Shape::Map { names: names.clone(), values: each(values) },
            Self::Nullable(value) => Shape::Nullable(each(value)),
            Self::Named(name) => Shape::Named(name.clone()),
            Self::Applied { name, argument } => Shape::Applied { name: name.clone(), argument: each(argument) },
            Self::Parameter => Shape::Parameter,
        }
    }

    fn parts(&self) -> &[Item] {
        match self {
            Self::List { item: part, .. } | Self::Map { values: part, .. } | Self::Nullable(part) | Self::Applied { argument: part, .. } => slice::from_ref(part),
            Self::Tuple { items, .. } => items,
            Self::Any | Self::Scalar(_) | Self::Formatted(_) | Self::Constants(_) | Self::Word { .. } | Self::Named(_) | Self::Parameter => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Type(pub Shape<Box<Self>>);

impl Type {
    pub fn render<Output>(&self, spell: &impl Fn(Shape<Output>) -> Output) -> Output { spell(self.0.map(|part| part.render(spell))) }

    pub fn parts(&self) -> Vec<&Self> { iter::once(self).chain(self.0.parts().iter().flat_map(|part| part.parts())).collect() }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        let names = self.parts().into_iter();
        names.filter_map(|part| if let Shape::Named(name) | Shape::Applied { name, .. } | Shape::Map { names: Some(name), .. } = &part.0 { Some(name) } else { None })
    }

    pub const fn declared(&self) -> Option<&String> { if let Shape::Named(name) | Shape::Applied { name, .. } = &self.0 { Some(name) } else { None } }

    pub fn is_generic(&self) -> bool { self.parts().into_iter().any(|part| matches!(part.0, Shape::Parameter)) }

    pub(crate) fn nullable(self) -> Self {
        match self {
            Self(Shape::Any | Shape::Nullable(_) | Shape::Scalar(Scalar::Null)) => self,
            value => Self(Shape::Nullable(Box::new(value))),
        }
    }

    pub(crate) fn argument(&self, concrete: Self) -> Option<Self> {
        match (&self.0, concrete.0) {
            (Shape::Parameter, argument) => Some(Self(argument)),
            (Shape::Nullable(part), null @ Shape::Scalar(Scalar::Null)) => part.argument(Self(null)),
            (Shape::Nullable(part), Shape::Nullable(value))
            | (Shape::List { item: part, .. }, Shape::List { item: value, .. })
            | (Shape::Map { values: part, .. }, Shape::Map { values: value, .. }) => part.argument(*value),
            (Shape::Applied { name, .. }, Shape::Applied { name: other, argument }) if *name == other => Some(*argument),
            _ => None,
        }
    }
}

// --- [DECLARATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub description: Option<String>,
    pub is_generic: bool,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Record { fields: Vec<Field>, others: Others },
    Words { words: Vec<Word>, is_open: bool },
    Union(Union),
    Alias(Type),
}

impl Body {
    pub fn cases(&self) -> &[Case] { if let Self::Union(union) = self { &union.cases } else { &[] } }

    pub fn fields(&self) -> Option<&[Field]> { if let Self::Record { fields, .. } = self { Some(fields) } else { None } }

    pub fn annotations(&self) -> Vec<&Type> {
        match self {
            Self::Record { fields, others } => fields.iter().map(|field| &field.annotation).chain(others.typed()).collect(),
            Self::Words { .. } => Vec::new(),
            Self::Union(union) => union.cases.iter().map(|case| &case.annotation).collect(),
            Self::Alias(target) => vec![target],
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub description: Option<String>,
}

// --- [UNIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Union {
    pub cases: Vec<Case>,
    pub tag: Option<Tag>,
    pub is_open: bool,
}

impl Union {
    pub fn is_read_by_mark(&self) -> bool {
        let is_marked = self.cases.iter().all(|case| case.mark.is_some());
        self.tag.is_none() && is_marked && !self.cases.iter().all(|case| matches!(case.mark, Some(Mark::Types(_))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tag {
    Internal(String),
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub label: String,
    pub annotation: Type,
    pub mark: Option<Mark>,
    pub(crate) is_owned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    Constant { key: String, values: Vec<Value> },
    Property(BTreeSet<String>),
    Kind { key: String, types: JsonTypeSet },
    Types(JsonTypeSet),
}

// --- [CATALOGS]

#[derive(Debug, Default)]
pub struct Types {
    pub declarations: BTreeMap<String, Declaration>,
    pub inline: Vec<Type>,
    unions: BTreeMap<String, String>,
    recursive: BTreeSet<String>,
}

impl Types {
    pub(crate) fn beside(self, inline: Vec<Type>) -> Self { Self { inline, ..self } }

    pub fn target(&self, alias: &str) -> Option<&Type> { if let Body::Alias(target) = &self.declarations.get(alias)?.body { Some(target) } else { None } }

    pub fn is_recursive(&self, alias: &str) -> bool { self.recursive.contains(alias) }

    pub fn resolved<'types>(&'types self, annotation: &'types Type) -> &'types Type {
        match &annotation.0 {
            Shape::Named(name) if !self.is_recursive(name) => self.target(name).map_or(annotation, |target| self.resolved(target)),
            _ => annotation,
        }
    }

    pub fn union_of(&self, case: &str) -> Option<(&str, &Union)> {
        let union = self.unions.get(case)?;
        if let Body::Union(body) = &self.declarations.get(union)?.body { Some((union.as_str(), body)) } else { None }
    }

    pub fn annotations(&self) -> impl Iterator<Item = &Type> { self.declarations.values().flat_map(|declaration| declaration.body.annotations()).chain(&self.inline).flat_map(Type::parts) }

    pub fn holds_json(&self) -> bool {
        let is_read = |declaration: &Declaration| matches!(&declaration.body, Body::Union(union) if union.is_open || union.is_read_by_mark());
        self.declarations.values().any(is_read) || self.annotations().any(|annotation| annotation.0 == Shape::Any)
    }
}

impl From<BTreeMap<String, Declaration>> for Types {
    fn from(declarations: BTreeMap<String, Declaration>) -> Self {
        let cases = declarations.iter().flat_map(|(union, declaration)| declaration.body.cases().iter().filter_map(move |case| Some((case.annotation.declared()?, union, case))));
        let cases = cases.collect_vec();
        let unions = cases.iter().filter(|(_, _, case)| case.is_owned).map(|&(name, union, _)| (name.clone(), union.clone())).collect();
        let tags = cases.iter().filter_map(|(name, _, case)| if let Some(Mark::Constant { key, .. }) = &case.mark { Some(((*name).clone(), key.clone())) } else { None });
        let tags = tags.collect::<BTreeMap<_, _>>();

        let aliases = declarations.iter().filter_map(|(name, declaration)| if let Body::Alias(target) = &declaration.body { Some((name.as_str(), target)) } else { None });
        let aliases = DiGraphMap::<_, ()>::from_edges(aliases.flat_map(|(name, target)| target.names().map(move |next| (name, next.as_str()))));
        let recursive = aliases.nodes().filter(|name| aliases.neighbors(*name).any(|next| has_path_connecting(&aliases, next, *name, None)));
        let recursive = recursive.map(str::to_owned).collect();

        let declarations = declarations.into_iter().map(|(name, declaration)| {
            let body = match declaration.body {
                Body::Record { fields, others } => {
                    let tag = tags.get(&name);
                    Body::Record { fields: fields.into_iter().map(|field| Field { is_required: field.is_required || tag == Some(&field.key), ..field }).collect(), others }
                }
                body => body,
            };
            (name, Declaration { body, ..declaration })
        });
        Self { declarations: declarations.collect(), inline: Vec::new(), unions, recursive }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn constant_type(values: &[Value]) -> Scalar {
    match values {
        [Value::String(_), ..] => Scalar::String,
        [Value::Bool(_), ..] => Scalar::Boolean,
        integers if integers.iter().all(Value::is_i64) => Scalar::Integer(Integer::default()),
        _ => Scalar::Integer(Integer { minimum: Some(0), maximum: None }),
    }
}
