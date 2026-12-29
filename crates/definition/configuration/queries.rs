use core::fmt;
use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::project::Document;
use zirbana_postgres::statements::{Description, Type, TypeName};

use crate::messages::pascal;
use crate::variables::Variables;
use crate::{Reader, Target, csharp, python, rust, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATEMENTS]

#[derive(Debug)]
pub struct Query<'app> {
    pub resource: &'app str,
    pub statement: String,
    pub description: Description,
}

impl Query<'_> {
    pub(crate) fn databases(queries: &[Self]) -> BTreeMap<&str, Vec<&Self>> { grouped(queries.iter().map(|query| (query.resource, [query]))) }

    pub(crate) fn file(&self) -> SqlFile { SqlFile { resource: self.resource.to_owned(), query: self.description.name.clone() } }

    pub(crate) fn types(&self) -> impl Iterator<Item = &Type> { iter::chain(&self.description.parameters, self.description.columns.iter().map(|column| &column.data_type)) }
}

pub(crate) enum Shape<'query> {
    Scalar(&'query Type),
    Array(&'query Type),
}

impl<'query> From<&'query Type> for Shape<'query> {
    fn from(data_type: &'query Type) -> Self {
        match base(data_type) {
            Type::Array(element) => Self::Array(element),
            scalar => Self::Scalar(scalar),
        }
    }
}

impl<'query> Shape<'query> {
    pub(crate) fn scalar(&self) -> &'query Type {
        match self {
            Self::Scalar(scalar) => scalar,
            Self::Array(element) => base(element),
        }
    }
}

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlFile {
    pub resource: String,
    pub query: String,
}

impl fmt::Display for SqlFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "`{}.sql` of `{}`", self.query, self.resource) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Parameter(usize),
    Column(String),
}

impl fmt::Display for Place {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parameter(number) => write!(formatter, "takes `${number}`"),
            Self::Column(name) => write!(formatter, "returns `{name}`"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    #[error("{file} returns more than one column named `{column}`. Give each a name of its own with `AS`")]
    RepeatedColumn { file: SqlFile, column: String },
    #[error("{} and {} both become `{name}`. Rename one of the two files", .files[0], .files[1])]
    RepeatedName { files: [SqlFile; 2], name: String },
    #[error("{file} {place} of type `{data_type}`, {}", remedy(.features))]
    UnsupportedType { file: SqlFile, place: Place, data_type: String, features: Vec<&'static str> },
    #[error("SQL queries need `sqlx` with its feature `postgres` among the dependencies of the app, neither optional nor renamed")]
    MissingDriver,
}

fn remedy(features: &[&str]) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match features {
        [] => formatter.write_str("for which `sqlx` has no type. Cast it to `text`"),
        features =>
            write!(formatter, "which needs the feature {}. Enable it in `Cargo.toml`, or cast to `text`", features.iter().format_with(" or ", |feature, format| format(&format_args!("`{feature}`")))),
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Reader {
    pub fn render_with_queries(&self, document: &Document, app: &App, queries: &[Query<'_>]) -> Result<Vec<(PathBuf, String)>, NEVec<QueryError>> {
        let [_, ..] = queries else { return Ok(self.render(document, app)) };
        let variables = &Variables::new(document, app, self.library);
        let file = self.path.with_file_name(self.target.layout().queries);
        let (refusals, declaration, files) = match self.target {
            Target::TypeScript => (repetitions(queries, str::to_owned), "", vec![(file, typescript::queries::render(variables, queries, true))]),
            Target::JavaScript => {
                let types = (file.with_extension("d.ts"), typescript::queries::declarations(variables, queries));
                (repetitions(queries, str::to_owned), "", vec![types, (file, typescript::queries::render(variables, queries, false))])
            }
            Target::Python => {
                let runtime = (file.with_file_name(python::queries::RUNTIME).with_extension("py"), python::queries::runtime(variables));
                (repetitions(queries, pascal), "", vec![runtime, (file, python::queries::render(variables, queries))])
            }
            Target::CSharp => (repetitions(queries, pascal), "", vec![(file, csharp::queries::render(variables, queries))]),
            Target::Rust => {
                let (text, unsupported) = rust::queries::render(variables, queries, &self.features);
                (iter::chain(repetitions(queries, pascal), unsupported).collect(), "\npub mod queries;\n", vec![(file, text)])
            }
        };
        match NEVec::try_from_vec(refusals) {
            Some(refusals) => Err(refusals),
            None => Ok(iter::chain(self.files(variables, format!("{}{declaration}", self.target.reader(variables))), files).collect()),
        }
    }
}

fn repetitions(queries: &[Query<'_>], identifier: fn(&str) -> String) -> Vec<QueryError> {
    let columns = queries.iter().flat_map(|query| {
        let names = query.description.columns.iter().map(|column| &column.name).duplicates();
        names.map(|column| QueryError::RepeatedColumn { file: query.file(), column: column.clone() })
    });
    let named = grouped::<_, _, Vec<_>>(queries.iter().map(|query| ((query.resource, identifier(&query.description.name)), [query])));
    let names = named.into_iter().flat_map(|((_, name), queries)| {
        let files = queries.iter().map(|query| query.file()).collect_vec();
        files.iter().tuple_windows().map(|(first, second)| QueryError::RepeatedName { files: [first.clone(), second.clone()], name: name.clone() }).collect_vec()
    });
    iter::chain(columns, names).collect()
}

pub(crate) fn base(data_type: &Type) -> &Type {
    match data_type {
        Type::Domain { base: inner, .. } => base(inner),
        Type::BuiltIn(_) | Type::Array(_) | Type::Enumeration { .. } | Type::Composite { .. } | Type::Range { .. } | Type::Other(_) => data_type,
    }
}

pub(crate) fn enumerations<'query>(queries: &[&'query Query<'_>]) -> Vec<(&'query TypeName, &'query [String])> {
    let scalars = queries.iter().flat_map(|query| query.types()).map(|data_type| Shape::from(data_type).scalar());
    let enumerations = scalars.filter_map(|scalar| if let Type::Enumeration { name, labels } = scalar { Some((name, labels.as_slice())) } else { None });
    enumerations.unique_by(|(name, _)| (&name.schema, &name.name)).collect()
}

pub(crate) fn type_name(data_type: &Type) -> String {
    match data_type {
        Type::BuiltIn(built_in) => <&str>::from(built_in).to_owned(),
        Type::Array(element) => format!("{}[]", type_name(element)),
        Type::Domain { name, .. } | Type::Enumeration { name, .. } | Type::Composite { name, .. } | Type::Range { name, .. } | Type::Other(name) => format!("{}.{}", name.schema, name.name),
    }
}
