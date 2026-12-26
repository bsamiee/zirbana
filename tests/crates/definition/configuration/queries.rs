use core::{assert_matches, iter};
use std::process::Command;

use heck::AsUpperCamelCase;
use rstest::rstest;
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::Target;
use zirbana_configuration::queries::{Query, QueryError};
use zirbana_postgres::statements::{Column, Description, Type};

use super::{Failure, extension, reading, run_command};

// --- [VALUES] --------------------------------------------------------------------------

const NODE: &str = "console.log(JSON.stringify(Object.values(queries.db).map(query => query({ unsafe: text => ({ transform: () => text }) }))));";
const PYTHON: &str = "import json; from app import queries; print(json.dumps([query()[0] for query in vars(queries.db).values() if isinstance(query, staticmethod)]))";
const TYPES: &str = "
from annotationlib import get_annotations
from app import queries

def types(database):
    return {name: get_annotations(getattr(held, '__func__', held)) for name, held in vars(database).items() if name[0] != '_'}

plain = types(queries.plain).values()
print(*[name for name, held in types(queries.db).items() if held and held in plain])
";

// --- [FIXTURES] ------------------------------------------------------------------------

fn query(resource: &'static str, name: &str, statement: &str, types: &[&str]) -> Query<'static> {
    let types = types.iter().map(|held| Type { schema: "pg_catalog".to_owned(), name: (*held).to_owned() });
    let columns = types.clone().map(|data_type| Column { name: data_type.name.clone(), data_type, is_nullable: true });
    Query { resource, statement: statement.to_owned(), description: Description { name: name.to_owned(), parameters: types.collect(), columns: columns.collect() } }
}

fn app() -> Result<App, Failure> { reading::app_definitions()?.into_iter().find(|app| app.id.name().as_ref() == "server").ok_or_else(|| Failure::Unplaced { project: "server".into() }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Target::TypeScript)]
#[case::javascript(Target::JavaScript)]
#[case::python(Target::Python)]
fn an_app_sends_the_text_of_each_sql_file_unchanged(#[case] target: Target) -> Result<(), Failure> {
    let every = ('\u{1}'..='\u{202A}').collect::<String>();
    let statements = [format!("{every}\"\"\"${{`\\\"\r\n    \n\tSELECT \""), "SELECT 1 -- \\".to_owned()];
    let queries = iter::zip(["first", "second"], &statements).map(|(name, statement)| query("db", name, statement, &[])).collect::<Vec<_>>();
    let folder = TempDir::new()?;
    fs_err::write(folder.path().join("package.json"), r#"{ "type": "module" }"#)?;
    fs_err::write(folder.path().join("app").with_extension(extension(&target)), target.render_with_queries(&app()?, &queries)?)?;
    let sent = match target {
        Target::Python => run_command(Command::new("python3").args(["-B", "-c", PYTHON]).current_dir(folder.path())),
        _ => run_command(Command::new("node").args(["--input-type=module", "-e", &format!("import {{ queries }} from './app.{}'; {NODE}", extension(&target))]).current_dir(folder.path())),
    };
    assert_eq!(zirbana::decoding::read::<Vec<String>>(sent?.as_bytes())?, statements);
    Ok(())
}

#[test]
fn a_python_query_keeps_its_types_beside_queries_named_after_them() -> Result<(), Failure> {
    const NAMES: [&str; 17] = ["any", "array", "bool", "bytes", "date", "datetime", "float", "int", "list", "object", "queries", "statement", "staticmethod", "str", "time", "timedelta", "type"];
    const HELD: [&str; 12] = ["bool", "bytea", "date", "timestamptz", "float8", "int4", "_text", "time", "interval", "uuid", "numeric", "hstore"];
    let queries = NAMES.map(|name| query("db", name, "SELECT", &HELD)).into_iter().chain([query("plain", "sale", "SELECT", &HELD)]).collect::<Vec<_>>();
    let folder = TempDir::new()?;
    fs_err::write(folder.path().join("app.py"), Target::Python.render_with_queries(&app()?, &queries)?)?;
    let kept = run_command(Command::new("python3").args(["-B", "-c", TYPES]).current_dir(folder.path()))?;
    let wanted = NAMES.iter().flat_map(|name| [format!("{}Row", AsUpperCamelCase(name)), (*name).to_owned()]).collect::<Vec<_>>();
    assert_eq!(kept.split_whitespace().collect::<Vec<_>>(), wanted);
    Ok(())
}

#[test]
fn python_refuses_two_sql_files_that_would_share_a_name() -> Result<(), Failure> {
    let queries = ["x1", "x_1"].map(|name| query("db", name, "SELECT", &[]));
    assert_matches!(Target::Python.render_with_queries(&app()?, &queries), Err(QueryError { resource, query, .. }) if resource == "db" && ["x1", "x_1"].contains(&query.as_str()));
    Ok(())
}
