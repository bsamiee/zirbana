use core::error::Error;
use std::collections::BTreeMap;
use std::io;

use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_deployment::state::work::Disclosed;
use zirbana_docker_tests::{docker, engine_socket};
use zirbana_postgres::schema::changes::Step;
use zirbana_postgres_tests::{OwnServer, image, login};
use zirbana_provisioning::graph::Change;

use crate::support::deployment::{Deployment, WITHIN, app, internet, unrouted};
use crate::support::{Report, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reviewed {
    changes: Vec<Change<Disclosed>>,
    notes: Vec<Value>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const DATABASE: &str = "app:web/database:db";

const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text);\nCREATE TABLE visit (number bigint NOT NULL) PARTITION BY RANGE (number);\n";

const CONTENTS: &str = "SELECT concat_ws(' ', (SELECT string_agg(concat_ws('.', relname, attname), ',' ORDER BY relname, attnum) FROM pg_attribute JOIN pg_class ON pg_class.oid = attrelid
    WHERE relnamespace = 'public'::regnamespace AND relkind = 'r' AND NOT relispartition AND attnum > 0 AND NOT attisdropped), (SELECT count(*) > 0 FROM pg_inherits),
    current_setting('statement_timeout'), current_setting('work_mem'))";

fn define(shop: &Deployment, word: &str, sql: &str) -> io::Result<()> {
    [&shop.author, &shop.runner].into_iter().map(|checkout| checkout.path().join("sql")).try_for_each(|folder| {
        fs_err::create_dir_all(&folder)?;
        fs_err::write(folder.join("orders.sql"), sql)
    })?;
    let resources = json!({ "db": { "postgres": { "structure": { "folder": "./sql", "partitions": { "public.visit": { "every": 10 } } }, "settings": { "work_mem": "9MB" } } } });
    let processes = json!({ "serve": unrouted(word), "fill": { "entry": ["false"], "run": { "seed": "db" } } });
    let endpoint = json!({ "owner": "billing", "schema": "reconcile", "fields": { "url": { "secret": { "name": "ORDERS_DB" } } } });
    let environment = json!({ "place": [{ "workload": "app:web", "on": "machine:web" }], "overrides": [{ "app": "app:web", "resources": { "db": { "endpoint": endpoint } } }] });
    shop.define(&json!([app("web", &resources, &processes)]), &environment)
}

fn steps(plan: Reviewed) -> Result<Vec<Step>, Box<dyn Error>> {
    let change = plan.changes.into_iter().find(|change| change.address.to_string() == DATABASE).ok_or("the plan names no change of the database")?;
    let steps = change.observed.as_ref().and_then(|observed| observed.pointer("/database/schema/changes/change/steps/changes/steps"));
    Ok(read(steps.ok_or("the plan shows no statement")?.to_string().as_bytes())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_database_another_team_runs_gets_the_reviewed_schema_keeps_what_nobody_declared_and_takes_no_harm_from_a_rollback() -> Result<(), Box<dyn Error>> {
    const CREATED: &str = "audit.n,orders.id,orders.note t 7s 9MB";
    const WIDENED: &str = "audit.n,orders.id,orders.note,orders.title t 7s 9MB";
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let ([port, _], password) = (own.ports, SecretString::from("indigo"));
    let statements = "CREATE ROLE billing LOGIN PASSWORD 'indigo';\nCREATE DATABASE orders OWNER billing;\n";
    docker(&["exec", "--interactive", &own.container(), "psql", "--username=postgres", "-Xq", "--set=ON_ERROR_STOP=1"], statements)?;
    let owner = async || login(port, "billing", &password, "orders").await;
    let contents = async || Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, String>(CONTENTS).fetch_one(&mut owner().await?).await?);
    sqlx::raw_sql("CREATE TABLE audit (n bigint); ALTER DATABASE orders SET statement_timeout TO '7s'").execute(&mut owner().await?).await?;

    let mut shop = Deployment::start("elsewhere").await?;
    let url = format!("postgresql://billing:indigo@127.0.0.1:{port}/orders?sslmode=disable");
    shop.credentials.extend([("DOCKER_HOST".to_owned(), format!("unix://{}", engine_socket()?.display())), ("ORDERS_DB".to_owned(), url)]);
    let before = contents().await?;
    define(&shop, "first", ORDERS)?;
    let reviewed = read::<Reviewed>(shop.saved(&["plan", "--json", "production"]).await?.as_bytes())?;
    let seed = json!({ "kind": "leftOutSeed", "task": "app:web/process:fill", "endpoint": DATABASE });
    let partitions = json!({ "kind": "partitionsByApply", "endpoint": DATABASE, "tables": ["public.visit"] });
    assert_eq!([seed, partitions].map(|note| reviewed.notes.contains(&note)), [true, true], "a seed that does not run there and partitions that `plan` leaves to `apply`: {:?}", reviewed.notes);
    let reviewed = steps(reviewed)?;
    assert_eq!((contents().await?, reviewed.is_empty()), (before, false), "the database after a plan that lists its statements: {reviewed:?}");
    sqlx::raw_sql("CREATE TABLE orders (id bigint)").execute(&mut owner().await?).await?;
    let stale = shop.replayed().await?;
    assert_eq!(ExitCode::try_from(stale.status), Ok(ExitCode::TempFail), "a saved plan for a table that somebody made since: {stale:?}");
    sqlx::raw_sql("DROP TABLE orders").execute(&mut owner().await?).await?;
    Report::read(&shop.replayed().await?)?.whole()?;
    assert_eq!(contents().await?, CREATED, "tables and settings of the owner beside the declared ones, and partitions");
    assert!(
        shop.plan().await?.pointer("/changes").and_then(Value::as_array).is_some_and(|changes| changes.iter().all(|change| change["address"] != DATABASE || change["action"] == "check")),
        "a second plan"
    );

    define(&shop, "second", &ORDERS.replace("note text", "note text, title text"))?;
    shop.converge().await?;
    assert_eq!(contents().await?, WIDENED, "the column of the second release");
    let mut returning = shop.engine(&["rollback", "production", "--apply"]);
    succeeded(timeout(WITHIN, returning.envs(internet()).output()).await??)?;
    assert_eq!(contents().await?, WIDENED, "the database after the first release returned");

    define(&shop, "third", &ORDERS.replace("note text", "note text, title text"))?;
    shop.converge().await?;
    sqlx::raw_sql("ALTER TABLE orders DROP COLUMN note").execute(&mut owner().await?).await?;
    let refused = shop.engine(&["rollback", "production", "--apply"]).envs(internet()).output().await?;
    let reported = [&refused.stdout, &refused.stderr].map(|text| String::from_utf8_lossy(text)).concat();
    assert_eq!((refused.status.success(), reported.contains("no longer works with the database")), (false, true), "both earlier releases read the column that is gone: {reported}");
    Ok(())
}
