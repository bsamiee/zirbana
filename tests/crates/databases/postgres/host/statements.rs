use core::error::Error;
use core::fmt::Debug;
use core::net::Ipv4Addr;
use std::net::TcpListener;

use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, TestCaseError, any};
use proptest::sample::select;
use proptest::test_runner::TestRunner;
use proptest::{prop_assert_eq, prop_oneof};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row, ValueRef};
use tokio::runtime::Builder;
use zirbana_postgres::PostgresError;
use zirbana_postgres::errors::Cause;
use zirbana_postgres::statements::{BuiltIn, Descriptions, Digits, Position, Type, describe};
use zirbana_postgres_tests::SharedServer;

// --- [FIXTURES] ------------------------------------------------------------------------

const TABLES: &str = "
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
CREATE DOMAIN label AS text;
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

const RELATIONS: &[(&str, bool)] =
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
const SUBQUERIES: &[(&str, Option<bool>)] = &[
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
const STATEMENTS: &[(&str, bool)] = &[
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
    ("MERGE INTO sold USING family f ON sold.required = f.required WHEN MATCHED THEN DELETE RETURNING merge_action(), sold.optional", true),
    ("SELECT count(*), max(optional) FROM sold", true),
    ("SELECT row_number() OVER (), optional FROM sold", true),
    ("SELECT lag(required) OVER (), optional FROM sold", false),
    ("SELECT GROUPING(required), max(optional) FROM sold GROUP BY ROLLUP (required)", true),
    ("SELECT EXISTS (SELECT FROM sold), optional FROM sold", true),
    ("SELECT ARRAY[optional], optional FROM sold", true),
    ("SELECT ROW(optional), optional FROM sold", true),
    ("SELECT optional IS DISTINCT FROM 'a', optional FROM sold", true),
    ("SELECT optional = 'a', optional FROM sold", false),
    ("SELECT required COLLATE \"C\", optional FROM sold", true),
    ("SELECT required::label, optional FROM sold", true),
    ("SELECT optional::label, optional FROM sold", false),
    ("SELECT GREATEST(optional, required), optional FROM sold", true),
    ("SELECT CASE WHEN true THEN required END, optional FROM sold", false),
    ("SELECT tableoid::text, optional FROM sold", true),
    ("SELECT coalesce(required, 'none'), optional FROM remote", false),
    ("SELECT coalesce(optional, 'none'), optional FROM remote", true),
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
const ERRORS: &[(&str, &str)] = &[("absent", "42703"), ("absent()", "42883"), (")", "42601")];

fn queries() -> impl Strategy<Value = (String, bool)> {
    let relations = select(RELATIONS).prop_map(|(table, is_required)| (table.to_owned(), is_required)).prop_recursive(3, 8, 2, |inner| {
        let joined = (inner.clone(), inner.clone(), select(JOINS), any::<bool>()).prop_map(|((left, is_left_required), (right, is_right_required), (join, side, is_preserved), matches)| {
            let is_required = [("l", is_left_required), ("r", is_right_required)].contains(&(side, true));
            (format!("(SELECT {side}.required, r.optional FROM {left} l {join} {right} r ON {matches})"), is_preserved && is_required)
        });
        let nested = (inner, select(SUBQUERIES)).prop_map(|((relation, is_required), (subquery, result))| (subquery.replace('@', &relation), result.unwrap_or(is_required)));
        prop_oneof![joined, nested]
    });
    let queries = relations.prop_map(|(relation, is_required)| (format!("SELECT * FROM {relation} relation"), is_required));
    let is_simplified = |sql: &str| ["remote", "coalesce"].iter().all(|word| sql.contains(word));
    queries.prop_filter("PostgreSQL drops the rest of a `coalesce` after a column that a foreign table declares `NOT NULL`", move |(sql, _)| !is_simplified(sql))
}

async fn described(connection: &mut PgConnection, sql: &str) -> Result<Descriptions, PostgresError> { describe(connection, [("statement".to_owned(), sql.to_owned())]).await }

fn on_postgresql<T: Debug + 'static>(
    known: impl IntoIterator<Item = T>,
    drawn: &impl Strategy<Value = T>,
    holds: &impl AsyncFn(&mut PgConnection, T) -> Result<(), TestCaseError>,
) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let opening = runtime.block_on(async {
        let server = SharedServer::of_this_run()?;
        let pool = server.pool("statements").await?;
        sqlx::raw_sql(TABLES).execute(&pool).await?;
        Ok::<_, Box<dyn Error>>((server, pool))
    });
    let (server, pool) = opening?;
    let check = |case: T| -> Result<(), TestCaseError> {
        runtime.block_on(async {
            let mut transaction = pool.begin().await?;
            holds(&mut transaction, case).await?;
            Ok(transaction.rollback().await?)
        })
    };
    known.into_iter().try_for_each(check).map_err(|broken| broken.to_string())?;
    TestRunner::new(ProptestConfig::with_cases(256)).run(drawn, check)?;
    Ok(runtime.block_on(server.drop_database(&pool))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_column_is_called_required_exactly_where_no_row_can_hold_null() -> Result<(), Box<dyn Error>> {
    on_postgresql(STATEMENTS.iter().map(|&(sql, is_required)| (sql.to_owned(), is_required)), &queries(), &async |connection, (sql, is_required)| {
        let descriptions = described(connection, &sql).await?;
        let columns = descriptions.statements.iter().flat_map(|description| &description.columns).collect::<Vec<_>>();
        let rows = sqlx::query(AssertSqlSafe(sql.as_str())).fetch_all(connection).await?;
        let has_null = |at: usize| rows.iter().any(|row| row.try_get_raw(at).is_ok_and(|value| value.is_null()));
        let wrong = columns.iter().enumerate().filter(|(at, column)| !column.is_nullable && has_null(*at)).map(|(_, column)| column.name.as_str()).collect::<Vec<_>>();
        prop_assert_eq!(wrong, Vec::<&str>::new(), "columns with a null in their rows, described as required, from {}", sql);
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
    let Descriptions { statements, .. } = described(&mut *pool.acquire().await?, &sql).await?;
    let types = statements.iter().flat_map(|description| &description.columns).map(|column| column.data_type.clone()).collect::<Vec<_>>();
    assert_eq!(types, NUMBERS.iter().map(|(_, digits)| Type::BuiltIn(BuiltIn::Numeric(digits.map(|(precision, scale)| Digits { precision, scale })))).collect::<Vec<_>>(), "{sql}");
    assert_eq!(statements.iter().flat_map(|description| &description.parameters).map(Type::is_nullable).collect::<Vec<_>>(), [false], "a domain over one that refuses null");
    let mut reader = pool.acquire().await?;
    let mut transaction = reader.begin_with("BEGIN READ ONLY").await?;
    let Descriptions { statements, .. } = described(&mut transaction, "SELECT price, total, price IS NULL FROM sale").await?;
    let columns = statements.into_iter().flat_map(|description| description.columns).map(|column| (column.data_type, column.is_nullable)).collect::<Vec<_>>();
    let numeric = |precision, scale| Type::BuiltIn(BuiltIn::Numeric(Some(Digits { precision, scale })));
    assert_eq!(columns, [(numeric(10, 2), true), (numeric(8, 3), true), (Type::BuiltIn(BuiltIn::Bool), true)], "columns described where nothing may be written");
    transaction.commit().await?;
    drop(reader);
    Ok(server.drop_database(&pool).await?)
}

#[test]
fn a_statement_with_an_error_is_rejected_at_its_character_and_the_others_are_described() -> Result<(), Box<dyn Error>> {
    let errors = (vec("[a-zé🎷\t ]{0,8}", 0..4), "[a-zé🎷 ]{0,8}", select(ERRORS));
    on_postgresql([], &errors, &async |connection, (comments, text, (term, state))| {
        let before = format!("SELECT '{text}', ");
        let position = Position { line: comments.len() + 1, column: before.chars().count() + 1 };
        let sql = comments.iter().map(|comment| format!("-- {comment}\n")).chain([before, term.to_owned()]).collect::<String>();
        let statements = [("first", "SELECT 1"), ("wrong", sql.as_str()), ("last", "SELECT 2")].map(|(name, sql)| (name.to_owned(), sql.to_owned()));
        let Descriptions { statements, rejections } = describe(connection, statements).await?;
        prop_assert_eq!(statements.iter().map(|description| (&*description.name, &*description.sql)).collect::<Vec<_>>(), [("first", "SELECT 1"), ("last", "SELECT 2")]);
        let rejections = rejections.into_iter().map(|rejection| (rejection.name.clone(), rejection.position, PostgresError::from(rejection).code().map(str::to_owned))).collect::<Vec<_>>();
        prop_assert_eq!(rejections, [("wrong".to_owned(), Some(position), Some(state.to_owned()))], "{}", sql);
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
