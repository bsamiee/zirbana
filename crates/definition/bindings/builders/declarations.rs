use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::resource::message::Reference;

use crate::builders::annotations::Parameter;
use crate::types::{Body, Case, Declaration, Shape, Type, Types, Word};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    Handle,
    Key(String),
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
    pub(super) fn item(&self) -> Option<&Self> { if let Shape::List { item, .. } | Shape::OneOrMany(item) = &self.0 { Some(item) } else { None } }

    pub(super) fn row(&self) -> Option<&Self> { if let Shape::Map { values, .. } = &self.0 { Some(values) } else { None } }

    pub(super) const fn word(&self) -> Option<&Word> { if let Shape::Word { word, .. } = &self.0 { Some(word) } else { None } }
}

// --- [CATALOG]

#[derive(Debug)]
pub(super) struct Catalog {
    pub(super) types: Types,
    pub(super) targets: BTreeMap<String, Target>,
    pub(super) places: BTreeMap<Reference, Type>,
}

impl Catalog {
    #[expect(clippy::indexing_slicing, reason = "`Catalog::new` lowers the type of every parameter under its place")]
    pub(super) fn accepted(&self, parameter: &Parameter) -> &Type { &self.places[&parameter.place] }

    pub(super) fn target(&self, value: &Type) -> Option<&Target> { self.targets.get(value.declared()?) }

    pub(super) fn handle<'value>(&self, value: &'value Type) -> Option<&'value str> { value.declared().filter(|name| self.targets.get(*name) == Some(&Target::Handle)).map(String::as_str) }

    pub(super) fn handles(&self, name: &str) -> impl Iterator<Item = &str> { self.cases(name).iter().filter_map(|case| self.handle(&case.annotation)) }

    pub(super) fn body(&self, name: &str) -> Option<&Body> { self.types.declarations.get(name).filter(|_| !self.targets.contains_key(name)).map(|own| &own.body) }

    pub(super) fn cases(&self, name: &str) -> &[Case] { self.body(name).map_or(&[], Body::cases) }

    pub(super) fn choice<'value>(&'value self, value: &'value Type) -> Option<(&'value str, &'value [Case])> {
        let name = self.resolved(value).declared()?;
        Some((name.as_str(), self.cases(name))).filter(|(_, cases)| !cases.is_empty())
    }

    pub(super) fn alternatives<'catalog>(&'catalog self, cases: &'catalog [Case]) -> Vec<&'catalog Case> {
        let named = cases.iter().filter(|case| self.inline(&case.annotation).is_none());
        named.flat_map(|case| iter::once(case).chain(self.choice(&case.annotation).map_or_default(|(_, nested)| self.alternatives(nested)))).collect()
    }

    pub(super) fn is_anonymous(&self, name: &str) -> bool {
        !self.targets.contains_key(name) && !self.places.iter().any(|(place, value)| place.is_definition() && value.declared().is_some_and(|own| own == name))
    }

    pub(super) fn inline(&self, value: &Type) -> Option<(&str, &Declaration)> {
        let (name, own) = self.types.declarations.get_key_value(value.declared()?)?;
        (self.is_anonymous(name) && own.body.fields().is_some()).then_some((name.as_str(), own))
    }

    pub(super) fn is_nominal(&self, name: &str) -> bool {
        let value = Type(Shape::Named(name.to_owned()));
        let is_inline = self.inline(&value).is_some() && self.types.declarations.values().flat_map(|own| own.body.cases()).any(|case| case.annotation == value);
        self.body(name).is_some() && !is_inline && self.alias(name).is_none()
    }

    pub(super) fn alias(&self, name: &str) -> Option<&Type> {
        match self.body(name)? {
            Body::Alias(inner) | Body::Recursive(inner) => Some(inner),
            Body::Union(union) => union.cases.iter().map(|case| Some(self.resolved(&case.annotation)).filter(|own| matches!(own.0, Shape::Scalar(_)))).all_equal_value().ok().flatten(),
            Body::Words { .. } | Body::Record { .. } => None,
        }
    }

    pub(super) fn resolved<'value>(&'value self, value: &'value Type) -> &'value Type { value.declared().and_then(|name| self.alias(name)).map_or(value, |inner| self.resolved(inner)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn split_qualified(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }
