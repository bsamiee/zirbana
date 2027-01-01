use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use sqlx::Connection;
use zirbana_postgres::docker::{Configuration, Storage};
use zirbana_postgres::roles::{LoginSpec, RoleChange};
use zirbana_postgres::{PostgresError, ServerSpec};
use zirbana_postgres_tests::{OwnServer, SharedServer, image, login, stated};

use super::{App, Folder, planned};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn copies_made_at_once_are_what_a_reconcile_would_have_made_and_leave_nothing() -> Result<(), Box<dyn Error>> {
    const FOUND: &str = "SELECT count(*), bool_and(tableowner = $1), current_setting('statement_timeout') FROM pg_tables WHERE schemaname = 'public'";
    let (shared, folder) = (SharedServer::of_this_run()?, Folder::new("CREATE TABLE stock (id bigint PRIMARY KEY);\nCREATE TABLE sale (id bigint);"));
    let settings = stated(&[("statement_timeout", "1137ms")]);
    let copies = [(); 4].map(|()| App { extensions: BTreeMap::from([("vector".to_owned(), None)]), settings: settings.clone(), ..App::on(&shared, "tests") });
    let relay = |copy: &App| format!("{}_relay", copy.name);
    let entering = join_all(copies.iter().map(async |copy| {
        let relay = relay(copy);
        let mut spec = ServerSpec { logins: vec![LoginSpec { role: &relay, .. }], ..copy.server_spec(copy.with(&folder)) };
        spec.credentials.insert(&relay, shared.password);
        copy.server().copy(&spec).await?;
        login(shared.port, &relay, shared.password, "postgres").await?.close().await?;
        let mut writer = copy.login(&copy.roles.writer).await?;
        Ok::<_, PostgresError>(sqlx::query_as::<_, (i64, bool, String)>(FOUND).bind(&copy.roles.owner).fetch_one(&mut writer).await?)
    }));
    let visited = entering.await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(visited, BTreeSet::from([(2, true, "1137ms".to_owned())]), "tables of each copy, whether its own role owns them, and its setting");

    let [first, ..] = &copies;
    let spec = first.server_spec(first.with(&folder));
    let plan = planned(&first.server(), &spec).await?;
    let changes = plan.databases.values().map(|database| database.changes.len() + database.preparation.len() + database.schema.as_ref().map_or(0, |proposal| proposal.steps.len()));
    assert_eq!(changes.sum::<usize>(), 0, "changes, statements and steps of a schema in {:?} for a copy", plan.databases);
    assert!(
        plan.roles.values().flat_map(|role| &role.changes).all(|change| matches!(change, RoleChange::LimitConnections(_))),
        "{:?} for a copy, where connection limits alone may be left",
        plan.roles
    );

    let dropped = join_all(copies.iter().map(async |copy| {
        copy.server().drop_databases(&ServerSpec { recorded: &copy.recorded(), logins: vec![LoginSpec { role: &relay(copy), .. }], .. }).await?;
        Ok::<_, PostgresError>(copy.remaining().await?)
    }));
    let remaining = dropped.await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    assert_eq!(remaining, [""; 0], "databases and roles after the last copy");
    Ok(())
}

#[tokio::test]
async fn a_copy_without_a_declared_schema_lets_its_writer_create_tables_for_its_reader() -> Result<(), Box<dyn Error>> {
    let copy = App { extensions: BTreeMap::from([("citext".to_owned(), None)]), ..App::new("tests")? };
    let spec = copy.server_spec(copy.spec());
    copy.server().copy(&spec).await?;
    sqlx::raw_sql("CREATE TABLE note (body citext); INSERT INTO note VALUES ('Kept')").execute(&mut copy.login(&copy.roles.writer).await?).await?;
    let found = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note WHERE body = 'KEPT'").fetch_one(&mut copy.login(&copy.roles.reader).await?).await?;
    assert_eq!(found, 1, "rows the reader finds in a table the writer created");
    let plan = planned(&copy.server(), &spec).await?;
    assert!(plan.databases.is_empty(), "{plan:?} for the database of a copy");
    Ok(())
}

#[tokio::test]
async fn an_unsynced_server_that_was_killed_comes_back_with_what_was_committed() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::of(Configuration { image: image("postgres")?, storage: Storage::Unsynced, .. }).await?;
    own.execute("postgres", &["CREATE TABLE note (body text)", "INSERT INTO note VALUES ('committed')"]).await?;
    let mut writer = own.login(own.port, "postgres", "postgres").await?;
    sqlx::raw_sql("BEGIN; INSERT INTO note VALUES ('open')").execute(&mut writer).await?;
    own.docker.kill(&own.container()).await?;
    Box::pin(own.server().run(&own.configuration)).await?;
    let rows = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_all(&mut own.login(own.port, "postgres", "postgres").await?).await?;
    assert_eq!(rows, ["committed"], "rows of the server after its end");
    Ok(())
}
