use core::error::Error;
use core::fmt::Debug;
use core::net::Ipv4Addr;
use std::net::TcpListener;

use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, any};
use proptest::sample::select;
use proptest::test_runner::TestRunner;
use proptest::{prop_assert, prop_assert_eq, prop_oneof};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row, ValueRef};
use tokio::runtime::Builder;
use zirbana_postgres::errors::Cause;
use zirbana_postgres::statements::{BuiltIn, DescribeError, Digits, Position, Type, describe};
use zirbana_postgres_tests::SharedServer;

// --- [FIXTURES] ------------------------------------------------------------------------

const NULLS: &str = "
CREATE TABLE sold (required text NOT NULL, optional text);
CREATE TABLE unchecked (required text, optional text);
CREATE TABLE parent (required text, optional text, CONSTRAINT own NOT NULL required NO INHERIT);
CREATE TABLE child () INHERITS (parent);
CREATE TABLE family (required text NOT NULL, optional text);
CREATE TABLE heir () INHERITS (family);
CREATE TABLE split (required text NOT NULL, optional text) PARTITION BY LIST (required);
CREATE TABLE rest PARTITION OF split DEFAULT;
CREATE TABLE derived (required text GENERATED ALWAYS AS (optional) VIRTUAL NOT NULL, optional text) PARTITION BY LIST (optional);
CREATE TABLE stated (required text GENERATED ALWAYS AS (coalesce(optional, 'none')) VIRTUAL NOT NULL, optional text);
ALTER TABLE derived ATTACH PARTITION stated DEFAULT;
CREATE TABLE ancestor (required text GENERATED ALWAYS AS (optional) VIRTUAL NOT NULL, optional text);
CREATE TABLE descendant (required text GENERATED ALWAYS AS (coalesce(optional, 'none')) VIRTUAL) INHERITS (ancestor);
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
INSERT INTO family VALUES ('a');
INSERT INTO heir VALUES ('b');
INSERT INTO split VALUES ('a');
INSERT INTO stated (optional) VALUES (NULL);
INSERT INTO descendant (optional) VALUES (NULL);
ALTER TABLE unchecked ADD CONSTRAINT late NOT NULL required NOT VALID;
";

const TABLES: &[(&str, bool)] =
    &[("sold", true), ("unchecked", false), ("parent", false), ("family", true), ("split", true), ("derived", false), ("ancestor", false), ("remote", false), ("shown", false)];
const JOINS: &[(&str, &str, bool)] = &[
    ("JOIN", "l", true),
    ("JOIN", "r", true),
    ("LEFT JOIN", "l", true),
    ("LEFT JOIN", "r", false),
    ("RIGHT JOIN", "l", false),
    ("RIGHT JOIN", "r", true),
    ("FULL JOIN", "l", false),
    ("FULL JOIN", "r", false),
];
const WRAPS: &[(&str, Option<bool>)] = &[
    ("(SELECT * FROM @ s)", None),
    ("(SELECT * FROM @ s ORDER BY optional LIMIT 5)", None),
    ("(SELECT DISTINCT * FROM @ s)", None),
    ("(WITH w AS MATERIALIZED (SELECT * FROM @ s) SELECT * FROM w)", None),
    ("(WITH RECURSIVE w AS (SELECT *, 1 AS depth FROM @ s UNION ALL SELECT required, optional, depth + 1 FROM w WHERE depth < 3) SELECT required, optional FROM w)", None),
    ("(WITH RECURSIVE w AS (SELECT required, optional, 1 AS depth FROM @ s UNION ALL SELECT optional, required, depth + 1 FROM w WHERE depth < 3) SELECT required, optional FROM w)", Some(false)),
    ("(WITH RECURSIVE w(a, b, c, d) AS (SELECT required, required, optional, 1 FROM @ s UNION ALL SELECT b, a, c, d + 1 FROM w WHERE d < 3) SELECT a AS required, c AS optional FROM w)", None),
    ("(SELECT * FROM @ s UNION ALL SELECT * FROM sold)", None),
    ("(SELECT * FROM @ s UNION ALL SELECT * FROM unchecked)", Some(false)),
    ("(SELECT * FROM @ s EXCEPT SELECT * FROM unchecked)", None),
    ("(SELECT * FROM unchecked INTERSECT SELECT * FROM @ s)", None),
    ("(SELECT required, max(optional) AS optional FROM @ s GROUP BY required)", None),
    ("(SELECT required, optional FROM @ s GROUP BY ROLLUP (required, optional))", Some(false)),
    ("(SELECT required, optional FROM @ s GROUP BY CUBE (required, optional))", Some(false)),
    ("(SELECT required, optional FROM @ s GROUP BY GROUPING SETS ((required), (optional)))", Some(false)),
    ("(SELECT required, optional FROM @ s GROUP BY GROUPING SETS ((required), (required, optional)))", None),
    ("(SELECT s.required, t.optional FROM @ s FULL JOIN sold t USING (required))", Some(false)),
    ("(SELECT required, t.optional FROM @ s LEFT JOIN sold t USING (required))", None),
    ("(SELECT q.required, s.optional FROM @ s, LATERAL (SELECT s.required) q)", None),
    ("(SELECT (SELECT s.required) AS required, optional FROM @ s)", Some(false)),
    ("(SELECT coalesce(required, 'none') AS required, optional FROM @ s)", Some(true)),
    ("(SELECT CASE WHEN optional IS NULL THEN required ELSE 'some' END AS required, optional FROM @ s)", None),
];
const CHANGES: &[(&str, bool)] = &[
    ("INSERT INTO ruled VALUES ('c') RETURNING required, optional", false),
    ("INSERT INTO sold VALUES ('b') RETURNING required, optional", true),
    ("INSERT INTO sold VALUES ('b') RETURNING old.required, optional", false),
    ("UPDATE sold SET optional = NULL RETURNING old.required, new.optional", true),
    ("UPDATE sold SET optional = u.optional FROM unchecked u LEFT JOIN family f ON false RETURNING f.required, sold.optional", false),
    ("DELETE FROM sold RETURNING required, optional", true),
    ("DELETE FROM sold RETURNING new.required, new.optional", false),
    (
        "MERGE INTO sold USING family f ON sold.required = f.required WHEN MATCHED THEN UPDATE SET optional = NULL WHEN NOT MATCHED THEN INSERT VALUES (f.required) RETURNING f.required, f.optional",
        true,
    ),
    ("MERGE INTO sold USING sold s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING s.required, s.optional", false),
    ("MERGE INTO sold USING sold s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING sold.required, s.optional", true),
    ("WITH gone AS (DELETE FROM sold RETURNING *) SELECT required, optional FROM gone", true),
    ("SELECT count(*), max(optional) FROM sold", true),
    ("SELECT EXISTS (SELECT FROM sold), optional FROM sold", true),
    ("SELECT tableoid::text, optional FROM sold", true),
    ("SHOW search_path", false),
];
const NUMBERS: &[(&str, Option<(u16, i16)>)] = &[
    ("price", Some((10, 2))),
    ("price + 1", None),
    ("(sum(price) OVER ())::numeric(12, 2)", Some((12, 2))),
    ("1500::numeric(5, -2)", Some((5, -2))),
    ("total", Some((8, 3))),
    ("$1::paid", None),
    ("plain", None),
];
const REFUSED: &[(&str, &str)] = &[("absent", "42703"), ("absent()", "42883"), (")", "42601")];

fn statements() -> impl Strategy<Value = (String, bool)> {
    let relations = select(TABLES).prop_map(|(table, is_required)| (table.to_owned(), is_required)).prop_recursive(3, 8, 2, |inner| {
        let joined = (inner.clone(), inner.clone(), select(JOINS), any::<bool>()).prop_map(|((left, is_left_required), (right, is_right_required), (join, side, is_kept), matches)| {
            let is_required = [("l", is_left_required), ("r", is_right_required)].contains(&(side, true));
            (format!("(SELECT {side}.required, r.optional FROM {left} l {join} {right} r ON {matches})"), is_kept && is_required)
        });
        prop_oneof![joined, (inner, select(WRAPS)).prop_map(|((from, is_required), (wrap, result))| (wrap.replace('@', &from), result.unwrap_or(is_required)))]
    });
    let selected = relations.prop_map(|(from, is_required)| (format!("SELECT * FROM {from} drawn"), is_required));
    let is_simplified = |sql: &str| ["remote", "coalesce"].iter().all(|word| sql.contains(word));
    prop_oneof![
        8 => selected.prop_filter("PostgreSQL drops a `coalesce` around a column that a foreign table falsely calls required", move |(sql, _)| !is_simplified(sql)),
        1 => select(CHANGES).prop_map(|(change, is_required)| (change.to_owned(), is_required)),
    ]
}

fn on_postgresql<T: Debug + 'static>(cases: &impl Strategy<Value = T>, holds: &impl AsyncFn(&mut PgConnection, T) -> Result<(), TestCaseError>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let opening = runtime.block_on(async {
        let server = SharedServer::of_this_run()?;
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
    Ok(runtime.block_on(server.drop_database(&pool))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_column_is_called_required_exactly_where_no_row_can_hold_null() -> Result<(), Box<dyn Error>> {
    on_postgresql(&statements(), &async |connection, (sql, is_required)| {
        let columns = describe(connection, "drawn", AssertSqlSafe(sql.as_str())).await?.columns;
        let rows = sqlx::query(AssertSqlSafe(sql.as_str())).fetch_all(connection).await?;
        let holds_null = |at: usize| rows.iter().any(|row| row.try_get_raw(at).is_ok_and(|value| value.is_null()));
        let wrong = columns.iter().enumerate().filter(|(at, column)| !column.is_nullable && holds_null(*at)).map(|(_, column)| column.name.as_str()).collect::<Vec<_>>();
        prop_assert!(wrong.is_empty(), "null in {wrong:?}, described as required, from {sql}");
        prop_assert_eq!(columns.first().map(|column| !column.is_nullable), Some(is_required), "the first column of {}", sql);
        Ok(())
    })
}

#[tokio::test]
async fn a_number_has_the_precision_of_its_cast_column_or_domain() -> Result<(), Box<dyn Error>> {
    const SALES: &str = "CREATE DOMAIN cost AS numeric(8, 3) NOT NULL; CREATE DOMAIN paid AS cost; CREATE TABLE sale (price numeric(10, 2), total paid, plain numeric)";
    let server = SharedServer::of_this_run()?;
    let pool = server.pool("numbers").await?;
    sqlx::raw_sql(SALES).execute(&pool).await?;
    let sql = format!("SELECT {} FROM sale", NUMBERS.iter().map(|(expression, _)| *expression).collect::<Vec<_>>().join(", "));
    let described = describe(&mut *pool.acquire().await?, "numbers", AssertSqlSafe(sql.as_str())).await?;
    let types = described.columns.into_iter().map(|column| column.data_type).collect::<Vec<_>>();
    assert_eq!(types, NUMBERS.iter().map(|(_, digits)| Type::BuiltIn(BuiltIn::Numeric(digits.map(|(precision, scale)| Digits { precision, scale })))).collect::<Vec<_>>(), "{sql}");
    assert_eq!(described.parameters.iter().map(Type::is_required).collect::<Vec<_>>(), [true], "a domain over one that refuses null");
    Ok(server.drop_database(&pool).await?)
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

#[tokio::test]
async fn a_failure_says_whether_to_wait_to_sign_in_or_to_correct_the_statement() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = server.pool("causes").await?;
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|listener| listener.local_addr())?.port();
    let stopped = PgConnection::connect_with(&pool.connect_options().as_ref().clone().port(closed)).await;
    let stale = PgConnection::connect_with(&pool.connect_options().as_ref().clone().password("stale")).await;
    let mut holder = pool.begin().await?;
    sqlx::raw_sql("CREATE TABLE note (); LOCK TABLE pg_class IN SHARE MODE").execute(&mut *holder).await?;
    let mut waiting = pool.acquire().await?;
    let blocked = sqlx::raw_sql("SET lock_timeout = '1ms'; CREATE TABLE late ()").execute(&mut *waiting).await;
    let misspelled = sqlx::raw_sql("SELEC 1").execute(&mut *waiting).await;
    let causes = [stopped.err(), stale.err(), blocked.err(), misspelled.err()].map(|failure| failure.as_ref().map(Cause::from));
    assert_eq!(causes, [Cause::Unreachable, Cause::Forbidden, Cause::Busy, Cause::Refused].map(Some));
    holder.rollback().await?;
    Ok(server.drop_database(&pool).await?)
}
