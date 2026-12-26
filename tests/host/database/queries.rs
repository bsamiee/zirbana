use core::assert_matches;
use core::error::Error;
use core::fmt::Debug;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, any};
use proptest::sample::select;
use proptest::test_runner::TestRunner;
use proptest::{prop_assert, prop_oneof};
use rstest::rstest;
use serde_json::json;
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection, Row, ValueRef};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::runtime::Builder;
use tokio::time::timeout;
use zirbana::app::App;
use zirbana_configuration::Target;
use zirbana_configuration::queries::Query;
use zirbana_deployment::development::sessions::Broker;
use zirbana_deployment::host::{Host, Run, processors};
use zirbana_deployment::requests::defined;
use zirbana_deployment::{DeploymentError, configuration};
use zirbana_leases::LeaseKey;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{DescribeError, Position, describe};

use super::server::options;
use super::settings::Own;
use crate::support::services::LocalServices;
use crate::support::{home, own_home, session, shared};

// --- [FIXTURES] ------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const SDK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana");
const TYPESCRIPT: &[&[&str]] = &[&[concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/.bin/tsc"), "--project", "."], &["node", "carry.ts"]];
const PYTHON: &[&[&str]] = &[&["ty", "check", "--project", ROOT, "--extra-search-path", ".", "resources.py"], &[concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), "carry.py"]];

const NULLS: &str = "
CREATE TABLE sold (required text NOT NULL, optional text);
CREATE TABLE unchecked (required text, optional text);
CREATE TABLE parent (required text, optional text, CONSTRAINT own NOT NULL required NO INHERIT);
CREATE TABLE child () INHERITS (parent);
CREATE TABLE ruled (required text NOT NULL, optional text);
CREATE RULE elsewhere AS ON INSERT TO ruled DO INSTEAD INSERT INTO sold VALUES ('r') RETURNING NULL::text, optional;
CREATE EXTENSION postgres_fdw;
DO $$ BEGIN EXECUTE format('CREATE SERVER here FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host ''127.0.0.1'', dbname %L)', current_database()); END $$;
CREATE USER MAPPING FOR CURRENT_USER SERVER here;
CREATE FOREIGN TABLE remote (required text NOT NULL, optional text) SERVER here OPTIONS (table_name 'unchecked');
CREATE VIEW shown AS SELECT sold.required, sold.optional FROM sold RIGHT JOIN (VALUES (1)) one ON false;
INSERT INTO sold VALUES ('a');
INSERT INTO unchecked VALUES (NULL);
INSERT INTO child VALUES (NULL);
ALTER TABLE unchecked ADD CONSTRAINT late NOT NULL required NOT VALID;
";

const TABLES: &[(&str, bool)] = &[("sold", true), ("unchecked", false), ("parent", false), ("remote", false), ("shown", false)];
const JOINS: &[&str] = &["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"];
const WRAPS: &[(&str, bool)] = &[
    ("(SELECT * FROM @ s)", true),
    ("(WITH w AS MATERIALIZED (SELECT * FROM @ s) SELECT * FROM w)", true),
    ("(SELECT * FROM @ s UNION ALL SELECT * FROM sold)", false),
    ("(SELECT required, optional FROM @ s GROUP BY ROLLUP (required, optional))", false),
    ("(SELECT required, optional FROM @ s GROUP BY CUBE (required, optional))", false),
    ("(SELECT required, optional FROM @ s GROUP BY GROUPING SETS ((required), (optional)))", false),
];
const CHANGES: &[(&str, bool)] = &[
    ("INSERT INTO ruled VALUES ('c') RETURNING required, optional", false),
    ("UPDATE sold SET optional = NULL RETURNING required, optional", true),
    ("DELETE FROM sold RETURNING new.required, new.optional", false),
    ("INSERT INTO sold VALUES ('b') RETURNING old.required, optional", false),
    ("MERGE INTO sold USING sold s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING s.required, s.optional", false),
];
const REFUSED: &[(&str, &str)] = &[("absent", "42703"), ("absent()", "42883"), (")", "42601")];

fn statements() -> impl Strategy<Value = (String, bool)> {
    let relations = select(TABLES).prop_map(|(table, is_plain)| (table.to_owned(), is_plain)).prop_recursive(3, 8, 2, |inner| {
        let joined = (inner.clone(), inner.clone(), select(JOINS), any::<bool>()).prop_map(|((left, is_left_plain), (right, is_right_plain), join, matches)| {
            (format!("(SELECT l.required, r.optional FROM {left} l {join} {right} r ON {matches})"), join == "JOIN" && is_left_plain && is_right_plain)
        });
        prop_oneof![joined, (inner, select(WRAPS)).prop_map(|((from, is_plain), (wrap, keeps))| (wrap.replace('@', &from), is_plain && keeps))]
    });
    prop_oneof![
        8 => relations.prop_map(|(from, is_plain)| (format!("SELECT * FROM {from} held"), is_plain)),
        1 => select(CHANGES).prop_map(|(change, is_plain)| (change.to_owned(), is_plain)),
    ]
}

fn on_postgresql<T: Debug + 'static>(cases: &impl Strategy<Value = T>, holds: &impl AsyncFn(&mut PgConnection, T) -> Result<(), TestCaseError>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let opening = runtime.block_on(async {
        let server = shared::postgres().await?;
        let pool = server.pool("statements").await?;
        sqlx::raw_sql(NULLS).execute(&pool).await?;
        Ok::<_, Box<dyn Error>>((server, pool))
    });
    let (server, pool) = opening?;
    TestRunner::new(ProptestConfig::with_cases(256)).run(cases, |case| {
        runtime.block_on(async {
            let mut transaction = pool.begin().await?;
            holds(&mut transaction, case).await?;
            Ok(transaction.rollback().await?)
        })
    })?;
    Ok(runtime.block_on(server.dropped(&pool))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DESCRIPTIONS]

#[test]
fn a_column_is_called_required_only_where_no_row_holds_null() -> Result<(), Box<dyn Error>> {
    on_postgresql(&statements(), &async |connection, (sql, is_plain)| {
        let columns = describe(connection, "drawn", AssertSqlSafe(sql.as_str())).await?.columns;
        let rows = sqlx::query(AssertSqlSafe(sql.as_str())).fetch_all(connection).await?;
        let holds_null = |at: usize| rows.iter().any(|row| row.try_get_raw(at).is_ok_and(|value| value.is_null()));
        let wrong = columns.iter().enumerate().filter(|(at, column)| !column.is_nullable && holds_null(*at)).map(|(_, column)| column.name.as_str()).collect::<Vec<_>>();
        prop_assert!(wrong.is_empty(), "null in {wrong:?}, described as required, from {sql}");
        prop_assert!(!is_plain || columns.first().is_some_and(|required| !required.is_nullable), "a NOT NULL column described as nullable, from {sql}");
        Ok(())
    })
}

#[test]
fn a_refused_statement_is_placed_at_the_character_postgresql_refuses() -> Result<(), Box<dyn Error>> {
    let refused = (vec("[a-zé🎷\t ]{0,8}", 0..4), "[a-zé🎷 ]{0,8}", select(REFUSED));
    on_postgresql(&refused, &async |connection, (comments, text, (term, state))| {
        let before = format!("SELECT '{text}', ");
        let at = Position { line: comments.len() + 1, column: before.chars().count() + 1 };
        let sql = comments.iter().map(|comment| format!("-- {comment}\n")).chain([before, term.to_owned()]).collect::<String>();
        let answer = describe(connection, "drawn", AssertSqlSafe(sql.as_str())).await;
        let is_placed = matches!(&answer, Err(DescribeError::Rejected { position, error, .. }) if (*position, error.code()) == (Some(at), state));
        prop_assert!(is_placed, "{answer:?} where {state} belongs at {at:?} of {sql}");
        Ok(())
    })
}

// --- [CLIENTS]

#[rstest]
#[case::typescript(Target::TypeScript, "zirbana/resources.ts", TYPESCRIPT)]
#[case::python(Target::Python, "resources.py", PYTHON)]
#[tokio::test]
async fn rows_carried_by_generated_queries_equal_the_rows_postgresql_holds(#[case] target: Target, #[case] module: &str, #[case] commands: &[&[&str]]) -> Result<(), Box<dyn Error>> {
    const IMPORT: &str = include_str!("../fixtures/queries/import.sql");
    let (own, folder) = (Own::start("host-queries", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?, tempfile::tempdir()?);
    let mut observer = own.login(own.ports[0], "postgres").await?;
    sqlx::raw_sql(include_str!("../fixtures/queries/tables.sql")).execute(&mut observer).await?;
    let mut queries = Vec::new();
    for (name, statement) in [("import", IMPORT), ("writeSample", include_str!("../fixtures/queries/writeSample.sql"))] {
        let description = describe(&mut observer, name, statement).await?;
        queries.push(Query { resource: "db", statement: statement.to_owned(), description });
    }
    let app = serde_path_to_error::deserialize::<_, App>(json!({"id": "app:shop", "source": {"node": {"path": "./shop"}}, "resources": {"db": {"postgres": {}}}}))?;
    let compiler = json!({"extends": format!("{ROOT}/tests/fixtures/tsconfig.json"), "compilerOptions": {"types": ["node"], "skipLibCheck": true}});
    fs_err::create_dir(folder.path().join("zirbana"))?;
    fs_err::os::unix::fs::symlink(format!("{ROOT}/node_modules"), folder.path().join("node_modules"))?;
    let files = [("tsconfig.json", compiler.to_string()), ("package.json", json!({"type": "module"}).to_string()), (module, target.render_with_queries(&app, &queries)?)];
    files.into_iter().try_for_each(|(file, text)| fs_err::write(folder.path().join(file), text))?;
    ["carry.ts", "carry.py"].into_iter().try_for_each(|file| fs_err::copy(format!("{ROOT}/tests/host/fixtures/queries/{file}"), folder.path().join(file)).map(drop))?;

    let [direct, pooled] = own.ports.map(|port| {
        let mut url = options(port, "postgres", own.server().endpoints.password, "postgres").to_url_lossy();
        url.set_query(None);
        url
    });
    for (program, arguments) in commands.iter().filter_map(|command| command.split_first()) {
        let ran = Command::new(program).args(arguments).current_dir(&folder).env("DATABASE_URL", direct.as_str()).env("POOL_URL", pooled.as_str()).kill_on_drop(true).output().await?;
        assert!(ran.status.success(), "{program}: {}\n{}\n{}", ran.status, String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
    }
    let ordered = format!("SELECT (SELECT jsonb_agg(to_jsonb(c) ORDER BY id) FROM carried c)::text, (SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM ({IMPORT}) s)::text");
    let (written, read) = sqlx::query_as::<_, (String, String)>(AssertSqlSafe(ordered)).fetch_one(&mut observer).await?;
    assert_eq!(written, read, "rows the program wrote, beside the rows it read");
    Ok(())
}

// --- [GENERATION]

#[tokio::test]
async fn a_generation_that_fails_for_one_app_changes_the_file_of_none() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const EXACT: &str = "SELECT name FROM title WHERE name = $1";
    const SIMILAR: &str = "SELECT name\nFROM title\nWHERE name % $1";
    let (services, short) = (LocalServices::new("generation").await?, home()?);
    let host = &Host { home: short.path().to_owned(), ..services.host.clone() };
    own_home(&services.docker, &host.home)?;
    let mut leases = session(&host.home).await?;
    let broker = Broker::connect(&host.home, &host.engine, &services.docker).await?;
    let holder = Box::pin(broker.hold(&LeaseKey::of_this_process()?)).await?;
    fs_err::create_dir(host.root.join("node_modules"))?;
    fs_err::os::unix::fs::symlink(SDK, host.root.join("node_modules/zirbana"))?;
    fs_err::copy(format!("{ROOT}/tests/host/fixtures/generation.ts"), host.root.join("backend.ts"))?;
    for folder in APPS.map(|app| host.root.join(app)) {
        ["sql", "queries"].into_iter().try_for_each(|name| fs_err::create_dir_all(folder.join(name)))?;
        fs_err::write(folder.join("package.json"), json!({"type": "module"}).to_string())?;
        fs_err::write(folder.join("sql/title.sql"), "CREATE TABLE title (name text NOT NULL);")?;
    }
    let search = |app: &str, sql: &str| fs_err::write(host.root.join(app).join("queries/search.sql"), sql);
    let files = || APPS.map(|app| fs_err::read_to_string(host.root.join(app).join("zirbana/resources.ts")).ok());
    let generated = async || {
        let run = Run::new("generate", Timestamp::now());
        let writing = defined(&run, host, async |_, definition| {
            let document = definition.document();
            Box::pin(configuration::write(document, &document.apps, host, processors())).await
        });
        Box::pin(writing).await
    };

    search("catalog", EXACT)?;
    search("shop", EXACT)?;
    generated().await?;
    let before = files();
    assert!(before.iter().all(Option::is_some), "{before:?} after the first generation");

    search("catalog", SIMILAR)?;
    search("shop", SIMILAR)?;
    assert_matches!(
        generated().await,
        Err(DeploymentError::QueryFiles { app, source: deref!(DeploymentError::Postgres(PostgresError::Statement(DescribeError::Rejected { name, position, error }))), .. })
            if (app.as_ref(), name.as_str(), position, error.code()) == ("shop", "search", Some(Position { line: 3, column: 12 }), "42883"),
        "an operator of pg_trgm, which catalog declares and shop does not"
    );
    let mut engine = Command::new(&host.engine.path);
    let offline = engine.arg("generate").current_dir(&host.root).env("HOME", &host.home).env("DOCKER_HOST", "unix:///absent.sock").kill_on_drop(true).output().await?;
    assert_eq!(ExitCode::try_from(offline.status).ok(), Some(ExitCode::Unavailable), "without Docker: {}", String::from_utf8_lossy(&offline.stderr));
    assert_eq!(files(), before, "files after a refused statement and without Docker");

    search("shop", EXACT)?;
    generated().await?;
    let after = files();
    assert_eq!(after.iter().zip(&before).map(|(now, former)| now != former).collect::<Vec<_>>(), [true, false], "apps whose file changed once shop is repaired");
    drop(holder);
    Ok(timeout(Duration::from_secs(90), leases.wait()).await??.exit_ok()?)
}
