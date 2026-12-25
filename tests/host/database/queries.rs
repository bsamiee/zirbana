use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana_deployment::development::sessions::held;
use zirbana_deployment::host::Host;
use zirbana_deployment::{DeploymentError, configuration};
use zirbana_leases::LeaseKey;
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{DescribeError, Position};

use crate::support::endpoint::docker_host;
use crate::support::services::LocalServices;
use crate::support::{home, own_home, session};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Client {
    source: &'static str,
    manifest: (&'static str, &'static str),
    command: [&'static str; 2],
}

const TYPESCRIPT: Client = Client { source: "node", manifest: ("package.json", r#"{"type":"module"}"#), command: ["node", "shop/main.ts"] };
const PYTHON: Client =
    Client { source: "python", manifest: ("pyproject.toml", "[project]\nname = 'shop'\nversion = '0.1.0'\n"), command: [concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), "shop/main.py"] };
const SDK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana");
const DEADLINE: Duration = Duration::from_mins(3);
const RECORDS: &str = "CREATE TABLE record (id integer PRIMARY KEY, label text NOT NULL, title text NOT NULL);";

async fn hosted(run: impl AsyncFnOnce(&Host, &Name) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("queries").await?;
    let home = home()?;
    let host = &Host { home: home.path().to_owned(), ..services.host.clone() };
    own_home(&services.docker, &host.home)?;
    let mut leases = session(&host.home).await?;
    let holder = Box::pin(held(&host.home, &host.engine, &LeaseKey::of_this_process()?)).await?;
    let outcome = Box::pin(run(host, &services.backend)).await;
    drop(holder);
    let ended = timeout(DEADLINE, leases.wait()).await;
    outcome?;
    Ok(ended??.exit_ok()?)
}

fn write(host: &Host, app: &str, files: &[(&str, &str)]) -> io::Result<()> {
    files.iter().try_for_each(|(file, text)| {
        let path = host.root.join(app).join(file);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text)
    })
}

async fn generated(host: &Host, backend: &Name, extensions: &[&str]) -> Result<Result<Vec<PathBuf>, DeploymentError>, Box<dyn Error>> {
    let database = json!({"queries": "queries", "structure": {"folder": "sql"}, "extensions": extensions});
    let app = json!({"id": "app:shop", "source": {"node": {"path": "./shop"}}, "resources": {"db": {"postgres": database}}});
    let document = Project::from_json(json!({"schema": env!("CARGO_PKG_VERSION"), "backend": backend, "apps": [app]}).to_string().as_bytes())?.into_document();
    Ok(Box::pin(configuration::write(&document.backend, &document.apps, host)).await)
}

fn declare(host: &Host, backend: &Name, Client { source, manifest, .. }: Client, apps: &[&str], extensions: &[&str]) -> io::Result<()> {
    let packages = host.root.join("node_modules");
    fs_err::create_dir(&packages)?;
    fs_err::os::unix::fs::symlink(SDK, packages.join("zirbana"))?;
    apps.iter().try_for_each(|app| write(host, app, &[manifest]))?;
    let database = json!({"queries": "./queries", "structure": "./sql", "extensions": extensions});
    let declarations = apps.iter().format_with(", ", |app, out| out(&format_args!("app('{app}', {source}('./{app}'), {{ resources: {{ db: postgres({database}) }} }})")));
    fs_err::write(host.root.join("backend.ts"), format!("import {{ app, backend, {source}, postgres }} from 'zirbana';\nexport default backend('{backend}', {declarations});\n"))
}

fn engine(host: &Host) -> io::Result<Command> {
    let mut command = Command::new(&host.engine.path);
    command.current_dir(&host.root).env("HOME", &host.home).env("DOCKER_HOST", docker_host()?).env("PYTHONDONTWRITEBYTECODE", "1").stdin(Stdio::null()).kill_on_drop(true);
    Ok(command)
}

async fn completed(command: &mut Command) -> Result<Vec<u8>, Box<dyn Error>> {
    let output = timeout(DEADLINE, command.output()).await??;
    let printed = || [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes)).join("\n");
    output.status.exit_ok().map_err(|source| format!("{}: {source}\n{}", command.as_std().get_program().display(), printed()))?;
    Ok(output.stdout)
}

async fn execute<T: DeserializeOwned>(host: &Host, client: Client, program: &str, seed: &str) -> Result<T, Box<dyn Error>> {
    let [interpreter, file] = client.command;
    fs_err::write(host.root.join(file), program)?;
    fs_err::os::unix::fs::symlink(Path::new(SDK).join("node_modules/postgres"), host.root.join("node_modules/postgres"))?;
    completed(engine(host)?.arg("generate")).await?;
    completed(engine(host)?.arg("apply")).await?;
    let printed = completed(engine(host)?.args(["exec", "app:shop", "--", interpreter, file, seed])).await?;
    Ok(zirbana::decoding::read(&printed)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EXECUTION]

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    "import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const { poolUrl } = getDb();
await using sql = postgres(poolUrl, { transform: postgres.camel });
await using second = postgres(poolUrl, { transform: postgres.camel });
await using unprepared = postgres(poolUrl, { transform: postgres.camel, prepare: false });
await sql.unsafe(process.argv[2]!);
const found = await Array.fromAsync([sql, second, unprepared, sql, second, unprepared], client => queries.db.search(client, 'Blue Note', 'kind of bleu', 2));
if (new Set(found.map(rows => JSON.stringify(rows))).size !== 1) throw new Error(JSON.stringify(found));
console.log(JSON.stringify(found[0]));
"
)]
#[case::python(
    PYTHON,
    "import json
import sys

import psycopg
from psycopg.rows import dict_row
from app_resources import get_db, queries

with psycopg.connect(get_db().url, cursor_factory=psycopg.RawCursor, row_factory=dict_row) as connection:
    connection.execute(sys.argv[1])
    print(json.dumps(connection.execute(*queries.db.search('Blue Note', 'kind of bleu', 2)).fetchall()))
"
)]
#[tokio::test]
async fn search_returns_the_closest_titles_within_the_requested_label(#[case] client: Client, #[case] program: &str) -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct Hit {
        title: String,
        catalog_note: String,
    }

    const SEARCH: &str = r#"SELECT title, '100% "live" \d ${label} 🎷' AS catalog_note
FROM record
WHERE label = $1 AND title % $2 AND title NOT LIKE '%\_draft'
ORDER BY title <-> $2
LIMIT $3"#;
    const SEED: &str = "INSERT INTO record VALUES
        (1, 'Blue Note', 'Kind of Blues'),
        (2, 'Blue Note', 'Kind of Blue'),
        (3, 'Blue Note', 'Kind of Bleu draft'),
        (4, 'Blue Note', 'Kind of Bleu_draft'),
        (5, 'Columbia', 'Kind of Bleu')";
    hosted(async |host, backend| {
        declare(host, backend, client, &["shop"], &["pg_trgm"])?;
        write(host, "shop", &[("sql/records.sql", RECORDS), ("queries/search.sql", SEARCH)])?;
        let found = execute::<Vec<Hit>>(host, client, program, SEED).await?;
        let closest = ["Kind of Bleu draft", "Kind of Blue"].map(|title| Hit { title: title.to_owned(), catalog_note: r#"100% "live" \d ${label} 🎷"#.to_owned() });
        assert_eq!(found, closest, "{} search for kind of bleu", client.source);
        Ok(())
    })
    .await
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    "import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const { url, readUrl } = getDb();
await using sql = postgres(url);
await sql.unsafe(process.argv[2]!);
const sell = async (client, buyer, record) => {
    const receipts = await queries.db.recordSale(client, buyer, record).values();
    const [closed] = await queries.db.closeMonth(client);
    return [receipts, closed.sales];
};
const unsold = await queries.db.closeMonth(sql).catch(error => error.code);
const declined = await sql.begin(async transaction => {
    const sale = await sell(transaction, 'Miles', 1);
    await transaction.rollback();
    return sale;
});
console.log(JSON.stringify([readUrl, unsold, declined, await sell(sql, 'John', 2)]));
"
)]
#[case::python(
    PYTHON,
    "import json
import sys

import psycopg
from app_resources import get_db, queries

with psycopg.connect(get_db().url, autocommit=True, cursor_factory=psycopg.RawCursor) as connection:
    connection.execute(sys.argv[1])

    def sell(buyer, record):
        receipts = connection.execute(*queries.db.record_sale(buyer, record)).fetchall()
        [closed] = connection.execute(*queries.db.close_month()).fetchall()
        return receipts, closed[0]

    try:
        unsold = connection.execute(*queries.db.close_month()).fetchone()
    except psycopg.errors.RaiseException as refusal:
        unsold = refusal.sqlstate
    with connection.transaction(force_rollback=True):
        declined = sell('Miles', 1)
    print(json.dumps([get_db().read_url, unsold, declined, sell('John', 2)]))
"
)]
#[tokio::test]
async fn closing_a_month_counts_the_callers_own_transaction_and_no_rolled_back_sale(#[case] client: Client, #[case] program: &str) -> Result<(), Box<dyn Error>> {
    type Sale = (Vec<(i32, String)>, i32);

    const SALES: &str = "CREATE TABLE sale (record_id integer NOT NULL REFERENCES record (id), buyer text NOT NULL);
        CREATE FUNCTION close_month() RETURNS integer LANGUAGE plpgsql AS $$
        BEGIN
            IF NOT EXISTS (SELECT FROM sale) THEN RAISE 'no sales to close'; END IF;
            RETURN (SELECT count(*) FROM sale);
        END $$;";
    const RECORD_SALE: &str = "INSERT INTO sale (buyer, record_id) VALUES ($1, $2) RETURNING record_id, buyer";
    const SEED: &str = "INSERT INTO record VALUES (1, 'Columbia', 'Kind of Blue'), (2, 'Blue Note', 'Blue Train')";
    hosted(async |host, backend| {
        declare(host, backend, client, &["shop"], &[])?;
        write(host, "shop", &[("sql/records.sql", RECORDS), ("sql/sales.sql", SALES), ("queries/recordSale.sql", RECORD_SALE), ("queries/closeMonth.sql", "SELECT close_month() AS sales")])?;
        let (url, unsold, declined, paid) = execute::<(String, String, Sale, Sale)>(host, client, program, SEED).await?;
        let mut reader = PgConnection::connect(&url).await?;
        let stored = sqlx::query_as::<_, (i32, String)>("SELECT record_id, buyer FROM sale").fetch_all(&mut reader).await?;
        reader.close().await?;
        let sale = |record, buyer: &str| vec![(record, buyer.to_owned())];
        assert_eq!((unsold.as_str(), declined), ("P0001", (sale(1, "Miles"), 1)), "{} empty month, then the sale its open transaction sees", client.source);
        assert_eq!((paid, stored), ((sale(2, "John"), 1), sale(2, "John")), "{} month end and a separate reader after the rollback", client.source);
        Ok(())
    })
    .await
}

// --- [GENERATION]

#[rstest]
#[case::renamed_column("CREATE TABLE record (name text);", &["pg_trgm"], "$1", "42703", Position { line: 1, column: 21 })]
#[case::undeclared_extension(RECORDS, &[], "$1", "42883", Position { line: 3, column: 13 })]
#[case::unexpected_parenthesis(RECORDS, &["pg_trgm"], ")", "42601", Position { line: 3, column: 15 })]
#[tokio::test]
async fn a_rejected_statement_identifies_its_query_and_sql_character(
    #[case] schema: &str,
    #[case] extensions: &[&str],
    #[case] term: &str,
    #[case] state: &str,
    #[case] at: Position,
) -> Result<(), Box<dyn Error>> {
    let search = format!("SELECT '🎷' AS icon, title\nFROM record\nWHERE title % {term}");
    hosted(async |host, backend| {
        write(host, "shop", &[TYPESCRIPT.manifest, ("sql/records.sql", schema), ("queries/search.sql", &search)])?;
        assert_matches!(
            generated(host, backend, extensions).await?,
            Err(DeploymentError::QueryFiles { app, resource, directory, source: deref!(DeploymentError::Postgres(PostgresError::Statement(DescribeError::Rejected { name, position, error }))) })
                if (app.as_ref(), resource.as_ref(), &directory, name.as_str(), position, error.code()) == ("shop", "db", &host.root.join("shop/queries"), "search", Some(at), state),
            "expected SQLSTATE {state} at {at:?} for {search:?} against {schema} with {extensions:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_generation_holds_back_every_app_and_separates_an_outage_from_refused_sql() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const SEARCH: (&str, &str) = ("queries/search.sql", "SELECT title FROM record WHERE label = $1");
    hosted(async |host, backend| {
        declare(host, backend, TYPESCRIPT, &APPS, &[])?;
        APPS.into_iter().try_for_each(|app| write(host, app, &[("sql/records.sql", RECORDS), SEARCH]))?;
        completed(engine(host)?.arg("generate")).await?;
        let bindings = || APPS.map(|app| fs_err::read(host.root.join(app).join("zirbana/resources.ts"))).into_iter().collect::<io::Result<Vec<_>>>();
        let published = bindings()?;
        let changed = || Ok::<_, io::Error>(bindings()?.iter().zip(&published).zip(APPS).filter_map(|((now, before), app)| (now != before).then_some(app)).collect_vec());
        let generate = async |docker: String| {
            let status = timeout(DEADLINE, engine(host)?.arg("generate").env("DOCKER_HOST", docker).status()).await??;
            Ok::<_, Box<dyn Error>>((ExitCode::try_from(status).ok(), changed()?))
        };

        write(host, "catalog", &[("queries/search.sql", "SELECT id, title FROM record WHERE label = $1")])?;
        let absent = format!("unix://{}", host.root.join("absent.sock").display());
        assert_eq!(generate(absent).await?, (Some(ExitCode::Unavailable), vec![]), "exit status and overwritten apps without Docker");
        write(host, "shop", &[("queries/search.sql", "SELECT title FROM record WHERE label = )")])?;
        assert_eq!(generate(docker_host()?).await?, (Some(ExitCode::DataErr), vec![]), "exit status and overwritten apps while shop's SQL is refused");
        write(host, "shop", &[SEARCH])?;
        assert_eq!(generate(docker_host()?).await?, (Some(ExitCode::Ok), vec!["catalog"]), "exit status and overwritten apps once shop is repaired");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_domain_accepts_and_returns_the_typescript_values_of_its_base_type() -> Result<(), Box<dyn Error>> {
    const SCHEMA: &str = "CREATE DOMAIN amount AS integer CHECK (VALUE > 0);
        CREATE DOMAIN cents AS amount;
        CREATE DOMAIN price AS numeric(8, 2);
        CREATE TYPE format AS ENUM ('LP', 'CD');
        CREATE TABLE record (title citext NOT NULL, format format NOT NULL, cents cents NOT NULL, price price NOT NULL);";
    const STOCK: &str = "import type { Sql } from 'postgres';
import { queries } from './zirbana/resources.ts';

declare const sql: Sql;
const receipts = await queries.db.stock(sql, 'Kind of Blue', 1200, '12.50', 'LP');
export const texts: (string | null)[] = receipts.flatMap(receipt => [receipt.title, receipt.format]);
export const cents: (number | null)[] = receipts.map(receipt => receipt.cents);
export const price: (string | null)[] = receipts.map(receipt => receipt.price);
// @ts-expect-error
export const centsAsText: (string | null)[] = receipts.map(receipt => receipt.cents);
// @ts-expect-error
export const priceAsNumber: (number | null)[] = receipts.map(receipt => receipt.price);
await queries.db.stock(sql, 'Blue Train', 1200, 10n, 'CD');
// @ts-expect-error
await queries.db.stock(sql, 'Blue Train', '1200', '12.50', 'CD');
// @ts-expect-error
await queries.db.stock(sql, 'Blue Train', 1200, true, 'CD');
";
    hosted(async |host, backend| {
        let config = json!({
            "extends": concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/fixtures/tsconfig.json"),
            "compilerOptions": {"types": ["node"], "skipLibCheck": true}
        });
        fs_err::os::unix::fs::symlink(Path::new(SDK).join("node_modules"), host.root.join("node_modules"))?;
        let query = "INSERT INTO record (title, cents, price, format) VALUES ($1, $2, $3, $4) RETURNING title, format, cents, price";
        write(host, "shop", &[TYPESCRIPT.manifest, ("tsconfig.json", &config.to_string()), ("sql/records.sql", SCHEMA), ("queries/stock.sql", query), ("stock.ts", STOCK)])?;
        generated(host, backend, &["citext"]).await??;
        completed(Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/.bin/tsc")).arg("-p").arg(host.root.join("shop")).kill_on_drop(true)).await?;
        Ok(())
    })
    .await
}
