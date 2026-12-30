use core::error::Error;
use std::collections::BTreeMap;
use std::process::Command;

use rstest::rstest;
use serde_json::json;
use sqlx::{AssertSqlSafe, ConnectOptions};
use tempfile::TempDir;
use zirbana::{app::App, literal, project::Document};
use zirbana_configuration::{Inputs, Language, Reader, queries::Query};
use zirbana_postgres::statements::{Descriptions, describe};
use zirbana_postgres_tests::{OwnServer, image, options};

use crate::{ROOT, build_dotnet, run_command, write_csproj, write_files};

// --- [VALUES] --------------------------------------------------------------------------

const IMPORT: &str = concat!(include_str!("queries/import.sql"), "-- \u{85}\u{2028}\u{2029} \"\"\" ` ${x} \\\n");
const STATEMENTS: [(&str, &str); 4] =
    [("import", IMPORT), ("writeSample", include_str!("queries/writeSample.sql")), ("overlap", include_str!("queries/overlap.sql")), ("clear", include_str!("queries/clear.sql"))];
const NPGSQL: &str = r#"<ItemGroup><PackageReference Include="Npgsql" Version="11.0.0" /></ItemGroup>"#;
const MANIFEST: &str = r#"[workspace]

[package]
name = "carry"
edition = "2024"

[[bin]]
name = "carry"
path = "main.rs"

[dependencies]
jiff-sqlx = { version = "1", default-features = false, features = ["postgres"] }
sqlx = { version = "0.9", default-features = false, features = ["bigdecimal", "json", "postgres", "runtime-tokio", "rust_decimal", "uuid"] }
tokio = { version = "1", features = ["macros", "rt"] }
"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn command(program: &str, arguments: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(arguments);
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, "zirbana/resources.ts")]
#[case::python(Language::Python, "app_resources/__init__.py")]
#[case::csharp(Language::CSharp, "zirbana/Zirbana.g.cs")]
#[case::rust(Language::Rust, "resources/mod.rs")]
#[tokio::test]
async fn rows_carried_by_generated_queries_equal_the_rows_postgresql_holds(#[case] language: Language, #[case] path: &str) -> Result<(), Box<dyn Error>> {
    let (own, project) = (OwnServer::start(image("postgres")?, &BTreeMap::new()).await?, TempDir::new()?);
    let (folder, mut observer) = (project.path(), own.login(own.ports[0], "postgres", "postgres").await?);
    sqlx::raw_sql(include_str!("queries/tables.sql")).execute(&mut observer).await?;
    let Descriptions { statements, rejections } = describe(&mut observer, STATEMENTS.map(|(name, sql)| (name.to_owned(), sql.to_owned()))).await?;
    assert!(rejections.is_empty(), "{rejections:?}");
    let queries = statements.into_iter().map(|description| Query { resource: "db", description }).collect::<Vec<_>>();
    let app = serde_path_to_error::deserialize::<_, App>(json!({"id": "app:shop", "source": {"node": {"path": "./shop"}}, "resources": {"db": {"postgres": {}}}}))?;
    let features = ["jiff-sqlx/postgres", "sqlx/bigdecimal", "sqlx/json", "sqlx/postgres", "sqlx/rust_decimal", "sqlx/uuid"].map(str::to_owned).into();
    let rendered = Reader { path: path.into(), language, features, .. }.render(&Document::new(literal!(Name, "shop")), &app, Inputs { queries: &queries, .. });
    write_files(folder, rendered.map_err(|refusals| format!("{refusals:?}"))?)?;

    let mut program = match language {
        Language::TypeScript | Language::JavaScript => {
            let compiler = json!({"extends": format!("{ROOT}/tests/fixtures/tsconfig.json"), "compilerOptions": {"types": ["node"], "skipLibCheck": true}});
            fs_err::os::unix::fs::symlink(format!("{ROOT}/node_modules"), folder.join("node_modules"))?;
            write_files(folder, vec![
                ("tsconfig.json".into(), compiler.to_string()),
                ("package.json".into(), json!({"type": "module"}).to_string()),
                ("carry.ts".into(), include_str!("queries/carry.ts").to_owned()),
            ])?;
            run_command(Command::new(format!("{ROOT}/node_modules/.bin/tsc")).args(["--project", "."]).current_dir(folder))?;
            command("node", &["carry.ts"])
        }
        Language::Python => {
            write_files(folder, vec![("carry.py".into(), include_str!("queries/carry.py").to_owned())])?;
            run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path", ".", "app_resources", "carry.py"]).current_dir(folder))?;
            command(&format!("{ROOT}/.venv/bin/python"), &["carry.py"])
        }
        Language::CSharp => {
            write_files(folder, vec![("Program.cs".into(), include_str!("queries/Carry.cs").to_owned())])?;
            write_csproj(&folder.join("Carry.csproj"), "Exe", NPGSQL)?;
            build_dotnet(&folder.join("Carry.csproj"))?
        }
        Language::Rust => {
            write_files(folder, vec![("main.rs".into(), include_str!("queries/carry.rs").to_owned()), ("Cargo.toml".into(), MANIFEST.to_owned())])?;
            fs_err::copy(format!("{ROOT}/Cargo.lock"), folder.join("Cargo.lock"))?;
            command("cargo", &["run", "--quiet"])
        }
    };
    let [direct, pooled] = own.ports.map(|port| {
        let mut url = options(port, "postgres", &own.password, "postgres").to_url_lossy();
        url.set_query(None);
        url
    });
    run_command(program.current_dir(folder).env("DATABASE_URL", direct.as_str()).env("POOL_URL", pooled.as_str()))?;
    let fee = if language == Language::Rust { "trim_scale(fee)" } else { "fee" };
    let rows = |table: &str| format!("(SELECT jsonb_agg(to_jsonb(held) || jsonb_build_object('fee', {fee}) ORDER BY id) FROM {table} held)::text");
    let both = format!("SELECT {}, {}", rows("carried"), rows(&format!("({IMPORT})")));
    let (written, read) = sqlx::query_as::<_, (String, String)>(AssertSqlSafe(both)).fetch_one(&mut observer).await?;
    assert_eq!(written, read, "rows the program wrote, beside the rows it read");
    Ok(())
}
