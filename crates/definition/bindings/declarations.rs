use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde_json::Value;

use crate::schema::{Width, Word};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Form<Item> {
    Json,
    Null,
    Boolean,
    Integer(Width),
    Number,
    Text,
    Uuid,
    Microseconds,
    Literal(Value),
    List { item: Item, non_empty: bool },
    OneOrMany { item: Item, non_empty: bool },
    Tuple(Vec<Item>),
    Map(Item),
    Nullable(Item),
    Declared(String),
    Applied { name: String, argument: Item },
    Parameter,

    // --- [DEFINITIONS]
    Handle(String),
    Key(String),
    Expression { name: String, admitted: Admitted },
    Tree(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admitted {
    Named,
    Public,
    Unnamed,
}

impl<Item> Form<Item> {
    fn map<Output>(&self, mut each: impl FnMut(&Item) -> Output) -> Form<Output> {
        match self {
            Self::Json => Form::Json,
            Self::Null => Form::Null,
            Self::Boolean => Form::Boolean,
            Self::Integer(width) => Form::Integer(*width),
            Self::Number => Form::Number,
            Self::Text => Form::Text,
            Self::Uuid => Form::Uuid,
            Self::Microseconds => Form::Microseconds,
            Self::Literal(value) => Form::Literal(value.clone()),
            Self::List { item, non_empty } => Form::List { item: each(item), non_empty: *non_empty },
            Self::OneOrMany { item, non_empty } => Form::OneOrMany { item: each(item), non_empty: *non_empty },
            Self::Tuple(items) => Form::Tuple(items.iter().map(each).collect()),
            Self::Map(item) => Form::Map(each(item)),
            Self::Nullable(item) => Form::Nullable(each(item)),
            Self::Declared(name) => Form::Declared(name.clone()),
            Self::Applied { name, argument } => Form::Applied { name: name.clone(), argument: each(argument) },
            Self::Parameter => Form::Parameter,
            Self::Handle(name) => Form::Handle(name.clone()),
            Self::Key(name) => Form::Key(name.clone()),
            Self::Expression { name, admitted } => Form::Expression { name: name.clone(), admitted: *admitted },
            Self::Tree(name) => Form::Tree(name.clone()),
        }
    }

    fn items(&self) -> &[Item] {
        match self {
            Self::List { item, .. } | Self::OneOrMany { item, .. } | Self::Map(item) | Self::Nullable(item) | Self::Applied { argument: item, .. } => core::slice::from_ref(item),
            Self::Tuple(items) => items,
            Self::Json
            | Self::Null
            | Self::Boolean
            | Self::Integer(_)
            | Self::Number
            | Self::Text
            | Self::Uuid
            | Self::Microseconds
            | Self::Literal(_)
            | Self::Declared(_)
            | Self::Parameter
            | Self::Handle(_)
            | Self::Key(_)
            | Self::Expression { .. }
            | Self::Tree(_) => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Type(pub(crate) Form<Box<Self>>);

impl Type {
    pub(crate) fn render<Output>(&self, spell: &impl Fn(Form<Output>) -> Output) -> Output { spell(self.0.map(|item| item.render(spell))) }

    pub(crate) fn nested(&self) -> Vec<&Self> { iter::once(self).chain(self.0.items().iter().flat_map(|item| item.nested())).collect() }

    pub(crate) fn declared(&self) -> Option<&str> { if let Form::Declared(name) | Form::Applied { name, .. } | Form::Expression { name, .. } | Form::Tree(name) = &self.0 { Some(name) } else { None } }

    pub(crate) fn handle(&self) -> Option<&str> { if let Form::Handle(name) = &self.0 { Some(name) } else { None } }

    pub(crate) fn literal(&self) -> Option<&str> { if let Form::Literal(Value::String(word)) = &self.0 { Some(word) } else { None } }

    pub(crate) fn nullable(self, applies: bool) -> Self {
        match (applies, self) {
            (true, value @ Self(Form::Null | Form::Nullable(_))) | (false, value) => value,
            (true, value) => Self(Form::Nullable(Box::new(value))),
        }
    }

    pub(crate) fn admitting(self, admitted: Admitted) -> Self { if let Form::Expression { name, .. } = self.0 { Self(Form::Expression { name, admitted }) } else { self } }

    pub(crate) fn argument(&self, concrete: Self) -> Option<Box<Self>> {
        match (&self.0, concrete.0) {
            (Form::Parameter, argument) => Some(Box::new(Self(argument))),
            (Form::Nullable(item), Form::Null) => item.argument(Self(Form::Null)),
            (Form::Nullable(item), Form::Nullable(value)) | (Form::List { item, .. }, Form::List { item: value, .. }) | (Form::Map(item), Form::Map(value)) => item.argument(*value),
            (Form::Declared(family), Form::Applied { name, argument }) if *family == name => Some(argument),
            _ => None,
        }
    }
}

// --- [DECLARATIONS]

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Declaration<'schema> {
    pub(crate) description: Option<&'schema str>,
    pub(crate) is_anonymous: bool,
    pub(crate) body: Body<'schema>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Body<'schema> {
    Alias(Type),
    Words(Vec<Word<'schema>>),
    Record(Vec<Field<'schema>>),
    Union(Vec<Case<'schema>>),
    Expression(Vec<Type>),
    Tree(Type),
}

impl<'schema> Body<'schema> {
    pub(crate) fn of(cases: &[Case<'schema>]) -> Self {
        let distinct = cases.iter().enumerate().filter(|(index, case)| cases.iter().take(*index).all(|former| former.value != case.value)).map(|(_, case)| case);
        match distinct.collect::<Vec<_>>().as_slice() {
            [only] => Self::Alias(only.value.clone()),
            distinct => {
                let mut names = BTreeSet::new();
                Self::Union(distinct.iter().map(|case| Case { name: unique(&mut names, &case.name), ..Case::clone(case) }).collect())
            }
        }
    }

    pub(crate) fn choice(cases: &[Case<'schema>]) -> Self {
        let words = cases.iter().map(|case| Some(Word { text: case.value.literal()?.to_owned(), description: case.description })).collect::<Option<Vec<_>>>();
        words.map_or_else(|| Self::of(cases), Self::Words)
    }

    pub(crate) fn types(&self) -> Vec<&Type> {
        match self {
            Self::Alias(value) | Self::Tree(value) => vec![value],
            Self::Words(_) => Vec::new(),
            Self::Record(fields) => fields.iter().map(|field| &field.value).collect(),
            Self::Union(cases) => cases.iter().map(|case| &case.value).collect(),
            Self::Expression(values) => values.iter().collect(),
        }
    }

    pub(crate) fn fields(&self) -> Option<&[Field<'schema>]> { if let Self::Record(fields) = self { Some(fields) } else { None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Required,
    Optional,
    ExplicitNull,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field<'schema> {
    pub(crate) name: &'schema str,
    pub(crate) description: Option<&'schema str>,
    pub(crate) presence: Presence,
    pub(crate) value: Type,
}

impl Field<'_> {
    pub(crate) const fn is_required(&self) -> bool { matches!(self.presence, Presence::Required) }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Case<'schema> {
    pub(crate) name: String,
    pub(crate) description: Option<&'schema str>,
    pub(crate) value: Type,
}

// --- [CATALOG]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Usage {
    Definition,
    Request,
    Report,
}

#[derive(Debug, Default)]
pub(crate) struct Catalog<'schema> {
    pub(crate) declarations: BTreeMap<String, Declaration<'schema>>,
    parameterized: BTreeSet<String>,
    reported: BTreeSet<String>,
}

impl<'schema> Catalog<'schema> {
    pub(crate) fn new<'root>(declarations: BTreeMap<String, Declaration<'schema>>, accepted: impl IntoIterator<Item = &'root Type>, reported: impl IntoIterator<Item = &'root Type>) -> Self {
        let whole = Self { declarations, ..Self::default() };
        let (accepted, reported) = (whole.reached(accepted), whole.reached(reported));
        let parameterized = iter::successors(Some(BTreeSet::new()), |known: &BTreeSet<String>| {
            let takes = |value: &Type| match &value.0 {
                Form::Parameter => true,
                Form::Declared(name) => known.contains(name),
                _ => false,
            };
            let open = whole.declarations.iter().filter(|(name, own)| !known.contains(*name) && own.body.types().into_iter().flat_map(Type::nested).any(takes)).map(|(name, _)| name.clone());
            let open = open.collect::<BTreeSet<_>>();
            (!open.is_empty()).then(|| known | &open)
        });
        let parameterized = parameterized.last().unwrap_or_default();
        let declarations = whole.declarations.into_iter().filter(|(name, _)| accepted.contains(name) || reported.contains(name)).collect();
        Self { declarations, parameterized, reported }
    }

    pub(crate) fn body(&self, name: &str) -> Option<&Body<'schema>> { self.declarations.get(name).map(|own| &own.body) }

    pub(crate) fn is_parameterized(&self, name: &str) -> bool { self.parameterized.contains(name) }

    pub(crate) fn is_reported(&self, name: &str) -> bool { self.reported.contains(name) }

    pub(crate) const fn is_closed(&self) -> bool { self.reported.is_empty() }

    pub(crate) fn usage(&self, name: &str) -> Usage { if self.is_reported(name) { Usage::Report } else { Usage::Request } }

    pub(crate) fn tag(&self, name: &str) -> Option<(&str, BTreeMap<&str, &str>)> {
        let Some(Body::Union(cases)) = self.body(name) else { return None };
        let records = cases.iter().map(|case| {
            let name = case.value.declared()?;
            Some((name, self.body(name)?.fields()?))
        });
        let records = records.collect::<Option<Vec<_>>>()?;
        let word = |field: &Field<'_>, key: &str| field.name == key && field.is_required() && field.value.literal().is_some();
        let (_, first) = records.first()?;
        first.iter().map(|field| field.name).filter(|key| first.iter().any(|field| word(field, key))).find_map(|key| {
            let tags = records.iter().map(|(case, fields)| Some((*case, fields.iter().find(|field| word(field, key))?.value.literal()?))).collect::<Option<BTreeMap<_, _>>>()?;
            tags.values().all_unique().then_some((key, tags))
        })
    }

    pub(crate) fn alias(&self, name: &str) -> Option<&Type> {
        match self.body(name)? {
            Body::Alias(inner) => Some(inner),
            Body::Union(cases) => cases.iter().map(|case| self.primitive(&case.value)).all_equal_value().ok().flatten(),
            Body::Words(_) | Body::Record(_) | Body::Expression(_) | Body::Tree(_) => None,
        }
    }

    pub(crate) fn resolved<'value>(&'value self, value: &'value Type) -> &'value Type { value.declared().and_then(|name| self.alias(name)).map_or(value, |inner| self.resolved(inner)) }

    pub(crate) fn is_words(&self, value: &Type) -> bool { value.literal().is_some() || matches!(value.declared().and_then(|name| self.body(name)), Some(Body::Words(_))) }

    pub(crate) fn is_text(&self, value: &Type) -> bool { matches!(self.resolved(value).0, Form::Text | Form::Uuid) }

    fn primitive<'value>(&'value self, value: &'value Type) -> Option<&'value Type> {
        match (&value.0, value.declared().and_then(|name| self.body(name))) {
            (_, Some(Body::Alias(inner))) => self.primitive(inner),
            (Form::Boolean | Form::Integer(_) | Form::Number | Form::Text | Form::Uuid | Form::Microseconds, _) => Some(value),
            _ => None,
        }
    }

    fn reached<'root>(&self, roots: impl IntoIterator<Item = &'root Type>) -> BTreeSet<String> {
        let named = |value: &Type| value.nested().into_iter().filter_map(Type::declared).map(str::to_owned).collect::<Vec<_>>();
        let first = roots.into_iter().flat_map(named).collect::<BTreeSet<_>>();
        let steps = iter::successors(Some((first.clone(), first)), |(known, latest)| {
            let below = latest.iter().filter_map(|name| self.body(name)).flat_map(Body::types).flat_map(named).collect::<BTreeSet<_>>();
            let latest = &below - known;
            (!latest.is_empty()).then(|| (known | &latest, latest))
        });
        steps.last().map_or_default(|(known, _)| known)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unique(names: &mut BTreeSet<String>, word: &str) -> String {
    let numbered = (2..=names.len().saturating_add(1)).map(|number| format!("{word}{number}"));
    iter::once(word.to_owned()).chain(numbered).find(|name| names.insert(name.clone())).unwrap_or_else(|| word.to_owned())
}

pub(crate) fn split_qualified(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

pub(crate) fn quoted(text: &str) -> String { Value::from(text).to_string() }
