use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use strum::VariantArray;
use zirbana::resource::connection::Encoding;
use zirbana::resource::message::Subschema;
use zirbana::schema::Outputs;

use crate::builders::annotations::{Annotations, Child, Definitions};
use crate::builders::csharp::CSharp;
use crate::builders::declarations::{Catalog, Target, split_qualified};
use crate::builders::python::Python;
use crate::builders::resolution::{Builder, Parameter, Resolution};
use crate::builders::rust::Rust;
use crate::builders::typescript::TypeScript;
use crate::errors::{DeclarationError, decode};
use crate::types::{Body, Declaration, Shape, Type, Word};

// --- [MODULES] -------------------------------------------------------------------------

mod annotations;
mod csharp;
mod declarations;
mod lowering;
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

    fn parameters(&self, builder: &Builder) -> Vec<String>;

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)>;
}

#[derive(Clone, Copy)]
struct Module<'builders> {
    schema: &'builders Builders,
    name: Option<&'builders str>,
    package: &'builders str,
    version: &'builders str,
}

impl<'builders> Module<'builders> {
    const fn catalog(self) -> &'builders Catalog { &self.schema.catalog }

    fn builders(self) -> impl Iterator<Item = &'builders Builder> { self.schema.functions.iter().filter(move |built| built.module.as_deref() == self.name) }

    fn children(self) -> impl Iterator<Item = (&'builders Child, Option<&'builders Outputs>)> {
        self.schema.functions.iter().filter_map(Builder::child).filter(move |(child, _)| split_qualified(&child.definition).0 == self.name)
    }

    fn types(self) -> impl Iterator<Item = (&'builders str, &'builders Declaration)> {
        self.schema.catalog.types.declarations.iter().map(|(name, own)| (name.as_str(), own)).filter(move |(name, _)| split_qualified(name).0 == self.name)
    }

    fn nominal_types(self) -> impl Iterator<Item = (&'builders str, &'builders Declaration)> { self.types().filter(move |(name, _)| self.catalog().is_nominal(name)) }

    fn values(self) -> impl Iterator<Item = &'builders Type> { self.schema.values().flat_map(|(_, value)| value.parts()) }

    fn referenced(self) -> BTreeSet<Option<&'builders str>> {
        let values = self.types().flat_map(|(_, own)| own.body.annotations()).chain(self.builders().flat_map(Builder::parameters).map(|parameter| &parameter.accepted));
        let names = values.flat_map(Type::names).map(String::as_str).filter(|name| !matches!(self.catalog().targets.get(*name), Some(Target::Word(_))));
        let related = self.builders().flat_map(|built| {
            let parts = built.parts.iter().map(|part| part.handle.as_str()).chain(built.rows().filter_map(|(_, rows)| rows.definition.as_deref()));
            parts.chain(built.child().map(|(child, _)| child.definition.as_str())).collect_vec()
        });
        names.chain(related).map(|name| split_qualified(name).0).collect()
    }

    fn is_recorded(self, name: Option<&str>) -> bool { self.schema.functions.iter().any(|built| built.module.as_deref() == name && built.is_recorded()) }

    fn encodings(self) -> impl Iterator<Item = (&'builders str, &'builders str, Encoding)> {
        self.schema.outputs.values().flat_map(|Outputs { segment, fields }| fields.iter().map(move |(field, &encoding)| (segment.as_str(), field.as_str(), encoding)))
    }

    fn is_public(self, field: &str) -> bool {
        let stated = self.encodings().filter(|(_, own, _)| *own == field).map(|(.., encoding)| encoding).collect_vec();
        !stated.is_empty() && stated.into_iter().all(Encoding::is_public)
    }

    fn selection<'own>(self, built: &'own Builder) -> Option<(&'own Parameter, &'builders [Word])> {
        built.arguments.iter().filter(|_| built.is_expression).find_map(|argument| {
            let Some(Body::Words { words, .. }) = self.catalog().body(argument.accepted.declared()?) else { return None };
            words.iter().any(|word| self.encodings().any(|(_, field, _)| field == word.text)).then_some((argument, words.as_slice()))
        })
    }

    fn others(self) -> impl Iterator<Item = Option<&'builders str>> { self.schema.modules.iter().map(Option::as_deref).filter(move |name| *name != self.name) }
}

#[derive(Debug)]
pub struct Builders {
    catalog: Catalog,
    functions: Vec<Builder>,
    outputs: BTreeMap<String, Outputs>,
    modules: BTreeSet<Option<String>>,
}

impl Builders {
    pub fn compile(schema: &schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let whole = decode::<Subschema>(schema.as_value()).map_err(NEVec::new)?;
        let title = whole.title.clone().ok_or_else(|| NEVec::new(DeclarationError::new("title", "is missing, which names the record of the whole schema")))?;
        let definitions = schema.get("$defs").map(decode::<Definitions>).transpose().map_err(NEVec::new)?;
        let definitions = Definitions(definitions.into_iter().flat_map(|definitions| definitions.0).chain([(title, whole)]).collect());
        let (annotations, shapeless) = Annotations::new(&definitions);
        let resolution = Resolution::new(&definitions, &annotations);
        let (built, misplaced): (Vec<_>, Vec<_>) = annotations.candidates.iter().map(|(place, candidate)| resolution.builder(*place, candidate)).partition_result();
        let functions = built.into_iter().chain(annotations.recorded.iter().flat_map(Builder::recorded)).collect_vec();
        let modules = definitions.0.keys().map(|name| split_qualified(name).0.map(str::to_owned)).chain(functions.iter().map(|built| built.module.clone())).collect();
        let faults = annotations.faults(&definitions);
        let builders = Self { catalog: resolution.catalog, functions, outputs: annotations.outputs, modules };
        let errors = shapeless.into_iter().chain(misplaced).chain(builders.faults()).chain(faults).collect();
        NEVec::try_from_vec(errors).map_or(Ok(builders), Err)
    }

    pub fn render(&self, language: Language, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let syntax = language.syntax();
        let files = self.modules.iter().flat_map(|name| syntax.files(Module { schema: self, name: name.as_deref(), package, version }));
        files.map(|(path, source)| (path, [syntax.header(), &source].concat())).collect()
    }

    fn built(&self, handle: Option<&str>) -> Option<&Builder> { self.functions.iter().find(|built| Some(built.handle.as_str()) == handle) }

    fn values(&self) -> impl Iterator<Item = (&str, &Type)> {
        let accepted = self.functions.iter().flat_map(|built| built.parameters().map(|parameter| (built.source.as_str(), &parameter.accepted)));
        accepted.chain(self.catalog.types.declarations.iter().flat_map(|(name, own)| own.body.annotations().into_iter().map(move |value| (name.as_str(), value))))
    }

    fn faults(&self) -> Vec<DeclarationError> {
        let repeated = self.functions.iter().duplicates_by(|built| (&built.module, &built.name)).map(|built| DeclarationError::new(&built.source, format!("makes a second builder `{}`", built.name)));
        let ambiguous = self.functions.iter().cartesian_product(Language::VARIANTS).flat_map(|(built, language)| {
            let names = language.syntax().parameters(built).into_iter().duplicates();
            names.map(move |name| DeclarationError::new(&built.source, format!("gives two parameters the name `{name}` in {language}")))
        });
        let is_list = |value: &Type| self.catalog.resolved(value).item().or_else(|| self.catalog.one_of_many(value)).is_some();
        let is_map = |value: &Type| self.catalog.resolved(value).row().is_some();
        let unions = self.catalog.types.declarations.iter().filter(|(name, _)| self.catalog.one_of_many(&Type(Shape::Named((*name).clone()))).is_none());
        let mixed = unions.filter(|(_, own)| own.body.cases().iter().any(|case| is_list(&case.annotation) || is_map(&case.annotation)));
        let mixed = mixed.map(|(name, _)| DeclarationError::new(name, "holds a list or a map beside other values. Give it a field of its own, or a list of what the other cases are"));
        let is_nested = |value: &Type| value.item().or_else(|| self.catalog.one_of_many(value)).is_some_and(|item| is_list(item) || is_map(item)) || value.row().is_some_and(is_map);
        let nested = self.values().filter(|(_, value)| value.parts().into_iter().any(is_nested)).map(|(name, _)| name).unique();
        let nested = nested.map(|name| DeclarationError::new(name, "holds a list of lists or a map of maps. Declare a record for the inner one"));
        repeated.chain(ambiguous).chain(mixed).chain(nested).collect()
    }
}
