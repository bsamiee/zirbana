use sysexits::ExitCode;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Binding, ExternalEndpoint, ExternalEndpointFields, Partitioning, Process, ProcessRun, SchemaAuthority, Structure, override_, postgres, secret};
use zirbana_deployment::plan::notes::Note;
use zirbana_docker_tests::engine_socket;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres_tests::OwnServer;
use zirbana_provisioning::graph::Action;

use crate::support::Invocation;
use crate::support::deployment::{Deployment, Plan};
use crate::support::programs::unrouted;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_database_another_team_runs_gets_the_reviewed_schema_keeps_what_nobody_declared_and_takes_no_harm_from_a_rollback() -> Outcome {
    const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text);\nCREATE TABLE visit (number bigint NOT NULL) PARTITION BY RANGE (number);\n";
    const CONTENTS: &str = "SELECT concat_ws(' ', (SELECT string_agg(concat_ws('.', relname, attname), ',' ORDER BY relname, attnum) FROM pg_attribute JOIN pg_class ON pg_class.oid = attrelid
        WHERE relnamespace = 'public'::regnamespace AND relkind = 'r' AND NOT relispartition AND attnum > 0 AND NOT attisdropped), (SELECT count(*) > 0 FROM pg_inherits),
        current_setting('statement_timeout'), current_setting('work_mem'))";
    const CREATED: &str = "audit.n,orders.id,orders.note t 7s 9MB";
    const WIDENED: &str = "audit.n,orders.id,orders.note,orders.title t 7s 9MB";
    let own = OwnServer::start().await?;
    own.execute(ADMINISTRATOR, &["CREATE ROLE billing LOGIN PASSWORD 'indigo'", "CREATE DATABASE orders OWNER billing"]).await?;
    let contents = async || own.value::<String>("orders", CONTENTS).await;
    let owner = async |statement: &str| own.execute("orders", &["SET ROLE billing", statement]).await;
    owner("CREATE TABLE audit (n bigint)").await?;
    owner("ALTER DATABASE orders SET statement_timeout TO '7s'").await?;

    let (docker, url) = (format!("unix://{}", engine_socket()?.display()), format!("postgresql://billing:indigo@127.0.0.1:{}/orders?sslmode=disable", own.port));
    let shop = Deployment::start("elsewhere").await?.with_credentials([("DOCKER_HOST", docker.as_str()), ("ORDERS_DB", url.as_str())]);
    let elsewhere = ExternalEndpoint::new(ExternalEndpointFields::new().url(secret("ORDERS_DB")), "billing").schema(SchemaAuthority::Reconcile);
    let orders = postgres().structure(Structure::new("./sql").partitions("public.visit", Partitioning::count(10))).settings("work_mem", "9MB");
    let declare = |word: &str, sql: &str| {
        shop.write("sql/orders.sql", sql)?;
        let web = unrouted("web", word).resources("db", &orders).processes("fill", Process::new().entry(["false"]).run(ProcessRun::seed("db")));
        shop.declare(&shop.backend().apps(&web).environments(shop.production().overrides(override_(&web).resources("db", Binding::endpoint(&elsewhere)))))
    };
    let replay = || {
        let mut command = shop.replay();
        command.current_dir(&shop.root);
        command
    };
    let database = "app:web/database:db".parse::<Address>()?;

    let before = contents().await?;
    declare("first", ORDERS)?;
    let plan = shop.engine(&["plan", "production"]).arg("--out").arg(shop.path("plan.json")).answer::<Plan>().await?;
    let notes =
        [Note::LeftOutSeed { task: "app:web/process:fill".parse()?, endpoint: database.clone() }, Note::PartitionsByApply { endpoint: database.clone(), tables: ["public.visit".to_owned()].into() }];
    assert_eq!(notes.map(|note| plan.notes.contains(&note)), [true, true], "a seed that does not run there and partitions that `plan` leaves to `apply`: {:?}", plan.notes);
    let observed = plan.changes.as_ref().and_then(|graph| graph.find(&database)?.observed.as_ref()).ok_or("the plan names no change of the database")?;
    let steps = observed.pointer("/database/schema/changes/change/steps").ok_or("the plan shows no statement")?.to_string();
    assert_eq!((steps.contains("orders"), contents().await?), (true, before), "a plan lists its statements and runs none: {steps}");
    owner("CREATE TABLE orders (id bigint)").await?;
    replay().refused(ExitCode::TempFail).await.map_err(|failure| format!("a saved plan for a table that somebody made since: {failure}"))?;
    owner("DROP TABLE orders").await?;
    replay().report().await?.whole()?;
    assert_eq!(contents().await?, CREATED, "tables and settings of the owner beside the declared ones, and partitions");
    let settled = shop.review().await?;
    assert!(settled.changes.as_ref().and_then(|graph| graph.find(&database)).is_none_or(|change| change.action == Action::Check), "a second plan changes the database again: {settled:?}");

    declare("second", &ORDERS.replace("note text", "note text, title text"))?;
    shop.converge().await?;
    assert_eq!(contents().await?, WIDENED, "the column of the second release");
    let returning = || shop.engine(&["rollback", "production", "--apply"]);
    returning().text().await?;
    assert_eq!(contents().await?, WIDENED, "the database after the first release returned");
    owner("ALTER TABLE orders DROP COLUMN note").await?;
    let refusal = returning().refused(ExitCode::DataErr).await?;
    assert!(refusal.contains("no longer works with the database"), "the release before reads the column that is gone: {refusal}");
    Ok(())
}
