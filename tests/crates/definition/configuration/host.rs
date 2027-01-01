use core::error::Error;

use rstest::rstest;
use sqlx::{AssertSqlSafe, ConnectOptions};
use zirbana_configuration::{Language, Library, queries::Query};
use zirbana_declarations::{backend, postgres};
use zirbana_postgres::connection::Access;
use zirbana_postgres::pgbouncer::{PoolerLimits, UserLimits};
use zirbana_postgres::statements::{Descriptions, describe};
use zirbana_postgres_tests::{OwnServer, options};

use crate::programs::{Project, reader, run_command, shop};

// --- [VALUES] --------------------------------------------------------------------------

const NPGSQL: &str = r#"<Project><ItemGroup><PackageReference Include="Npgsql" Version="11.0.0" /></ItemGroup></Project>"#;
const SQLX: [&str; 6] = ["jiff-sqlx/postgres", "sqlx/bigdecimal", "sqlx/json", "sqlx/postgres", "sqlx/rust_decimal", "sqlx/uuid"];

const MANIFEST: &str = r#"[workspace]

[package]
name = "shop"
edition = "2024"

[[bin]]
name = "shop"
path = "main.rs"

[dependencies]
jiff-sqlx = { version = "1", default-features = false, features = ["postgres"] }
sqlx = { version = "0.9", default-features = false, features = ["bigdecimal", "json", "postgres", "runtime-tokio", "rust_decimal", "uuid"] }
tokio = { version = "1", features = ["macros", "rt"] }
"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, &["allowImportingTsExtensions"], &[("shop/main.ts", include_str!("queries/carry.ts"))])]
#[case::python(Language::Python, &[], &[("shop/main.py", include_str!("queries/carry.py"))])]
#[case::csharp(Language::CSharp, &[], &[("shop/Directory.Build.props", NPGSQL), ("shop/Program.cs", include_str!("queries/Carry.cs"))])]
#[case::rust(Language::Rust, &SQLX, &[("shop/Cargo.toml", MANIFEST), ("shop/main.rs", include_str!("queries/carry.rs"))])]
#[tokio::test]
async fn rows_carried_by_generated_queries_equal_the_rows_postgresql_holds(#[case] language: Language, #[case] features: &[&str], #[case] files: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    const IMPORT: &str = concat!(include_str!("queries/import.sql"), "-- \u{85}\u{2028}\u{2029} \"\"\" ` ${x} \\\n");
    const STATEMENTS: [(&str, &str); 4] =
        [("import", IMPORT), ("writeSample", include_str!("queries/writeSample.sql")), ("overlap", include_str!("queries/overlap.sql")), ("clear", include_str!("queries/clear.sql"))];
    let own = OwnServer::start().await?;
    let mut observer = own.login(own.port, "postgres", "postgres").await?;
    sqlx::raw_sql(include_str!("queries/tables.sql")).execute(&mut observer).await?;
    let Descriptions { statements, rejections } = describe(&mut observer, STATEMENTS.map(|(name, sql)| (name.to_owned(), sql.to_owned()))).await?;
    assert!(rejections.is_empty(), "{rejections:?}");
    let queries = statements.into_iter().map(|description| Query { resource: "db", description }).collect::<Vec<_>>();
    let project = Project::new(language, files.iter().copied())?;
    project.generate(&reader(language, Library::Embedded, features), &backend("readers").apps(shop(language).resources("db", postgres())), &queries).await?;

    let (pooler, administrator) = (own.beside("beside")?, UserLimits { pool_size: 4, connections: 4, clients: 100 });
    own.pool(&pooler, &["postgres"], PoolerLimits { clients: 100, users: [("postgres".to_owned(), administrator)].into() }, None).await?;
    let [direct, pooled] = [(own.port, Access::Session), (pooler.console.port, Access::Transaction)].map(|(port, access)| {
        let mut url = options(port, "postgres", &own.password, &access.name("postgres")).to_url_lossy();
        url.set_query(None);
        url
    });
    run_command(project.build()?.env("CARGO_NET_OFFLINE", "false").env("DATABASE_URL", direct.as_str()).env("POOL_URL", pooled.as_str()))?;
    let fee = if language == Language::Rust { "trim_scale(fee)" } else { "fee" };
    let rows = |table: &str| format!("(SELECT jsonb_agg(to_jsonb(held) || jsonb_build_object('fee', {fee}) ORDER BY id) FROM {table} held)::text");
    let both = format!("SELECT {}, {}", rows("carried"), rows(&format!("({IMPORT})")));
    let (written, read) = sqlx::query_as::<_, (String, String)>(AssertSqlSafe(both)).fetch_one(&mut observer).await?;
    assert_eq!(written, read, "rows the program wrote, beside the rows it read");
    Ok(())
}
