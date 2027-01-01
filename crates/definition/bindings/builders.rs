use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use heck::ToLowerCamelCase;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::resource::connection::Encoding;
use zirbana::resource::message::Subschema;
use zirbana::schema::Annotation;

use crate::builders::annotations::{Annotations, Builder, Child, Parameter};
use crate::builders::declarations::{Catalog, Target, split_qualified};
use crate::errors::{DeclarationError, decode};
use crate::types::{Body, Declaration, Type, Word};

// --- [MODULES] -------------------------------------------------------------------------

mod annotations;
mod csharp;
mod declarations;
mod lowering;
mod python;
mod rust;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    Python,
    CSharp,
    Rust,
}

#[derive(Debug)]
pub struct Builders {
    catalog: Catalog,
    annotations: Annotations,
}

impl Builders {
    pub fn compile(schema: &schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let whole = decode::<Subschema>(schema.as_value()).map_err(NEVec::new)?;
        let title = whole.title.clone().ok_or_else(|| NEVec::new(DeclarationError::new("title", "is missing, which names the record of the whole schema")))?;
        let definitions = schema.get("$defs").map(decode::<BTreeMap<String, Subschema>>).transpose().map_err(NEVec::new)?;
        let (annotations, misplaced) = Annotations::new(definitions.into_iter().flatten().chain([(title, whole)]).collect());
        let builders = Self { catalog: Catalog::new(&annotations), annotations };
        let errors = misplaced.into_iter().chain(builders.faults()).chain(builders.annotations.faults()).collect();
        NEVec::try_from_vec(errors).map_or(Ok(builders), Err)
    }

    pub fn render(&self, language: Language, header: &str, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let Self { catalog, annotations } = self;
        let files = match language {
            Language::TypeScript => typescript::files,
            Language::Python => python::files,
            Language::CSharp => csharp::files,
            Language::Rust => rust::files,
        };
        annotations.modules().into_iter().flat_map(|name| files(Module { annotations, catalog, name, header, package, version })).collect()
    }

    fn faults(&self) -> Vec<DeclarationError> {
        const ADDED: [&str; 5] = ["declarations", "options", "parts", "sourceFilePath", "sourceLineNumber"];
        let (builders, declarations) = (&self.annotations.builders, &self.catalog.types.declarations);
        let repeated = builders.iter().duplicates_by(|built| (built.module(), built.name())).map(|built| DeclarationError::new(&built.source, format!("makes a second builder `{}`", built.name())));
        let ambiguous = builders.iter().flat_map(|built| {
            let names = built.parameters().map(Parameter::name).chain(built.parts.iter().map(|part| part.key.as_str())).chain(ADDED).map(ToLowerCamelCase::to_lower_camel_case);
            names.duplicates().map(move |name| DeclarationError::new(&built.source, format!("gives two parameters the name `{name}`")))
        });
        let is_list = |value: &Type| self.catalog.resolved(value).item().is_some();
        let is_map = |value: &Type| self.catalog.resolved(value).row().is_some();
        let mixed = declarations.iter().filter(|(_, own)| own.body.cases().iter().any(|case| is_list(&case.annotation) || is_map(&case.annotation)));
        let mixed = mixed.map(|(name, _)| DeclarationError::new(name, "holds a list or a map beside other values. Give it a field of its own, or a list of what the other cases are"));
        let is_nested = |value: &Type| value.item().is_some_and(|item| is_list(item) || is_map(item)) || value.row().is_some_and(is_map);
        let accepted = builders.iter().flat_map(|built| built.fields().map(|parameter| (&built.source, self.catalog.accepted(parameter))));
        let values = accepted.chain(declarations.iter().flat_map(|(name, own)| own.body.annotations().into_iter().map(move |value| (name, value))));
        let nested = values.filter(|(_, value)| value.parts().into_iter().any(is_nested)).map(|(name, _)| name).unique();
        let nested = nested.map(|name| DeclarationError::new(name, "holds a list of lists or a map of maps. Declare a record for the inner one"));
        repeated.chain(ambiguous).chain(mixed).chain(nested).collect()
    }
}

#[derive(Debug)]
enum Content<'builders> {
    Expression,
    Tree,
    Selection(&'builders [Word]),
}

#[derive(Clone, Copy)]
struct Module<'builders> {
    annotations: &'builders Annotations,
    catalog: &'builders Catalog,
    name: Option<&'builders str>,
    header: &'builders str,
    package: &'builders str,
    version: &'builders str,
}

impl<'builders> Module<'builders> {
    fn declares(self, name: &str) -> bool { split_qualified(name).0 == self.name }

    fn types(self) -> impl Iterator<Item = (&'builders str, &'builders Declaration)> {
        self.catalog.types.declarations.iter().map(|(name, own)| (name.as_str(), own)).filter(move |(name, _)| self.declares(name))
    }

    fn nominal_types(self) -> impl Iterator<Item = (&'builders str, &'builders Declaration)> { self.types().filter(move |(name, _)| self.catalog.is_nominal(name)) }
    fn others(self) -> impl Iterator<Item = Option<&'builders str>> { self.annotations.modules().into_iter().filter(move |name| *name != self.name) }

    fn referenced(self) -> BTreeSet<Option<&'builders str>> {
        let accepted = self.builders().flat_map(Builder::fields).map(move |parameter| self.catalog.accepted(parameter));
        let named = self.types().flat_map(|(_, own)| own.body.annotations()).chain(accepted).flat_map(Type::names);
        named.chain(self.builders().map(|built| &built.handle)).map(|name| split_qualified(name).0).collect()
    }

    // --- [BUILDERS]

    fn builders(self) -> impl Iterator<Item = &'builders Builder> { self.annotations.builders.iter().filter(move |built| self.declares(&built.source)) }

    fn handles(self) -> impl Iterator<Item = &'builders Builder> { self.annotations.builders.iter().filter(move |built| self.declares(&built.handle)).unique_by(|built| built.handle.as_str()) }

    fn children(self) -> impl Iterator<Item = Child<'builders>> { self.annotations.children().filter(move |child| self.declares(child.definition)) }

    fn spelled(self, name: &str, root: &str) -> String {
        match split_qualified(name) {
            (own, local) if own == self.name => local.to_owned(),
            (own, local) => format!("{}.{local}", own.unwrap_or(root)),
        }
    }

    fn origin(self, value: &Type) -> Option<&'builders Builder> { self.annotations.built(self.catalog.handle(value)?) }

    fn part(self, parameter: &Parameter) -> &'builders Type {
        let accepted = self.catalog.accepted(parameter);
        accepted.item().unwrap_or(accepted)
    }

    fn takes_named(self, parameter: &Parameter) -> bool {
        matches!(parameter.role(), Some(Annotation::Copied(_))) && self.origin(self.catalog.accepted(parameter)).is_some_and(|origin| origin.naming().is_some())
    }

    fn is_named(self, built: &Builder) -> bool {
        let mut taken = self.annotations.builders.iter().flat_map(Builder::fields).filter(|parameter| self.takes_named(parameter));
        built.naming().is_some() && (built.is_expression || taken.any(|parameter| self.catalog.handle(self.catalog.accepted(parameter)) == Some(built.handle.as_str())))
    }

    fn content(self, built: &Builder, parameter: &Parameter) -> Option<Content<'builders>> {
        let accepted = self.catalog.accepted(parameter);
        match (self.catalog.target(accepted), self.catalog.body(accepted.declared()?)) {
            _ if !built.is_expression => None,
            (Some(Target::Expression { .. }), _) => Some(Content::Expression),
            (Some(Target::Tree), _) => Some(Content::Tree),
            (None, Some(Body::Words { words, .. })) if words.iter().any(|word| self.encodings().any(|(field, _)| field == word.text)) => Some(Content::Selection(words)),
            (Some(Target::Handle | Target::Key(_)) | None, _) => None,
        }
    }

    fn contents(self, built: &'builders Builder) -> impl Iterator<Item = (&'builders Parameter, Content<'builders>)> {
        built.arguments.iter().filter_map(move |argument| Some((argument, self.content(built, argument)?)))
    }

    // --- [ENCODINGS]

    fn encodings(self) -> impl Iterator<Item = (&'builders str, Encoding)> {
        self.annotations.outputs.values().flat_map(|outputs| &outputs.fields).map(|(field, &encoding)| (field.as_str(), encoding))
    }

    fn is_public(self, field: &str) -> bool { self.encodings().filter(|(own, _)| *own == field).map(|(_, encoding)| encoding.is_public()).reduce(|one, other| one && other).unwrap_or_default() }
}
