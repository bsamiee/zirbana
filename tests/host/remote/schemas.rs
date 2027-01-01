use sysexits::ExitCode;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Partitioning, Process, Ready, Renamed, Structure, app, image, postgres};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::deployment::Deployment;
use crate::support::machines::DIRECT;
use crate::support::programs::{idle, kill_on_stop};
use crate::support::stores::Login;
use crate::support::{Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "till_db";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn deploy(shop: &Deployment, declarations: &str, structure: Structure, sell: Process) -> Outcome {
    shop.write("sql/till.sql", declarations)?;
    let till = app("till", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres().structure(structure)).processes("sell", sell);
    shop.deploy(&shop.backend().apps(till).environments(shop.production())).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_column_keeps_its_former_name_until_no_release_returns_to_it_and_one_that_comes_too_late_is_refused() -> Outcome {
    const SELL: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "$0" && touch /tmp/sold && exec tail -f /dev/null"#;
    const SOLD: &str = "SELECT count(*), min(cents), max(cents) FROM sale";
    const COLUMNS: &str = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attnum > 0 AND NOT attisdropped";
    const WAITED: &str = "EXISTS (SELECT FROM pg_locks WHERE relation = 'sale'::regclass AND mode = 'AccessExclusiveLock' AND NOT granted AND clock_timestamp() - waitstart > '4 s')";
    let shop = Deployment::start("renamed").await?;
    let [web] = &shop.machines;
    let release = async |version: &str, [price, worth]: [&str; 2], structure: Structure| {
        let sale = format!("INSERT INTO sale ({price}) VALUES ({worth})");
        let sell = Process::new().entry(["sh", "-c", SELL, &sale]).env("VERSION", version).keep(kill_on_stop().ready(Ready::exec(["test", "-e", "/tmp/sold"])));
        deploy(&shop, &format!("CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, {price} integer NOT NULL);"), structure, sell).await
    };
    let renamed = || Structure::new("sql").lock_timeout("20s").renames("public.sale.amount", Renamed::converted("cents", "amount * 100", "cents / 100"));
    let sold = async || -> Outcome<[String; 2]> { Ok([web.query(DATABASE, SOLD).await?, web.query(DATABASE, COLUMNS).await?]) };
    release("first", ["amount", "7"], Structure::new("sql")).await?;
    let first = *shop.last_release().await?.apps.values().next().ok_or("the release has no app")?;
    let mut reader = Login::administrator(&shop.state().await?, DATABASE, DATABASE)?.through(web).await?.database().await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE sale IN ACCESS SHARE MODE").execute(&mut reader).await?;
    let reading = async {
        let waited = web.until(DATABASE, WAITED).await;
        sqlx::raw_sql("COMMIT").execute(&mut reader).await?;
        Outcome::Ok(waited.map_err(|failure| format!("a change that may wait 20 seconds gives up before: {failure}"))?)
    };
    let (released, waited) = tokio::join!(release("second", ["cents", "700"], renamed()), reading);
    waited.and(released)?;
    assert_eq!(sold().await?, ["2|700|700", "id amount cents"], "the second release reads the sale of the first by its own name and unit");
    shop.engine(&["rollback", "production", "--apply"]).text().await?;
    release("second", ["cents", "700"], renamed()).await?;
    assert_eq!(sold().await?, ["4|700|700", "id amount cents"], "the first release came back to its own name, and could do so again");
    release("third", ["cents", "700"], renamed()).await?;
    shop.converge().await?;
    let refusal = shop.engine(&["rollback", "production", "--apply", "--to", &first.to_string()]).refused(ExitCode::DataErr).await?;
    assert!(refusal.contains("no longer works with the database"), "the first release sells by a name that is gone: {refusal}");
    assert_eq!(sold().await?, ["5|700|700", "id cents"], "neither the release that serves nor the one before it uses the former name");
    Ok(())
}

#[tokio::test]
async fn the_controller_adds_partitions_before_a_growing_table_runs_out_of_them() -> Outcome {
    const END: &str = r"SELECT max(substring(pg_get_expr(relpartbound, oid) FROM 'TO \(''(\d+)''\)')::bigint) FROM pg_class WHERE relispartition AND relkind = 'r'";
    const SPAN: u32 = 10;
    let shop = Deployment::start("growing").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let structure = Structure::new("sql").partitions("public.sale", Partitioning::count(SPAN));
    deploy(&shop, "CREATE TABLE sale (number bigint NOT NULL) PARTITION BY RANGE (number);", structure, idle()).await?;
    let end = web.query(DATABASE, END).await?.parse::<u32>()?;
    let sell = async |number: u32| web.psql("app:till/process:sell", DIRECT, &format!("INSERT INTO sale VALUES ({number})")).await;
    sell(end - 1).await?;

    shop.install_controller(web).await?;
    shop.until(WITHIN, async || Ok(sell(end + SPAN).await.map_err(|refusal| refusal.to_string())), Result::is_ok).await??;
    Ok(())
}
