use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Deserialize;
use strum::VariantArray;
use zirbana::resource::connection::Encoding;
use zirbana::schema::Outputs;

use crate::annotations::{Annotations, Child};
use crate::builders::csharp::CSharp;
use crate::builders::python::Python;
use crate::builders::resolution::{Builder, Parameter, Resolution};
use crate::builders::rust::Rust;
use crate::builders::typescript::TypeScript;
use crate::declarations::{Body, Catalog, Declaration, Form, Type, split_qualified};
use crate::schema::{DeclarationError, Definitions, Word, decode};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod python;
mod resolution;
mod rust;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::VariantArray)]
pub enum Language {
    TypeScript,
    Python,
    #[strum(to_string = "C#")]
    CSharp,
    Rust,
}

impl Language {
    #[must_use]
    pub fn header(self) -> &'static str { self.syntax().header() }

    fn syntax(self) -> &'static dyn Syntax {
        match self {
            Self::TypeScript => &TypeScript,
            Self::Python => &Python,
            Self::CSharp => &CSharp,
            Self::Rust => &Rust,
        }
    }
}

trait Syntax {
    fn header(&self) -> &'static str;

    fn parameters(&self, builder: &Builder<'_>) -> Vec<String>;

    fn files(&self, module: Module<'_, '_>) -> Vec<(PathBuf, String)>;
}

#[derive(Clone, Copy)]
struct Module<'builders, 'schema> {
    schema: &'builders Builders<'schema>,
    name: Option<&'schema str>,
    package: &'builders str,
    version: &'builders str,
}

impl<'builders, 'schema> Module<'builders, 'schema> {
    const fn catalog(self) -> &'builders Catalog<'schema> { &self.schema.catalog }

    fn builders(self) -> impl Iterator<Item = &'builders Builder<'schema>> { self.schema.functions.iter().filter(move |built| built.module == self.name) }

    fn children(self) -> impl Iterator<Item = (&'builders Child<'schema>, Option<&'builders Outputs>)> {
        self.schema.functions.iter().filter_map(Builder::child).filter(move |(child, _)| split_qualified(child.definition).0 == self.name)
    }

    fn types(self) -> impl Iterator<Item = (&'builders str, &'builders Declaration<'schema>)> {
        self.schema.catalog.declarations.iter().map(|(name, own)| (name.as_str(), own)).filter(move |(name, _)| split_qualified(name).0 == self.name)
    }

    fn values(self) -> impl Iterator<Item = &'builders Type> {
        let accepted = self.schema.functions.iter().flat_map(Builder::parameters).map(|parameter| &parameter.accepted);
        accepted.chain(self.schema.catalog.declarations.values().flat_map(|own| own.body.types())).flat_map(Type::nested)
    }

    fn is_recorded(self, name: Option<&str>) -> bool { self.schema.functions.iter().any(|built| built.module == name && built.is_recorded()) }

    fn encodings(self) -> impl Iterator<Item = (&'builders str, &'builders str, Encoding)> {
        self.schema.outputs.values().flat_map(|Outputs { segment, fields }| fields.iter().map(move |(field, &encoding)| (segment.as_str(), field.as_str(), encoding)))
    }

    fn is_public(self, field: &str) -> bool {
        let stated = self.encodings().filter(|(_, own, _)| *own == field).map(|(.., encoding)| encoding).collect::<Vec<_>>();
        !stated.is_empty() && stated.into_iter().all(Encoding::is_public)
    }

    fn selection<'own, 'text>(self, built: &'own Builder<'text>) -> Option<(&'own Parameter<'text>, &'builders [Word<'schema>])> {
        built.arguments.iter().filter(|_| built.is_expression).find_map(|argument| {
            let Some(Body::Words(words)) = self.catalog().body(argument.accepted.declared()?) else { return None };
            words.iter().any(|word| self.encodings().any(|(_, field, _)| field == word.text)).then_some((argument, words.as_slice()))
        })
    }

    fn others(self) -> impl Iterator<Item = Option<&'schema str>> { self.schema.modules.iter().copied().filter(move |name| *name != self.name) }
}

#[derive(Deserialize)]
struct Document<'schema> {
    title: &'schema str,
    #[serde(default, rename = "$defs")]
    definitions: Definitions<'schema>,
}

#[derive(Debug)]
pub struct Builders<'schema> {
    catalog: Catalog<'schema>,
    functions: Vec<Builder<'schema>>,
    outputs: BTreeMap<String, Outputs>,
    modules: BTreeSet<Option<&'schema str>>,
}

impl<'schema> Builders<'schema> {
    pub fn compile(schema: &'schema schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let Document { title, mut definitions } = decode(schema.as_value()).map_err(NEVec::new)?;
        definitions.0.insert(title, decode(schema.as_value()).map_err(NEVec::new)?);
        let (annotations, shapeless) = Annotations::new(&definitions);
        let mut resolution = Resolution::new(&definitions, &annotations);
        let (built, misplaced): (Vec<_>, Vec<_>) = annotations.candidates.iter().map(|(place, candidate)| resolution.builder(*place, candidate)).partition_result();
        let functions = built.into_iter().chain(annotations.recorded.iter().flat_map(Builder::recorded)).collect::<Vec<_>>();
        let repeated = functions.iter().duplicates_by(|built| (built.module, &built.name)).map(|built| DeclarationError::new(built.source, format!("makes a second builder `{}`", built.name)));
        let ambiguous = functions.iter().cartesian_product(Language::VARIANTS).flat_map(|(built, language)| {
            let names = language.syntax().parameters(built).into_iter().duplicates();
            names.map(move |name| DeclarationError::new(built.source, format!("gives two parameters the name `{name}` in {language}")))
        });
        let catalog = Catalog::new(resolution.finish(), functions.iter().flat_map(Builder::parameters).map(|parameter| &parameter.accepted), []);
        let is_list = |value: &Type| matches!(catalog.resolved(value).0, Form::List { .. } | Form::OneOrMany { .. });
        let is_map = |value: &Type| matches!(catalog.resolved(value).0, Form::Map(_));
        let mixed = catalog.declarations.iter().filter(|(_, own)| matches!(&own.body, Body::Union(cases) if cases.iter().any(|case| is_list(&case.value) || is_map(&case.value))));
        let mixed = mixed.map(|(name, _)| DeclarationError::new(name, "holds a list or a map beside other values. Give it a field of its own, or a list of what the other cases are".to_owned()));
        let is_nested = |value: &&Type| match &value.0 {
            Form::List { item, .. } | Form::OneOrMany { item, .. } => is_list(item) || is_map(item),
            Form::Map(row) => is_map(row),
            _ => false,
        };
        let stated = functions.iter().flat_map(|built| built.parameters().map(move |parameter| (built.source, &parameter.accepted)));
        let stated = stated.chain(catalog.declarations.iter().flat_map(|(name, own)| own.body.types().into_iter().map(move |value| (name.as_str(), value))));
        let nested = stated.filter(|(_, value)| value.nested().iter().any(is_nested)).map(|(name, _)| name).unique();
        let nested = nested.map(|name| DeclarationError::new(name, "holds a list of lists or a map of maps. Declare a record for the inner one".to_owned()));
        let errors = shapeless.into_iter().chain(misplaced).chain(repeated).chain(ambiguous).chain(mixed).chain(nested).chain(annotations.faults(&definitions)).collect();
        match NEVec::try_from_vec(errors) {
            Some(errors) => Err(errors),
            None => {
                let modules = definitions.0.keys().map(|name| split_qualified(name).0).chain(functions.iter().map(|built| built.module)).collect();
                Ok(Self { catalog, functions, outputs: annotations.outputs, modules })
            }
        }
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let syntax = language.syntax();
        let files = self.modules.iter().flat_map(|&name| syntax.files(Module { schema: self, name, package, version }));
        files.map(|(path, source)| (path, [syntax.header(), &source].concat())).collect()
    }

    fn built(&self, handle: Option<&str>) -> Option<&Builder<'schema>> { self.functions.iter().find(|built| Some(built.handle.as_str()) == handle) }
}
