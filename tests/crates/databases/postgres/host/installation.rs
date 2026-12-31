use core::{assert_matches, error::Error, time::Duration};

use futures::future::join_all;
use rstest::rstest;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{IdentityColumn, Privileges, SchemaChange, SchemaObjects, install, is_current, plan, reconcile};
use zirbana_postgres_tests::{Database, SharedServer, both};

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

async fn settle(database: &Database, objects: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { reconcile(&mut *database.pool.acquire().await?, objects).await }

async fn installed(database: &Database, objects: &SchemaObjects<'_>) -> Result<bool, PostgresError> { install(&mut *database.pool.acquire().await?, objects).await }

async fn is_held(database: &Database, objects: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> { is_current(&mut *database.pool.acquire().await?, objects).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    let (server, next) = (SharedServer::of_this_run()?, format!("{DECLARATION}{NEXT}"));
    let (former, next) = (library(DECLARATION), library(&next));
    let (upgraded, by_hand) = both(server.database("upgraded"), server.database("by_hand")).await?;
    assert_eq!(settle(&upgraded, &former).await?, SchemaChange::Created, "the former schema");
    let mut writing = upgraded.pool.begin().await?;
    sqlx::raw_sql("INSERT INTO library.item (title) VALUES ('kept')").execute(&mut *writing).await?;
    let refused = settle(&upgraded, &SchemaObjects { lock_timeout: Duration::from_nanos(1), ..next }).await;
    assert_eq!(refused.as_ref().err().and_then(PostgresError::code), Some("55P03"), "{refused:?} behind an open write");
    writing.commit().await?;
    let stands = async |cut: &str| {
        assert_eq!(is_held(&upgraded, &former).await?, Some(true), "the former schema after {cut}");
        Ok(())
    };
    let change = upgraded.cut_at_each_statement(async || settle(&upgraded, &next).await, stands).await?;
    assert_eq!((change, settle(&upgraded, &next).await?), (SchemaChange::Repaired, SchemaChange::Unchanged), "the retry that no cut met, and its repetition");
    assert_eq!(upgraded.value::<String>("SELECT title FROM library.item").await?, "kept", "the row from before the upgrade");
    for (change, before) in [(SchemaChange::Created, None), (SchemaChange::Unchanged, Some(true))] {
        let planned = plan(&mut *by_hand.pool.acquire().await?, &next).await?;
        assert_eq!((planned.change, is_held(&by_hand, &next).await?), (change, before), "the schema once its plan has {:?}", planned.statements);
        by_hand.execute(planned.statements.join(";\n")).await?;
    }
    assert_eq!(upgraded.definition("library").await?, by_hand.definition("library").await?, "what pg_dump reads after the upgrade, or after somebody ran the statements of a plan");
    Ok(())
}

#[tokio::test]
async fn a_start_refuses_each_drift_and_a_repair_undoes_it_beside_what_the_application_keeps_there() -> Result<(), Box<dyn Error>> {
    const KEPT: &str = "CREATE TABLE library.note (body text); CREATE FUNCTION library.noted() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'";
    const DRIFTS: [&str; 4] =
        ["DROP INDEX library.by_title", "DROP TABLE library.item CASCADE", "ALTER TABLE library.item ENABLE ROW LEVEL SECURITY", "GRANT EXECUTE ON FUNCTION library.held TO PUBLIC"];
    const FOREIGN: [(&str, &str); 4] = [
        ("CREATE INDEX by_hand ON library.item (id, title)", "index library.by_hand"),
        ("ALTER TABLE library.item ADD COLUMN paid int", "column library.item.paid"),
        ("ALTER TABLE library.item ADD CONSTRAINT brief CHECK (length(title) < 9)", "constraint library.item.brief"),
        ("CREATE FUNCTION library.total(int) RETURNS int LANGUAGE sql AS 'SELECT 1999'", "routine library.total(integer)"),
    ];
    let (database, objects) = (SharedServer::of_this_run()?.database("drift").await?, library(DECLARATION));
    let created = join_all([(); 3].map(|()| installed(&database, &objects))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three programs that start on an empty database");
    database.execute(KEPT).await?;
    let declared = database.definition("library").await?;
    for drift in DRIFTS {
        database.execute(drift).await?;
        assert_matches!(installed(&database, &objects).await, Err(PostgresError::SchemaChanged { .. }), "a start after {drift}");
        assert_eq!([settle(&database, &objects).await?, settle(&database, &objects).await?], [SchemaChange::Repaired, SchemaChange::Unchanged], "after {drift}");
        assert_eq!(database.definition("library").await?, declared, "what pg_dump reads once {drift} was undone");
    }
    for (made, object) in FOREIGN {
        database.execute(made).await?;
        assert_matches!(settle(&database, &objects).await, Err(PostgresError::Refused { subject, .. }) if subject == object, "after {made}");
        database.execute("DROP INDEX IF EXISTS library.by_hand; ALTER TABLE library.item DROP COLUMN IF EXISTS paid, DROP CONSTRAINT IF EXISTS brief").await?;
    }
    Ok(())
}

#[rstest]
#[case::without_a_record("NULL::text", "uuid")]
#[case::with_the_record_of_another_schema("jsonb_set(obj_description('library'::regnamespace, 'pg_namespace')::jsonb, '{schema}', '\"loans\"')::text", "uuid")]
#[case::with_an_identity_of_another_type("obj_description('library'::regnamespace, 'pg_namespace')", "text")]
#[tokio::test]
async fn a_schema_of_the_application_is_refused_and_keeps_its_rows(#[case] record: &str, #[case] identity: &str) -> Result<(), Box<dyn Error>> {
    let (database, objects) = (SharedServer::of_this_run()?.database("foreign").await?, library(DECLARATION));
    settle(&database, &objects).await?;
    let comment = database.value::<String>(format!("SELECT format('COMMENT ON SCHEMA library IS %L', {record})")).await?;
    let taken = format!("DROP SCHEMA library CASCADE; CREATE SCHEMA library; CREATE TABLE library.installation (origin {identity}, cents bigint DEFAULT 1999); {comment}");
    database.execute(format!("{taken}; INSERT INTO library.installation DEFAULT VALUES")).await?;
    for answer in [installed(&database, &objects).await.map(drop), settle(&database, &objects).await.map(drop)] {
        assert_matches!(answer, Err(PostgresError::UnmanagedSchema { .. }), "{record} and an identity of type {identity}");
    }
    assert_eq!(database.value::<i64>("SELECT cents FROM library.installation").await?, 1_999, "the row of the application");
    Ok(())
}

#[rstest]
#[case::as_the_defaults_give_them(Privileges::Default, [true, true], false)]
#[case::routines_that_nobody_calls_unasked(Privileges::WithheldRoutines, [true, false], true)]
#[case::routines_for_everybody(Privileges::PublicRoutines, [false, true], true)]
#[case::nothing_but_for_the_owner(Privileges::Owner, [false, false], true)]
#[tokio::test]
async fn a_schema_is_open_to_those_it_names_and_a_wider_grant_is_a_drift(#[case] privileges: Privileges, #[case] rights: [bool; 2], #[case] is_drift: bool) -> Result<(), Box<dyn Error>> {
    let (database, objects) = (SharedServer::of_this_run()?.database("rights").await?, SchemaObjects { privileges, ..library(DECLARATION) });
    let role = format!("{}_reader", database.name);
    let reading = format!("SELECT ARRAY[has_table_privilege('{role}', 'library.item', 'SELECT'), has_function_privilege('{role}', 'library.held()', 'EXECUTE')]");
    database.execute(format!("CREATE ROLE {role}; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO {role}")).await?;
    settle(&database, &objects).await?;
    assert_eq!(database.value::<Vec<bool>>(&reading).await?, rights, "reading a table and calling a routine under {privileges:?}");
    database.execute(format!("GRANT SELECT (title) ON library.item TO {role}; GRANT EXECUTE ON FUNCTION library.held TO PUBLIC")).await?;
    assert_eq!(is_held(&database, &objects).await?, Some(!is_drift), "after a grant by hand under {privileges:?}");
    settle(&database, &objects).await?;
    assert_eq!(database.value::<Vec<bool>>(&reading).await?, rights, "once the grant was withdrawn under {privileges:?}");
    Ok(())
}
