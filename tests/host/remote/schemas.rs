use core::error::Error;
use core::time::Duration;

use serde_json::{Map, Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_placement::catalog::ServiceEngine;

use super::rollback::roll_back;
use crate::support::deployment::{Deployment, eventually};
use crate::support::fixtures::until;
use crate::support::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

struct Release {
    seller: &'static str,
    price: &'static str,
    unit: u32,
    former: Option<&'static str>,
}

impl Release {
    fn worth(&self) -> String { format!("{} * {}", self.price, CENTS / self.unit) }

    fn declarations(&self) -> String {
        format!(
            "CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, {} integer NOT NULL, receipt integer NOT NULL, seller text NOT NULL);
             CREATE TABLE complaint (seller text NOT NULL, reason text NOT NULL);",
            self.price
        )
    }

    fn structure(&self) -> Value {
        let renamed = |former: &str| (format!("public.sale.{former}"), json!({ "to": self.price, "up": format!("{former} * {CENTS}"), "down": format!("{} / {CENTS}", self.price) }));
        json!({ "folder": "sql", "lockTimeout": format!("{}s", LOCK_TIMEOUT.as_secs()), "renames": self.former.map(renamed).into_iter().collect::<Map<_, _>>() })
    }

    fn sell(&self) -> Value {
        const SELL: &str = r#"{
            printf '%s\n' "$0"
            while turn=$((turn + 1)); do
                printf '\\set turn %s\n%s\n' "$turn" "$1"
                sleep 0.1
            done
        } | exec psql "$ZIRBANA_DB_URL" -XAtq"#;
        let Self { seller, price, unit, .. } = self;
        let stock = format!(
            "INSERT INTO sale ({price}, receipt, seller) SELECT (n % 500 + 1) * {unit}, (n % 500 + 1) * {CENTS}, '{seller}' FROM generate_series(1, {ROWS}) n WHERE NOT EXISTS (SELECT FROM sale);"
        );
        let statements = [
            format!("INSERT INTO sale ({price}, receipt, seller) VALUES (:turn * {unit}, :turn * {CENTS}, '{seller}')"),
            format!("UPDATE sale SET {price} = {price} + {unit}, receipt = receipt + {CENTS} WHERE id = :turn * 7919 % {} + 1", ROWS - 1),
            format!(
                "INSERT INTO complaint SELECT '{seller}', format('sale %s has the price %s and a receipt of %s', id, {price}, receipt) FROM sale WHERE {} IS DISTINCT FROM receipt LIMIT 1",
                self.worth()
            ),
        ];
        let checked = statements.map(|statement| format!("{statement};\n\\if :ERROR\nINSERT INTO complaint VALUES ('{seller}', :'LAST_ERROR_MESSAGE');\n\\endif\n"));
        let (turn, patience) = (format!("{}\\! touch /tmp/sold", checked.concat()), LOCK_TIMEOUT * 3 / 2);
        json!({
            "entry": ["sh", "-c", SELL, stock, turn],
            "env": { "PGOPTIONS": format!("-c lock_timeout={}", patience.as_millis()) },
            "keep": { "ready": { "exec": ["test", "-e", "/tmp/sold"] }, "stop": { "signal": "KILL", "within": "1s" } }
        })
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "till_db";

const LOCK_TIMEOUT: Duration = Duration::from_secs(2);

const ROWS: u32 = 300_000;

const CENTS: u32 = 100;

const FIRST: Release = Release { seller: "first", price: "amount", unit: 1, former: None };

const SECOND: Release = Release { seller: "second", price: "cents", unit: CENTS, former: Some("amount") };

const THIRD: Release = Release { seller: "third", ..SECOND };

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn deploy(shop: &Deployment, declarations: &str, structure: &Value, sell: &Value) -> Outcome {
    let folder = shop.author.path().join("sql");
    fs_err::create_dir_all(&folder)?;
    fs_err::write(folder.join("till.sql"), declarations)?;
    let source = json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } });
    shop.define(&json!([{ "id": "app:till", "source": source, "resources": { "db": { "postgres": { "structure": structure } } }, "processes": { "sell": sell } }]), &json!({}))?;
    shop.converge().await
}

async fn release(shop: &Deployment, next: &Release) -> Outcome { deploy(shop, &next.declarations(), &next.structure(), &next.sell()).await }

async fn as_the_app(web: &Machine, statement: &str) -> Outcome<String> {
    const ASK: &str = r#"exec psql "$ZIRBANA_DB_URL" -XAtq --set=ON_ERROR_STOP=1 -c "$0""#;
    let copy = web.copy("app:till/process:sell").await?;
    Ok(web.exec(&["docker", "exec", &copy, "sh", "-c", ASK, statement])?)
}

async fn receipts(web: &Machine, reader: &Release) -> Outcome<String> {
    as_the_app(web, &format!("SELECT seller, bool_and({} IS NOT DISTINCT FROM receipt) FROM sale GROUP BY seller ORDER BY seller", reader.worth())).await
}

async fn holds(web: &Machine, condition: &str) -> Outcome {
    let answer = web.query(DATABASE, &format!("SELECT {condition}")).await?;
    Ok((answer == "t").ok_or_else(|| format!("{condition}: {answer:?}"))?)
}

async fn sells_on(web: &Machine) -> Outcome {
    const LAST: &str = "(SELECT last_value FROM pg_sequences WHERE sequencename = 'sale_id_seq')";
    let last = web.query(DATABASE, &format!("SELECT {LAST}")).await?;
    let condition = format!("{LAST} > {last}");
    eventually(async || holds(web, &condition).await).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn two_releases_sell_from_one_large_table_while_its_price_gets_another_name_and_unit() -> Outcome {
    const WAITS: &str = "EXISTS (SELECT FROM pg_locks WHERE relation = 'sale'::regclass AND mode = 'AccessExclusiveLock' AND NOT granted)";
    const IS_OPEN: &str = "SELECT EXISTS (SELECT FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attname = 'cents')";
    const SELL_AT_ONCE: &str = "max(id) FILTER (WHERE seller = 'first') > min(id) FILTER (WHERE seller = 'second') FROM sale";
    const COLUMNS: &str = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attnum > 0 AND NOT attisdropped";
    let shop = Deployment::start("renamed").await?;
    let [web] = &shop.machines;
    release(&shop, &FIRST).await?;

    let mut session = shop.postgres(web, DATABASE).await?;
    sqlx::raw_sql("SET idle_in_transaction_session_timeout = 0; BEGIN; LOCK TABLE sale IN ACCESS SHARE MODE").execute(&mut session).await?;
    let is_last_unfilled = format!("(SELECT array_agg(id) FROM sale WHERE cents IS NULL) = ARRAY[{ROWS}::bigint]");
    let interfering = async {
        eventually(async || holds(web, WAITS).await).await?;
        sells_on(web).await.map_err(|error| format!("nobody sells while the change waits for a long read: {error}"))?;
        sqlx::raw_sql("COMMIT").execute(&mut session).await?;

        let is_open = until(async || Ok(sqlx::query_scalar::<_, bool>(IS_OPEN).fetch_one(&mut session).await?), |is_open| *is_open).await?;
        is_open.ok_or("the long read ended, and the table has no column with the new name")?;
        sqlx::raw_sql("BEGIN").execute(&mut session).await?;
        sqlx::query("SELECT FROM sale WHERE id = $1 FOR UPDATE").bind(i64::from(ROWS)).execute(&mut session).await?;
        eventually(async || holds(web, &is_last_unfilled).await).await?;
        sells_on(web).await.map_err(|error| format!("nobody sells while the backfill waits for one row: {error}"))?;
        holds(web, &is_last_unfilled).await?;
        sqlx::raw_sql("COMMIT").execute(&mut session).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    match tokio::join!(release(&shop, &SECOND), interfering) {
        (Ok(()), Ok(())) => (),
        (released, interfered) => return Err(format!("the second release: {released:?}, the sales during it: {interfered:?}").into()),
    }
    holds(web, SELL_AT_ONCE).await.map_err(|error| format!("the first release sold nothing beside the second: {error}"))?;
    assert_eq!(receipts(web, &SECOND).await?, "first|t\nsecond|t", "the second release reads every sale by its own name");

    roll_back(&shop, &[]).await?;
    let returned = web.query(DATABASE, "SELECT max(id) FROM sale").await?;
    let sells_again = format!("EXISTS (SELECT FROM sale WHERE seller = 'first' AND id > {returned})");
    eventually(async || holds(web, &sells_again).await).await?;
    for (names, reader) in [("its own name", &FIRST), ("the name of the second", &SECOND)] {
        assert_eq!(receipts(web, reader).await?, "first|t\nsecond|t", "every sale by {names} after the first release returned");
    }

    release(&shop, &SECOND).await?;
    assert_eq!(receipts(web, &FIRST).await?, "first|t\nsecond|t", "the former name stays while a rollback can return the first release");
    release(&shop, &THIRD).await?;
    shop.converge().await?;
    assert_eq!(web.query(DATABASE, COLUMNS).await?, "id receipt seller cents", "neither the release that serves nor the one before it uses the former name");
    sells_on(web).await?;
    assert_eq!(receipts(web, &THIRD).await?, "first|t\nsecond|t\nthird|t", "a sale lost its price with the former name");
    assert_eq!(as_the_app(web, &format!("SELECT count(*) FROM sale WHERE id <= {ROWS}")).await?, ROWS.to_string(), "sales from before the rename");
    let complaints = as_the_app(web, "SELECT DISTINCT seller, reason FROM complaint").await?;
    assert_eq!(complaints, "", "a release waited for a lock beyond the stated time, was refused, or read a price that is not on the receipt");
    Ok(())
}

#[tokio::test]
async fn the_controller_adds_partitions_before_a_growing_table_runs_out_of_them() -> Outcome {
    const END: &str = r"SELECT max(substring(pg_get_expr(relpartbound, oid) FROM 'TO \(''(\d+)''\)')::bigint) FROM pg_class WHERE relispartition AND relkind = 'r'";
    const SPAN: u32 = 10;
    let shop = Deployment::start("growing").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let structure = json!({ "folder": "sql", "partitions": { "public.sale": { "every": SPAN } } });
    let idle = json!({ "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL", "within": "1s" } } });
    deploy(&shop, "CREATE TABLE sale (number bigint NOT NULL) PARTITION BY RANGE (number);", &structure, &idle).await?;
    let end = web.query(DATABASE, END).await?.parse::<u32>()?;
    let sell = async |number: u32| as_the_app(web, &format!("INSERT INTO sale VALUES ({number})")).await;
    sell(end - 1).await?;

    shop.install_controller(web).await?;
    eventually(async || sell(end + SPAN).await).await.map_err(|error| format!("no partition behind {end}: {error}\n{}", shop.controller_journals()))?;
    Ok(())
}
