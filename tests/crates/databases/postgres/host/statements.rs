use core::{error::Error, iter, net::Ipv4Addr};
use std::{io::ErrorKind, net::TcpListener};

use itertools::{Itertools, iproduct};
use proptest::prelude::{ProptestConfig, Strategy};
use proptest::{collection::vec, prop_assert_eq, sample::select, test_runner::TestRunner};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection, Row, ValueRef};
use tokio::runtime::Builder;
use zirbana_postgres::PostgresError;
use zirbana_postgres::errors::kind;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::statements::{BuiltIn, Descriptions, Digits, Position, Type, describe};
use zirbana_postgres_tests::{Database, SharedServer};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn described(connection: &mut PgConnection, statements: &[&str]) -> Result<Descriptions, PostgresError> {
    describe(connection, statements.iter().map(|&sql| (sql.to_owned(), sql.to_owned()))).await
}

async fn required_and_filled(database: &Database, sql: &str) -> Result<[Vec<bool>; 2], PostgresError> {
    let mut transaction = database.pool.begin().await?;
    let Descriptions { statements, rejections } = described(&mut transaction, &[sql]).await?;
    rejections.into_iter().next().map_or(Ok(()), Err)?;
    let rows = sqlx::query(AssertSqlSafe(sql)).fetch_all(&mut *transaction).await?;
    transaction.rollback().await?;
    let columns = 0..rows.first().map_or(0, Row::len);
    let filled = columns.map(|at| rows.iter().all(|row| row.try_get_raw(at).is_ok_and(|value| !value.is_null()))).collect();
    Ok([statements.iter().flat_map(|statement| &statement.columns).map(|column| !column.is_nullable).collect(), filled])
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn holding(sql: &str) -> Result<Database, Box<dyn Error>> {
    let database = SharedServer::of_this_run()?.database("statements").await?;
    database.execute(sql).await?;
    Ok(database)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_column_is_called_required_exactly_where_no_row_can_hold_null() -> Result<(), Box<dyn Error>> {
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
INSERT INTO sold VALUES ('a', NULL), ('b', 'x');
INSERT INTO unchecked VALUES (NULL, NULL), ('d', 'x');
INSERT INTO child VALUES (NULL, NULL), ('a', 'x');
INSERT INTO family VALUES ('b');
INSERT INTO heir VALUES ('c', 'x');
INSERT INTO split VALUES ('a', NULL), ('b', 'x');
INSERT INTO stated (optional) VALUES (NULL), ('x');
INSERT INTO descendant (optional) VALUES (NULL), ('x');
ALTER TABLE unchecked ADD CONSTRAINT late NOT NULL required NOT VALID;
";
    const RELATIONS: &[&str] = &["sold", "unchecked", "parent", "family", "split", "derived", "ancestor", "remote", "shown"];
    const SUBQUERIES: &[&str] = &[
        "(SELECT * FROM @ s ORDER BY optional DESC LIMIT 5)",
        "(SELECT DISTINCT * FROM @ s)",
        "(WITH w AS MATERIALIZED (SELECT * FROM @ s) SELECT * FROM w)",
        "(WITH RECURSIVE w AS (SELECT *, 1 AS depth FROM @ s UNION ALL SELECT required, optional, depth + 1 FROM w WHERE depth < 3) SELECT required, optional FROM w)",
        "(WITH RECURSIVE w AS (SELECT *, 1 AS depth FROM @ s UNION ALL SELECT optional, required, depth + 1 FROM w WHERE depth < 3) SELECT required, optional FROM w)",
        "(WITH RECURSIVE w(a, b, c, d) AS (SELECT required, required, optional, 1 FROM @ s UNION ALL SELECT b, a, c, d + 1 FROM w WHERE d < 3) SELECT a AS required, c AS optional FROM w)",
        "(SELECT * FROM @ s UNION ALL SELECT * FROM sold)",
        "(SELECT * FROM @ s UNION ALL SELECT * FROM unchecked)",
        "(SELECT * FROM @ s EXCEPT VALUES ('b', 'x'))",
        "(SELECT * FROM @ s INTERSECT (SELECT * FROM @ t UNION ALL SELECT * FROM unchecked))",
        "(SELECT required, max(optional) AS optional FROM @ s GROUP BY required)",
        "(SELECT required, optional FROM @ s GROUP BY ROLLUP (required, optional))",
        "(SELECT required, optional FROM @ s GROUP BY GROUPING SETS ((required), (required, optional)))",
        "(SELECT s.required, t.optional FROM @ s JOIN sold t ON true)",
        "(SELECT s.required, t.optional FROM @ s LEFT JOIN @ t ON s.required = t.optional)",
        "(SELECT s.required, t.optional FROM @ s RIGHT JOIN @ t ON s.required = t.optional)",
        "(SELECT s.required, t.optional FROM @ s FULL JOIN (VALUES ('z', NULL)) t(required, optional) USING (required))",
        "(SELECT required, t.optional FROM @ s LEFT JOIN sold t USING (required))",
        "(SELECT q.required, s.optional FROM @ s, LATERAL (SELECT s.required) q)",
        "(SELECT (SELECT s.required WHERE s.optional IS NULL) AS required, optional FROM @ s)",
        "(SELECT coalesce(required, 'none') AS required, optional FROM @ s)",
        "(SELECT CASE WHEN optional IS NULL THEN required ELSE 'some' END AS required, optional FROM @ s)",
    ];
    const STATEMENTS: &[&str] = &[
        "INSERT INTO ruled VALUES ('c') RETURNING required",
        "INSERT INTO sold VALUES ('b') RETURNING required",
        "INSERT INTO sold VALUES ('b') RETURNING old.required",
        "UPDATE sold SET optional = NULL RETURNING old.required",
        "WITH gone AS (DELETE FROM sold RETURNING *) SELECT required FROM gone",
        "MERGE INTO sold USING family f ON sold.required = f.required WHEN MATCHED THEN UPDATE SET optional = NULL WHEN NOT MATCHED THEN INSERT VALUES (f.required) RETURNING f.required",
        "MERGE INTO sold USING family f ON sold.required = f.required WHEN MATCHED THEN DELETE RETURNING merge_action()",
        "MERGE INTO sold USING sold s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING s.required",
        "MERGE INTO sold USING sold s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING sold.required",
        "SELECT count(*) FROM sold",
        "SELECT row_number() OVER () FROM sold",
        "SELECT lag(required) OVER () FROM sold",
        "SELECT GROUPING(required) FROM sold GROUP BY ROLLUP (required)",
        "SELECT EXISTS (SELECT FROM sold)",
        "SELECT ARRAY[optional] FROM sold",
        "SELECT ROW(optional) FROM sold",
        "SELECT optional IS DISTINCT FROM 'a' FROM sold",
        "SELECT optional = 'a' FROM sold",
        "SELECT required COLLATE \"C\" FROM sold",
        "SELECT required::label FROM sold",
        "SELECT GREATEST(optional, required) FROM sold",
        "SELECT CASE WHEN optional IS NULL THEN required END FROM sold",
        "SELECT tableoid::text FROM sold",
        "SELECT coalesce(required, 'none') FROM remote",
        "SELECT coalesce(optional, 'none') FROM remote",
    ];
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let database = runtime.block_on(holding(TABLES))?;
    let relations = iproduct!(RELATIONS, iter::once(&"@").chain(SUBQUERIES)).map(|(table, subquery)| format!("SELECT * FROM {} q", subquery.replace('@', table)));
    for sql in STATEMENTS.iter().map(|&sql| sql.to_owned()).chain(relations) {
        let [required, filled] = runtime.block_on(required_and_filled(&database, &sql))?;
        assert_eq!(required, filled, "columns called required, and those without a null in the rows of `{sql}`");
    }

    let nested = (select(RELATIONS), vec(select(SUBQUERIES), 2..5)).prop_map(|(table, subqueries)| subqueries.into_iter().fold(table.to_owned(), |inner, subquery| subquery.replace('@', &inner)));
    let is_kept = |relation: &String| !["remote", "coalesce"].iter().all(|word| relation.contains(word));
    let nested = nested.prop_filter("PostgreSQL drops the rest of a `coalesce` after a column that a foreign table declares `NOT NULL`", is_kept);
    TestRunner::new(ProptestConfig::with_cases(256)).run(&nested, |relation| {
        let [required, filled] = runtime.block_on(required_and_filled(&database, &format!("SELECT * FROM {relation} q")))?;
        let wrong = iter::zip(required, filled).positions(|(is_required, is_filled)| is_required && !is_filled).collect::<Vec<_>>();
        prop_assert_eq!(wrong, Vec::<usize>::new(), "columns called required with a null in their rows");
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn a_number_has_the_precision_of_its_cast_column_or_domain() -> Result<(), Box<dyn Error>> {
    const SALES: &str = "CREATE DOMAIN cost AS numeric(8, 3) NOT NULL; CREATE DOMAIN paid AS cost; CREATE TABLE sale (price numeric(10, 2), total paid, plain numeric)";
    const NUMBERS: &[(&str, Option<(u16, i16)>)] = &[
        ("price", Some((10, 2))),
        ("price + 1", None),
        ("(sum(price) OVER ())::numeric(12, 2)", Some((12, 2))),
        ("1500::numeric(5, -2)", Some((5, -2))),
        ("total", Some((8, 3))),
        ("$1::paid", None),
        ("plain", None),
    ];
    let (database, numeric) = (holding(SALES).await?, |digits: Option<(u16, i16)>| Type::BuiltIn(BuiltIn::Numeric(digits.map(|(precision, scale)| Digits { precision, scale }))));
    let mut session = database.pool.acquire().await?;
    let sql = format!("SELECT {} FROM sale", NUMBERS.iter().map(|(expression, _)| expression).format(", "));
    let Descriptions { statements, .. } = described(&mut session, &[&sql]).await?;
    let types = statements.iter().flat_map(|description| &description.columns).map(|column| column.data_type.clone()).collect::<Vec<_>>();
    assert_eq!(types, NUMBERS.iter().map(|&(_, digits)| numeric(digits)).collect::<Vec<_>>(), "{sql}");
    assert_eq!(statements.iter().flat_map(|description| &description.parameters).map(Type::is_nullable).collect::<Vec<_>>(), [false], "a domain over one that refuses null");

    let mut transaction = session.begin_with("BEGIN READ ONLY").await?;
    let Descriptions { statements, .. } = described(&mut transaction, &["SELECT price, total FROM sale"]).await?;
    let columns = statements.into_iter().flat_map(|description| description.columns).map(|column| (column.data_type, column.is_nullable)).collect::<Vec<_>>();
    assert_eq!(columns, [(numeric(Some((10, 2))), true), (numeric(Some((8, 3))), true)], "columns described where nothing may be written");
    Ok(transaction.rollback().await?)
}

#[tokio::test]
async fn a_statement_with_an_error_is_rejected_at_its_character_and_the_others_are_described() -> Result<(), Box<dyn Error>> {
    let mut session = SharedServer::of_this_run()?.login(ADMINISTRATOR).connect().await?;
    let [routine, syntax] = ["-- a\n-- \u{e9}\u{1f3b7}\nSELECT 'b', absent()", "SELECT '\u{e9}\u{1f3b7} z', )"];
    let Descriptions { statements, rejections } = described(&mut session, &["SELECT 1", routine, syntax, "SHOW search_path"]).await?;
    assert_eq!(statements.iter().map(|description| description.sql.as_str()).collect::<Vec<_>>(), ["SELECT 1", "SHOW search_path"], "what is described");
    let rejections = rejections.into_iter().map(|rejection| (rejection.name.clone(), rejection.position, PostgresError::from(rejection).code().map(str::to_owned)));
    let expected = [(routine, Position { line: 3, column: 13 }, "42883"), (syntax, Position { line: 1, column: 16 }, "42601")];
    assert_eq!(rejections.collect::<Vec<_>>(), expected.map(|(sql, position, state)| (sql.to_owned(), Some(position), Some(state.to_owned()))), "where each statement is wrong, and why");
    Ok(())
}

#[tokio::test]
async fn a_failure_says_whether_to_wait_to_sign_in_or_to_correct_the_statement() -> Result<(), Box<dyn Error>> {
    let database = SharedServer::of_this_run()?.database("causes").await?;
    let options = database.server.login(&database.name);
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|listener| listener.local_addr())?.port();
    let (stopped, stale) = (options.clone().port(closed).connect().await, options.password("stale").connect().await);
    let mut holder = database.pool.begin().await?;
    sqlx::raw_sql("CREATE TABLE note (); LOCK TABLE pg_class IN SHARE MODE").execute(&mut *holder).await?;
    let blocked = database.execute("SET lock_timeout = '1ms'; CREATE TABLE late ()").await;
    let misspelled = database.execute("SELEC 1").await;
    let kinds = [stopped.err(), stale.err(), blocked.err(), misspelled.err()].map(|failure| failure.as_ref().map(kind));
    assert_eq!(kinds, [ErrorKind::HostUnreachable, ErrorKind::PermissionDenied, ErrorKind::ResourceBusy, ErrorKind::InvalidInput].map(Some));
    Ok(holder.rollback().await?)
}
