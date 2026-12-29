use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::{Tokens, lang::Lang};
use heck::ToLowerCamelCase;
use itertools::Itertools;
use nonempty_collections::NEVec;
use strum::VariantArray;
use zirbana::schema::Outputs;

use crate::builders::csharp::CSharp;
use crate::builders::definitions::Document;
use crate::builders::python::Python;
use crate::builders::resolution::{Builder, Child, Definition, Schema, Type};
use crate::builders::rust::Rust;
use crate::builders::typescript::TypeScript;
use crate::schema::{DeclarationError, decode};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod declarations;
mod definitions;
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
    fn builders(self) -> impl Iterator<Item = &'builders Builder<'schema>> { self.schema.functions.iter().filter(move |built| built.module == self.name) }

    fn children(self) -> impl Iterator<Item = (&'builders Child<'schema>, Option<&'builders Outputs>)> {
        self.schema.functions.iter().filter_map(Builder::child).filter(move |(child, _)| split_qualified(child.definition).0 == self.name)
    }

    fn types(self) -> impl Iterator<Item = (&'builders str, Named<'builders, 'schema>)> {
        let parameters = self.schema.functions.iter().flat_map(Builder::parameters);
        let named = parameters.fold(BTreeMap::new(), |named, parameter| self.schema.reach(named, &parameter.accepted));
        named.into_iter().filter(move |(name, _)| split_qualified(name).0 == self.name)
    }
}

#[derive(Clone, Copy)]
struct Named<'builders, 'schema> {
    description: Option<&'schema str>,
    value: &'builders Type<'schema>,
    is_expression: bool,
}

#[derive(Debug)]
pub struct Builders<'schema> {
    definitions: BTreeMap<&'schema str, Definition<'schema>>,
    functions: Vec<Builder<'schema>>,
}

impl<'schema> Builders<'schema> {
    pub fn compile(schema: &'schema schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let Document { title, definitions: mut nodes } = decode(schema.as_value()).map_err(NEVec::new)?;
        nodes.insert(title, decode(schema.as_value()).map_err(NEVec::new)?);
        let (declared, shapeless) = Schema::new(nodes);
        let (builders, misplaced): (Vec<_>, Vec<_>) = declared.builders().partition_result();
        let repeated = builders.iter().duplicates_by(|built| (built.module, &built.name)).map(|built| DeclarationError::new(built.source, format!("makes a second builder `{}`", built.name)));
        let ambiguous = builders.iter().cartesian_product(Language::VARIANTS).flat_map(|(built, language)| {
            let names = language.syntax().parameters(built).into_iter().duplicates();
            names.map(move |name| DeclarationError::new(built.source, format!("gives two parameters the name `{name}` in {language}")))
        });
        let errors = shapeless.into_iter().chain(misplaced).chain(repeated).chain(ambiguous).chain(declared.unresolved()).collect();
        NEVec::try_from_vec(errors).map_or_else(|| Ok(Self { definitions: declared.definitions().collect(), functions: builders }), Err)
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let syntax = language.syntax();
        let files = self.modules().into_iter().flat_map(|name| syntax.files(Module { schema: self, name, package, version }));
        files.map(|(path, source)| (path, [syntax.header(), &source].concat())).collect()
    }

    fn modules(&self) -> BTreeSet<Option<&'schema str>> { self.definitions.keys().map(|name| split_qualified(name).0).chain(self.functions.iter().map(|built| built.module)).collect() }

    fn built(&self, handle: &Type<'_>) -> Option<&Builder<'schema>> { self.functions.iter().find(|built| matches!(handle, Type::Handle(name) if *name == built.handle)) }

    fn reach<'types>(&'types self, named: BTreeMap<&'types str, Named<'types, 'schema>>, value: &'types Type<'schema>) -> BTreeMap<&'types str, Named<'types, 'schema>> {
        let own = match value {
            Type::Definition(name) | Type::Expression { name, .. } =>
                self.definitions.get(name).map(|own| (*name, Named { description: own.description, value: &own.value, is_expression: own.is_expression })),
            Type::Record(record) => Some((record.name.as_str(), Named { description: record.description, value, is_expression: false })),
            _ => None,
        };
        match own {
            Some((name, _)) if named.contains_key(name) => named,
            _ => {
                let aliased = own.map(|(_, own)| own.value).filter(|own| matches!(own, Type::Definition(_)));
                let children = own.map_or(value, |(_, own)| own.value).children();
                let named = named.into_iter().chain(own).collect();
                aliased.into_iter().chain(children).fold(named, |named, child| self.reach(named, child))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split_qualified(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

fn is_identifier(key: &str) -> bool { key.starts_with(|first: char| first.is_ascii_lowercase()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }

fn function_name(source: &str) -> String { split_qualified(source).1.to_lower_camel_case() }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
