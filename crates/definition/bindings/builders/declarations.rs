use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::resource::message::Scalar;

use crate::types::{Body, Case, Declaration, Shape, Type, Types, Word};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    Handle,
    Key(String),
    Word(Word),
    Expression { name: String, admitted: Admitted },
    Tree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Admitted {
    Named,
    Public,
    Unnamed,
}

impl Type {
    pub(super) fn item(&self) -> Option<&Self> { if let Shape::List { item, .. } = &self.0 { Some(item) } else { None } }

    pub(super) fn row(&self) -> Option<&Self> { if let Shape::Map { values, .. } = &self.0 { Some(values) } else { None } }
}

// --- [CATALOG]

#[derive(Debug)]
pub(super) struct Catalog {
    pub(super) types: Types,
    pub(super) targets: BTreeMap<String, Target>,
    pub(super) definitions: BTreeSet<String>,
}

impl Catalog {
    pub(super) fn target(&self, value: &Type) -> Option<&Target> { self.targets.get(value.declared()?) }

    pub(super) fn handle<'value>(&self, value: &'value Type) -> Option<&'value str> { value.declared().filter(|name| self.targets.get(*name) == Some(&Target::Handle)).map(String::as_str) }

    pub(super) fn word(&self, value: &Type) -> Option<&Word> { if let Target::Word(word) = self.target(value)? { Some(word) } else { None } }

    pub(super) fn body(&self, name: &str) -> Option<&Body> { self.types.declarations.get(name).filter(|_| !self.targets.contains_key(name)).map(|own| &own.body) }

    pub(super) fn cases(&self, name: &str) -> &[Case] { self.body(name).map_or(&[], Body::cases) }

    pub(super) fn choice<'value>(&'value self, value: &'value Type) -> Option<(&'value str, &'value [Case])> {
        let name = self.resolved(value).declared()?;
        if let Body::Union(union) = self.body(name)? { Some((name, &union.cases)) } else { None }
    }

    pub(super) fn one_of_many<'value>(&'value self, value: &'value Type) -> Option<&'value Type> {
        let (_, cases) = self.choice(value)?;
        let (lists, ones): (Vec<_>, Vec<_>) = cases.iter().map(|case| &case.annotation).partition_map(|own| own.item().map_or(Either::Right(own), Either::Left));
        let [item] = lists.as_slice() else { return None };
        let (ones, items) = (ones.into_iter().flat_map(|one| self.leaves(one)).collect_vec(), self.leaves(item));
        (ones.len() == items.len() && ones.iter().all(|one| items.contains(one))).then_some(*item)
    }

    fn leaves<'value>(&'value self, value: &'value Type) -> Vec<Either<&'value Word, &'value Type>> {
        match (self.choice(value), value.declared().and_then(|name| self.body(name))) {
            (Some((_, cases)), _) => cases.iter().flat_map(|case| self.leaves(&case.annotation)).collect(),
            (None, Some(Body::Words { words, .. })) => words.iter().map(Either::Left).collect(),
            (None, _) => vec![self.word(value).map_or(Either::Right(value), Either::Left)],
        }
    }

    pub(super) fn is_anonymous(&self, name: &str) -> bool { !(self.definitions.contains(name) || self.targets.contains_key(name)) }

    pub(super) fn inline(&self, value: &Type) -> Option<(&str, &Declaration)> {
        let (name, own) = self.types.declarations.get_key_value(value.declared()?)?;
        (self.is_anonymous(name) && own.body.fields().is_some()).then_some((name.as_str(), own))
    }

    pub(super) fn is_nominal(&self, name: &str) -> bool {
        let value = Type(Shape::Named(name.to_owned()));
        let is_inline = self.inline(&value).is_some() && self.types.declarations.values().flat_map(|own| own.body.cases()).any(|case| case.annotation == value);
        self.body(name).is_some() && !is_inline && self.alias(name).is_none() && self.one_of_many(&value).is_none()
    }

    pub(super) fn alias(&self, name: &str) -> Option<&Type> {
        match self.body(name)? {
            Body::Alias(inner) => Some(inner),
            Body::Union(union) => union.cases.iter().map(|case| Some(self.resolved(&case.annotation)).filter(|own| matches!(own.0, Shape::Scalar(_)))).all_equal_value().ok().flatten(),
            Body::Words { .. } | Body::Record { .. } => None,
        }
    }

    pub(super) fn resolved<'value>(&'value self, value: &'value Type) -> &'value Type { value.declared().and_then(|name| self.alias(name)).map_or(value, |inner| self.resolved(inner)) }

    pub(super) fn is_text(&self, value: &Type) -> bool { self.resolved(value).0 == Shape::Scalar(Scalar::String) }

    pub(super) fn is_words(&self, value: &Type) -> bool { self.word(value).is_some() || matches!(value.declared().and_then(|name| self.body(name)), Some(Body::Words { .. })) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn split_qualified(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

pub(super) fn quoted(text: &str) -> String { Value::from(text).to_string() }
