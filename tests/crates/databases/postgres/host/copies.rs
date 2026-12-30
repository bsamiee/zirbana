use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use secrecy::SecretString;
use sqlx::Connection;
use zirbana_postgres::databases::DatabasePlan;
use zirbana_postgres::docker::{Configuration, Storage};
use zirbana_postgres::roles::{LoginSpec, RoleChange};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, PostgresError, ServerSpec};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, login};

use super::declared::{Declared, changes};
use super::roles::remaining;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn copies_made_at_once_are_what_a_reconcile_would_have_made_and_leave_nothing() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let table = |index| (PathBuf::from(format!("{index:03}.sql")), format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);").into_bytes());
    let files = (0..3).map(table).collect::<BTreeMap<_, _>>();
    let schema = Desired::Declared { declaration: Declaration { files: &files, allowed_hazards: const { &BTreeSet::new() }, .. }, evaluation: shared.evaluation() };
    let copies = iter::repeat_with(|| {
        let mut copy = Declared::new(&shared, "tests", &password);
        copy.settings = BTreeMap::from([("statement_timeout".to_owned(), "1137ms".to_owned())]);
        copy.extensions = BTreeMap::from([("vector".to_owned(), None)]);
        copy.credentials.insert(format!("{}_relay", copy.name), &password);
        copy
    });
    let copies = copies.take(4).collect::<Vec<_>>();
    let entering = join_all(copies.iter().map(async |copy| {
        let relay = format!("{}_relay", copy.name);
        let (databases, logins) = ([DatabaseSpec { schema: Some(schema), ..copy.spec() }], [LoginSpec { role: &relay, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }]);
        copy.server.copy(&ServerSpec { databases: &databases, logins: &logins, credentials: &copy.credentials, .. }).await?;
        login(shared.port, &relay, &password, "postgres").await?.close().await?;
        let mut writer = login(shared.port, &copy.roles.writer, &password, &copy.name).await?;
        let found = "SELECT count(*), bool_and(tableowner = $1), current_setting('statement_timeout') FROM pg_tables WHERE schemaname = 'public'";
        Ok::<_, PostgresError>(sqlx::query_as::<_, (i64, bool, String)>(found).bind(&copy.roles.owner).fetch_one(&mut writer).await?)
    }));
    let visited = entering.await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(visited, BTreeSet::from([(3, true, "1137ms".to_owned())]), "tables of each copy, whether its own role owns them, and its setting");

    let first = copies.first().ok_or("no copy was made")?;
    let databases = [DatabaseSpec { schema: Some(schema), ..first.spec() }];
    let spec = first.server_spec(&databases);
    let plan = changes(&first.server, &spec).await?;
    let is_same = |database: &DatabasePlan<'_>| database.schema.as_ref().is_some_and(|proposal| proposal.steps.is_empty()) && DatabasePlan { schema: None, ..database.clone() }.is_empty();
    let is_settled = plan.databases.values().all(is_same) && plan.roles.values().flatten().all(|change| matches!(change, RoleChange::LimitConnections(_)));
    assert!(is_settled, "{plan:?} for a copy, where the connection limits alone may be left");

    let dropped = join_all(copies.iter().map(async |copy| {
        let relay = format!("{}_relay", copy.name);
        let logins = [LoginSpec { role: &relay, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
        copy.server.drop_databases(&ServerSpec { databases: &[copy.spec()], logins: &logins, .. }).await
    }));
    dropped.await.into_iter().collect::<Result<(), _>>()?;
    assert_eq!(remaining(&shared, &copies.iter().collect::<Vec<_>>()).await?, [""; 0], "databases and roles after the last copy");
    Ok(())
}

#[tokio::test]
async fn a_copy_without_a_declared_schema_lets_its_writer_create_tables_for_its_reader() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let copy = Declared { extensions: BTreeMap::from([("citext".to_owned(), None)]), ..Declared::new(&shared, "tests", &password) };
    copy.server.copy(&ServerSpec { databases: &[copy.spec()], credentials: &copy.credentials, .. }).await?;
    sqlx::raw_sql("CREATE TABLE note (body citext); INSERT INTO note VALUES ('Kept')").execute(&mut login(shared.port, &copy.roles.writer, &password, &copy.name).await?).await?;
    let found = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note WHERE body = 'KEPT'").fetch_one(&mut login(shared.port, &copy.roles.reader, &password, &copy.name).await?).await?;
    assert_eq!(found, 1, "rows the reader finds in a table the writer created");
    let databases = [copy.spec()];
    let spec = copy.server_spec(&databases);
    let plan = changes(&copy.server, &spec).await?;
    assert!(plan.databases.is_empty(), "{plan:?} for the database of a copy");
    Ok(copy.dropped().await?)
}

#[tokio::test]
async fn an_unsynced_server_that_was_killed_comes_back_with_what_was_committed() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::of(Configuration { image: image("postgres")?, storage: Storage::Unsynced, .. }).await?;
    let (container, [direct, _]) = (own.container(), own.ports);
    let mut writer = own.login(direct, "postgres", "postgres").await?;
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('committed')").execute(&mut writer).await?;
    sqlx::raw_sql("BEGIN; INSERT INTO note VALUES ('open')").execute(&mut writer).await?;
    own.docker.kill(&container).await?;
    let is_ended = writer.ping().await.is_err();
    Box::pin(own.server().run(&own.configuration(&BTreeMap::new()))).await?;
    let mut rows = Vec::new();
    for port in own.ports {
        rows.push(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_all(&mut own.login(port, "postgres", "postgres").await?).await?);
    }
    assert_eq!((is_ended, rows), (true, vec![vec!["committed".to_owned()]; 2]), "whether the open session ended, then the rows through the server and its pooler");
    Ok(())
}
