use core::{assert_matches, error::Error, time::Duration};

use futures::future::join_all;
use rstest::rstest;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{IdentityColumn, Privileges, SchemaChange, SchemaObjects};
use zirbana_postgres_tests::{Database, SharedServer, both};

// --- [VALUES] --------------------------------------------------------------------------

const DECLARATION: &str = "
CREATE TABLE library.installation (one boolean PRIMARY KEY DEFAULT true CHECK (one), origin uuid NOT NULL DEFAULT gen_random_uuid());
CREATE TABLE library.item (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, title text NOT NULL DEFAULT '' CONSTRAINT short CHECK (length(title) < 99));
CREATE INDEX by_title ON library.item (title);
CREATE FUNCTION library.held() RETURNS bigint LANGUAGE sql STABLE BEGIN ATOMIC SELECT count(*) FROM library.item; END;
";

const GRANTS: &str = "GRANT SELECT (title) ON library.item TO READER; GRANT EXECUTE ON FUNCTION library.held TO PUBLIC";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn settle(database: &Database, objects: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { objects.reconcile(&mut *database.pool.acquire().await?).await }
async fn installed(database: &Database, objects: &SchemaObjects<'_>) -> Result<bool, PostgresError> { objects.install(&mut *database.pool.acquire().await?).await }
async fn is_held(database: &Database, objects: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> { objects.is_current(&mut *database.pool.acquire().await?).await }

// --- [FIXTURES] ------------------------------------------------------------------------

const fn library(declaration: &str) -> SchemaObjects<'_> {
    let identity_column = Some(IdentityColumn { table: "installation", name: "origin", data_type: "uuid" });
    let rows = "INSERT INTO library.installation DEFAULT VALUES ON CONFLICT DO NOTHING";
    SchemaObjects { name: "library", declaration, rows, privileges: Privileges::WithheldRoutines, identity_column, .. }
}

fn taken(record: &str, identity: &str) -> String {
    format!(
        "DO $$ DECLARE record text := obj_description('library'::regnamespace, 'pg_namespace'); BEGIN
             DROP SCHEMA library CASCADE; CREATE SCHEMA library; CREATE TABLE library.installation (origin {identity});
             EXECUTE format('COMMENT ON SCHEMA library IS %L', {record});
         END $$"
    )
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    const NEXT: &str = "
ALTER TABLE library.item ADD COLUMN returned_at timestamptz;
CREATE INDEX by_return ON library.item (returned_at);
DROP FUNCTION library.held;
CREATE FUNCTION library.held() RETURNS numeric LANGUAGE sql STABLE BEGIN ATOMIC SELECT count(*) FROM library.item WHERE returned_at IS NULL; END;
CREATE FUNCTION library.lend(lent bigint) RETURNS void LANGUAGE sql BEGIN ATOMIC UPDATE library.item SET returned_at = NULL WHERE id = lent; END;
";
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
        let planned = next.plan(&mut *by_hand.pool.acquire().await?).await?;
        assert_eq!((planned.change, is_held(&by_hand, &next).await?), (change, before), "the schema once its plan has {:?}", planned.statements);
        by_hand.execute(planned.statements.join(";\n")).await?;
    }
    assert_eq!(upgraded.definition("library").await?, by_hand.definition("library").await?, "what pg_dump reads after the upgrade, or after somebody ran the statements of a plan");
    Ok(())
}

#[rstest]
#[case::an_index_that_is_gone(Privileges::WithheldRoutines, [true, false], "DROP INDEX library.by_title")]
#[case::a_table_that_is_gone(Privileges::WithheldRoutines, [true, false], "DROP TABLE library.item CASCADE")]
#[case::rows_that_are_hidden(Privileges::WithheldRoutines, [true, false], "ALTER TABLE library.item ENABLE ROW LEVEL SECURITY")]
#[case::routines_that_nobody_calls_unasked(Privileges::WithheldRoutines, [true, false], "GRANT EXECUTE ON FUNCTION library.held TO PUBLIC")]
#[case::routines_for_everybody(Privileges::PublicRoutines, [false, true], GRANTS)]
#[case::nothing_but_for_the_owner(Privileges::Owner, [false, false], GRANTS)]
#[case::grants_where_the_defaults_decide(Privileges::Default, [true, true], GRANTS, SchemaChange::Unchanged)]
#[tokio::test]
async fn a_start_refuses_each_drift_and_a_repair_undoes_it_beside_what_the_application_keeps_there(
    #[case] privileges: Privileges,
    #[case] rights: [bool; 2],
    #[case] drift: &str,
    #[case(default(SchemaChange::Repaired))] change: SchemaChange,
) -> Result<(), Box<dyn Error>> {
    const KEPT: &str = "CREATE TABLE library.note (body text); CREATE FUNCTION library.noted() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'";
    let (database, objects) = (SharedServer::of_this_run()?.database("drift").await?, SchemaObjects { privileges, ..library(DECLARATION) });
    let reader = format!("{}_reader", database.name);
    let open = format!("SELECT ARRAY[has_table_privilege('{reader}', 'library.item', 'SELECT'), has_function_privilege('{reader}', 'library.held()', 'EXECUTE')]");
    let state = async || Ok::<_, Box<dyn Error>>((database.value::<Vec<bool>>(&open).await?, database.definition("library").await?));
    database.execute(format!("CREATE ROLE {reader}; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO {reader}")).await?;
    let created = join_all([(); 3].map(|()| installed(&database, &objects))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three programs that start on an empty database");
    database.execute(KEPT).await?;
    let before = state().await?;
    assert_eq!(before.0, rights, "whether somebody else reads a table and calls a routine");

    database.execute(drift.replace("READER", &reader)).await?;
    let started = installed(&database, &objects).await;
    assert_eq!(matches!(started, Err(PostgresError::SchemaChanged { .. })), change == SchemaChange::Repaired, "{started:?} of a start after the drift");
    assert_eq!([settle(&database, &objects).await?, settle(&database, &objects).await?], [change, SchemaChange::Unchanged], "a repair, and its repetition");
    assert_eq!(state().await? == before, change == SchemaChange::Repaired, "whether the drift is undone, in the rights and in what pg_dump reads");
    Ok(())
}

#[rstest]
#[case::a_schema_without_a_record(&taken("NULL", "uuid"), None)]
#[case::one_with_the_record_of_another_schema(&taken(r#"jsonb_set(record::jsonb, '{schema}', '"loans"')"#, "uuid"), None)]
#[case::one_with_an_identity_of_another_type(&taken("record", "text"), None)]
#[case::a_column_in_a_table_of_ours("ALTER TABLE library.item ADD COLUMN paid int", Some("column library.item.paid"))]
#[case::a_routine_beside_ours("CREATE FUNCTION library.total(int) RETURNS int LANGUAGE sql AS 'SELECT 1999'", Some("routine library.total(integer)"))]
#[tokio::test]
async fn what_the_application_made_under_our_name_is_refused_and_stays(#[case] made: &str, #[case] refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    let (database, objects) = (SharedServer::of_this_run()?.database("foreign").await?, library(DECLARATION));
    settle(&database, &objects).await?;
    database.execute(made).await?;
    let before = database.definition("library").await?;
    assert_matches!(installed(&database, &objects).await, Err(_), "a start beside it");
    let subject = match settle(&database, &objects).await {
        Err(PostgresError::UnmanagedSchema { .. }) => None,
        Err(PostgresError::Refused { subject, .. }) => Some(subject),
        answer => return Err(format!("{answer:?} in place of a refusal").into()),
    };
    assert_eq!((subject.as_deref(), database.definition("library").await?), (refused, before), "the object that is refused, or the whole schema, and what pg_dump reads afterwards");
    Ok(())
}
