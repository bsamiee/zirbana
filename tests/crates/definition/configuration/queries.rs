use core::iter;
use std::{collections::BTreeSet, path::Path, process::Command};

use heck::AsUpperCamelCase;
use rstest::rstest;
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::queries::{Place, Query, QueryError, SqlFile};
use zirbana_configuration::{Inputs, Language, Reader, RenderError};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Column, Description, Digits, Type};

use super::{Failure, ROOT, document, extension, reading, run_command, write_files};

// --- [VALUES] --------------------------------------------------------------------------

const NODE: &str = "
const client = { typed: value => value, unsafe: text => ({ parsers: () => ({ transform: () => text }) }) };
console.log(JSON.stringify(Object.values(queries.db).map(query => query(client))));
";
const PYTHON: &str = "import json; from app import queries; print(json.dumps([held.statement()[0] for held in vars(queries.db).values() if hasattr(held, 'statement')]))";
const TYPES: &str = "
from annotationlib import get_annotations
from app import queries

def types(database):
    return {name: get_annotations(getattr(held, 'statement', held)) for name, held in vars(database).items() if name[0] != '_'}

plain = types(queries.plain).values()
print(*[name for name, held in types(queries.db).items() if held and held in plain])
";

// --- [FIXTURES] ------------------------------------------------------------------------

fn query(resource: &'static str, name: &str, statement: &str, types: &[Type]) -> Query<'static> {
    let columns = iter::zip(1.., types).map(|(at, data_type)| Column { name: format!("column{at}"), data_type: data_type.clone(), is_nullable: true });
    Query { resource, description: Description { name: name.to_owned(), sql: statement.to_owned(), parameters: types.to_vec(), columns: columns.collect() } }
}

fn app() -> Result<App, Failure> { reading::app_definitions()?.into_iter().find(|app| app.id.name().as_ref() == "server").ok_or_else(|| Failure::Unplaced { project: "server".into() }) }

fn reader(language: Language, features: &[&str]) -> Reader {
    let path = if language == Language::Python { "app/__init__.py".into() } else { Path::new("app").with_extension(extension(language)) };
    Reader { path, language, features: features.iter().map(|&feature| feature.to_owned()).collect::<BTreeSet<_>>(), .. }
}

fn write(folder: &Path, language: Language, queries: &[Query<'_>]) -> Result<(), Failure> {
    let files = reader(language, &[]).render(&document(&[]), &app()?, Inputs { queries, .. }).map_err(|refusals| Failure::Refused(refusals.into()))?;
    fs_err::write(folder.join("package.json"), r#"{ "type": "module" }"#)?;
    fs_err::os::unix::fs::symlink(format!("{ROOT}/node_modules"), folder.join("node_modules"))?;
    Ok(write_files(folder, files)?)
}

fn python(folder: &Path, program: &str) -> Result<String, Failure> { run_command(Command::new(format!("{ROOT}/.venv/bin/python")).args(["-B", "-c", program]).current_dir(folder)) }

fn refusals(language: Language, features: &[&str], queries: &[Query<'_>]) -> Result<Vec<QueryError>, Failure> {
    let refused = reader(language, features).render(&document(&[]), &app()?, Inputs { queries, .. }).err().into_iter().flatten();
    Ok(refused.filter_map(|refusal| if let RenderError::Query(refusal) = refusal { Some(refusal) } else { None }).collect())
}

fn file(resource: &str, query: &str) -> SqlFile { SqlFile { resource: resource.to_owned(), query: query.to_owned() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript)]
#[case::javascript(Language::JavaScript)]
#[case::python(Language::Python)]
fn an_app_sends_the_text_of_each_sql_file_unchanged(#[case] language: Language) -> Result<(), Failure> {
    let every = ('\u{1}'..='\u{202A}').collect::<String>();
    let statements = [format!("{every}\"\"\"${{`\\\"\r\n    \n\tSELECT \""), "SELECT 1 -- \\".to_owned()];
    let queries = iter::zip(["first", "second"], &statements).map(|(name, statement)| query("db", name, statement, &[])).collect::<Vec<_>>();
    let folder = TempDir::new()?;
    write(folder.path(), language, &queries)?;
    let sent = match language {
        Language::Python => python(folder.path(), PYTHON),
        _ => run_command(Command::new("node").args(["--input-type=module", "-e", &format!("import {{ queries }} from './queries.{}'; {NODE}", extension(language))]).current_dir(folder.path())),
    };
    assert_eq!(zirbana::decoding::read::<Vec<String>>(sent?.as_bytes())?, statements);
    Ok(())
}

#[test]
fn a_python_query_keeps_its_types_beside_queries_named_after_them() -> Result<(), Failure> {
    const NAMES: [&str; 20] =
        ["any", "array", "bool", "bytes", "date", "datetime", "dict", "documents", "each", "exact", "float", "int", "list", "object", "queries", "query", "statement", "str", "time", "timedelta"];
    const BUILT_IN: [BuiltIn; 11] =
        [BuiltIn::Bool, BuiltIn::Bytea, BuiltIn::Date, BuiltIn::Timestamptz, BuiltIn::Float8, BuiltIn::Int4, BuiltIn::Time, BuiltIn::Interval, BuiltIn::Uuid, BuiltIn::Numeric(None), BuiltIn::Jsonb];
    let others = [("public", "hstore"), ("pg_catalog", "record")].map(|(schema, name)| Type::Other(QualifiedName { schema: schema.to_owned(), name: name.to_owned() }));
    let types = BUILT_IN.map(Type::BuiltIn).into_iter().chain([Type::Array(Box::new(Type::BuiltIn(BuiltIn::Text)))]).chain(others).collect::<Vec<_>>();
    let queries = NAMES.map(|name| query("db", name, "SELECT", &types)).into_iter().chain([query("plain", "sale", "SELECT", &types)]).collect::<Vec<_>>();
    let folder = TempDir::new()?;
    write(folder.path(), Language::Python, &queries)?;
    let kept = python(folder.path(), TYPES)?;
    let wanted = NAMES.iter().flat_map(|name| [format!("{}Row", AsUpperCamelCase(name)), (*name).to_owned()]).collect::<Vec<_>>();
    assert_eq!(kept.split_whitespace().collect::<Vec<_>>(), wanted);
    Ok(())
}

#[rstest]
#[case::typescript(Language::TypeScript, &[])]
#[case::python(Language::Python, &["X1"])]
#[case::csharp(Language::CSharp, &["X1"])]
#[case::rust(Language::Rust, &["X1"])]
fn a_run_reports_every_column_and_file_name_that_is_not_unique(#[case] language: Language, #[case] names: &[&str]) -> Result<(), Failure> {
    let repeated = |name: &str| Query {
        description: Description {
            columns: ["id", "total", "id"].map(|column| Column { name: column.to_owned(), data_type: Type::BuiltIn(BuiltIn::Int4), is_nullable: false }).into(),
            ..query("db", name, "SELECT", &[]).description
        },
        ..query("db", name, "SELECT", &[])
    };
    let queries = [query("db", "x1", "SELECT", &[]), repeated("first"), query("db", "x_1", "SELECT", &[]), repeated("second"), query("log", "x1", "SELECT", &[])];
    let columns = ["first", "second"].map(|name| QueryError::RepeatedColumn { file: file("db", name), column: "id".to_owned() });
    let conflicts = names.iter().map(|name| QueryError::RepeatedName { resource: "db".to_owned(), queries: ["x1", "x_1"].map(str::to_owned), name: (*name).to_owned() });
    assert_eq!(refusals(language, &["sqlx/postgres"], &queries)?, iter::chain(columns, conflicts).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn a_rust_query_is_refused_for_each_type_its_dependencies_have_no_form_for() -> Result<(), Failure> {
    let numeric = |digits| Type::BuiltIn(BuiltIn::Numeric(digits));
    let bounded = numeric(Some(Digits { precision: 8, scale: 2 }));
    let days = Type::Array(Box::new(Type::BuiltIn(BuiltIn::Date)));
    let queries = [query("db", "report", "SELECT", &[bounded, numeric(None), days]), query("db", "search", "SELECT", &[Type::BuiltIn(BuiltIn::Tsquery)])];
    let refused = |name: &str, place: Place, data_type: &str, features: &[&'static str]| QueryError::UnsupportedType {
        file: file("db", name),
        place,
        data_type: data_type.to_owned(),
        features: features.to_vec(),
    };
    let dates = &["jiff-sqlx/postgres", "sqlx/time", "sqlx/chrono"];
    let column = |name: &str| Place::Column(name.to_owned());
    assert_eq!(refusals(Language::Rust, &["sqlx/postgres", "sqlx/rust_decimal"], &queries)?, [
        refused("report", Place::Parameter(3), "date[]", dates),
        refused("report", column("column2"), "numeric", &["sqlx/bigdecimal"]),
        refused("report", column("column3"), "date[]", dates),
        refused("search", Place::Parameter(1), "tsquery", &[]),
        refused("search", column("column1"), "tsquery", &[]),
    ]);
    assert_eq!(refusals(Language::Rust, &["sqlx/postgres", "sqlx/bigdecimal", "sqlx/time"], &queries[..1])?, []);
    assert_eq!(refusals(Language::Rust, &["serde/derive"], &queries)?, [QueryError::MissingDriver]);
    let lock = query("db", "lock", "SELECT", &[Type::Other(QualifiedName { schema: "pg_catalog".to_owned(), name: "void".to_owned() })]);
    assert_eq!(refusals(Language::Rust, &["sqlx/postgres"], &[lock])?, [], "the result of `pg_notify` and of advisory locks");
    Ok(())
}
