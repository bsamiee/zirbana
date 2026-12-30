use core::{assert_matches, error::Error, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use rstest::rstest;
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{IdentityColumn, Privileges, SchemaChange, SchemaObjects, install, is_current, plan, reconcile};
use zirbana_postgres_tests::{SharedServer, both, cut_at_each_statement, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const DECLARATION: &str = "
CREATE TABLE library.installation (one boolean PRIMARY KEY DEFAULT true CHECK (one), origin uuid NOT NULL DEFAULT gen_random_uuid());
CREATE TABLE library.item (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, title text NOT NULL DEFAULT '' CONSTRAINT short CHECK (length(title) < 99));
CREATE INDEX by_title ON library.item (title);
CREATE FUNCTION library.held() RETURNS bigint LANGUAGE sql STABLE BEGIN ATOMIC SELECT count(*) FROM library.item; END;
";

const NEXT: &str = "
ALTER TABLE library.item ADD COLUMN returned_at timestamptz;
CREATE INDEX by_return ON library.item (returned_at);
DROP FUNCTION library.held;
CREATE FUNCTION library.held() RETURNS numeric LANGUAGE sql STABLE BEGIN ATOMIC SELECT count(*) FROM library.item WHERE returned_at IS NULL; END;
CREATE FUNCTION library.lend(lent bigint) RETURNS void LANGUAGE sql BEGIN ATOMIC UPDATE library.item SET returned_at = NULL WHERE id = lent; END;
";

const fn library(declaration: &str) -> SchemaObjects<'_> {
    let identity_column = Some(IdentityColumn { table: "installation", name: "origin", data_type: "uuid" });
    let rows = "INSERT INTO library.installation DEFAULT VALUES ON CONFLICT DO NOTHING";
    SchemaObjects { name: "library", declaration, rows, privileges: Privileges::WithheldRoutines, identity_column, .. }
}

async fn definition(server: &SharedServer, pool: &PgPool) -> Result<BTreeSet<String>, Box<dyn Error>> { server.definition(pool.connect_options().get_database().unwrap_or_default(), "library").await }

async fn settle(pool: &PgPool, objects: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { reconcile(&mut *pool.acquire().await?, objects).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    let (server, next) = (SharedServer::of_this_run()?, format!("{DECLARATION}{NEXT}"));
    let (former, next) = (library(DECLARATION), library(&next));
    let (pool, fresh) = both(server.pool("upgraded"), server.pool("fresh")).await?;
    assert_eq!(settle(&pool, &former).await?, SchemaChange::Created, "the former schema");
    let mut writing = pool.begin().await?;
    sqlx::raw_sql("INSERT INTO library.item (title) VALUES ('kept')").execute(&mut *writing).await?;
    let refused = settle(&pool, &SchemaObjects { lock_timeout: Duration::from_nanos(1), ..next }).await;
    assert_eq!(refused.as_ref().err().and_then(PostgresError::code), Some("55P03"), "{refused:?} behind an open write");
    writing.commit().await?;
    let stands = async |cut: &str| {
        assert_eq!(is_current(&mut *pool.acquire().await?, &former).await?, Some(true), "the former schema after {cut}");
        Ok::<_, Box<dyn Error>>(())
    };
    let change = cut_at_each_statement(&pool, async || settle(&pool, &next).await, &stands).await?;
    assert_eq!((change, settle(&pool, &next).await?), (SchemaChange::Repaired, SchemaChange::Unchanged), "the retry that no cut met, and its repetition");
    let created = join_all([(); 3].map(async |()| install(&mut *fresh.acquire().await?, &next).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three programs that start on an empty database");
    assert_eq!(definition(&server, &pool).await?, definition(&server, &fresh).await?, "what pg_dump reads of the upgraded schema or of a new one alone");
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT title FROM library.item").fetch_one(&pool).await?, "kept", "the row from before the upgrade");
    both(server.drop_database(&pool), server.drop_database(&fresh)).await?;
    Ok(())
}

#[tokio::test]
async fn a_plan_says_the_statements_of_an_installation_and_of_a_repair_and_runs_none() -> Result<(), Box<dyn Error>> {
    let (server, next) = (SharedServer::of_this_run()?, format!("{DECLARATION}{NEXT}"));
    let pool = server.pool("planned").await?;
    let steps = [(library(DECLARATION), SchemaChange::Created, None), (library(&next), SchemaChange::Repaired, Some(false)), (library(&next), SchemaChange::Unchanged, Some(true))];
    for (objects, change, before) in steps {
        let planned = plan(&mut *pool.acquire().await?, &objects).await?;
        assert_eq!((planned.change, is_current(&mut *pool.acquire().await?, &objects).await?), (change, before), "the schema once its plan has {:?}", planned.statements);
        sqlx::raw_sql(AssertSqlSafe(planned.statements.join(";\n"))).execute(&pool).await?;
        assert_eq!(is_current(&mut *pool.acquire().await?, &objects).await?, Some(true), "the schema after somebody ran {:?}", planned.statements);
    }
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_start_refuses_each_drift_and_a_repair_undoes_it_beside_what_the_application_keeps_there() -> Result<(), Box<dyn Error>> {
    const KEPT: &str = "CREATE TABLE library.note (body text); CREATE FUNCTION library.noted() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'";
    let (server, objects) = (SharedServer::of_this_run()?, library(DECLARATION));
    let pool = server.pool("drift").await?;
    settle(&pool, &objects).await?;
    sqlx::raw_sql(KEPT).execute(&pool).await?;
    let declared = definition(&server, &pool).await?;
    for drift in ["DROP INDEX library.by_title", "DROP TABLE library.item CASCADE", "ALTER TABLE library.item ENABLE ROW LEVEL SECURITY", "GRANT EXECUTE ON FUNCTION library.held TO PUBLIC"] {
        sqlx::raw_sql(drift).execute(&pool).await?;
        assert_matches!(install(&mut *pool.acquire().await?, &objects).await, Err(PostgresError::SchemaChanged { .. }), "a start after {drift}");
        assert_eq!([settle(&pool, &objects).await?, settle(&pool, &objects).await?], [SchemaChange::Repaired, SchemaChange::Unchanged], "after {drift}");
        assert_eq!(definition(&server, &pool).await?, declared, "what pg_dump reads once {drift} was undone");
    }
    for (made, object) in [
        ("CREATE INDEX by_hand ON library.item (id, title)", "index library.by_hand"),
        ("ALTER TABLE library.item ADD COLUMN paid int", "column library.item.paid"),
        ("ALTER TABLE library.item ADD CONSTRAINT brief CHECK (length(title) < 9)", "constraint library.item.brief"),
        ("CREATE FUNCTION library.total(int) RETURNS int LANGUAGE sql AS 'SELECT 1999'", "routine library.total(integer)"),
    ] {
        sqlx::raw_sql(made).execute(&pool).await?;
        assert_matches!(settle(&pool, &objects).await, Err(PostgresError::Refused { subject, .. }) if subject == object, "after {made}");
        sqlx::raw_sql("DROP INDEX IF EXISTS library.by_hand; ALTER TABLE library.item DROP COLUMN IF EXISTS paid, DROP CONSTRAINT IF EXISTS brief").execute(&pool).await?;
    }
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::without_a_record("NULL::text", "uuid")]
#[case::with_the_record_of_another_schema("jsonb_set(obj_description('library'::regnamespace, 'pg_namespace')::jsonb, '{schema}', '\"loans\"')::text", "uuid")]
#[case::with_an_identity_of_another_type("obj_description('library'::regnamespace, 'pg_namespace')", "text")]
#[tokio::test]
async fn a_schema_of_the_application_is_refused_and_keeps_its_rows(#[case] record: &str, #[case] identity: &str) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = server.pool("foreign").await?;
    settle(&pool, &library(DECLARATION)).await?;
    let taken = format!("CREATE TABLE installation (origin {identity}, cents bigint DEFAULT 1999); INSERT INTO installation DEFAULT VALUES");
    let comment = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!("SELECT format('COMMENT ON SCHEMA library IS %L', {record})"))).fetch_one(&pool).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("DROP SCHEMA library CASCADE; {taken}; CREATE SCHEMA library; ALTER TABLE installation SET SCHEMA library; {comment}"))).execute(&pool).await?;
    let objects = library(DECLARATION);
    for answer in [install(&mut *pool.acquire().await?, &objects).await.map(drop), settle(&pool, &objects).await.map(drop)] {
        assert_matches!(answer, Err(PostgresError::UnmanagedSchema { .. }), "{record} and an identity of type {identity}");
    }
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT cents FROM library.installation").fetch_one(&pool).await?, 1_999, "the row of the application");
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::as_the_defaults_give_them(Privileges::Default, [true, true])]
#[case::routines_that_nobody_calls_unasked(Privileges::WithheldRoutines, [true, false])]
#[case::routines_for_everybody(Privileges::PublicRoutines, [false, true])]
#[case::nothing_but_for_the_owner(Privileges::Owner, [false, false])]
#[tokio::test]
async fn a_schema_is_open_to_those_it_names_from_its_first_moment_and_a_wider_grant_is_a_drift(#[case] privileges: Privileges, #[case] rights: [bool; 2]) -> Result<(), Box<dyn Error>> {
    const RIGHTS: &str = "SELECT ARRAY[has_table_privilege($1, 'library.item', 'SELECT'), has_function_privilege($1, 'library.held()', 'EXECUTE')]";
    let (server, role) = (SharedServer::of_this_run()?, unique("reader").replace('-', "_"));
    let (pool, objects) = (server.pool("rights").await?, SchemaObjects { privileges, ..library(DECLARATION) });
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE ROLE {role}; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO {role}"))).execute(&pool).await?;
    let held = async || sqlx::query_scalar::<_, Vec<bool>>(RIGHTS).bind(&role).fetch_one(&pool).await;
    settle(&pool, &objects).await?;
    assert_eq!(held().await?, rights, "reading a table and calling a routine under {privileges:?}");
    sqlx::raw_sql(AssertSqlSafe(format!("GRANT SELECT (title) ON library.item TO {role}; GRANT EXECUTE ON FUNCTION library.held TO PUBLIC"))).execute(&pool).await?;
    let is_widened = privileges != Privileges::Default;
    assert_eq!(is_current(&mut *pool.acquire().await?, &objects).await?, Some(!is_widened), "after a grant by hand under {privileges:?}");
    settle(&pool, &objects).await?;
    assert_eq!(held().await?, rights, "once the grant was withdrawn under {privileges:?}");
    server.drop_database(&pool).await?;
    Ok(server.administer(format!("DROP ROLE {role}")).await?)
}
