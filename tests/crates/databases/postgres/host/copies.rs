use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use sqlx::Connection;
use zirbana_postgres::databases::{Contents, DatabasePlan};
use zirbana_postgres::docker::{Configuration, Storage};
use zirbana_postgres::roles::{LoginSpec, RoleChange};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{PostgresError, ServerSpec};
use zirbana_postgres_tests::{OwnServer, SharedServer, image, login};

use super::{App, planned};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn copies_made_at_once_are_what_a_reconcile_would_have_made_and_leave_nothing() -> Result<(), Box<dyn Error>> {
    let shared = SharedServer::of_this_run()?;
    let table = |index| (PathBuf::from(format!("{index:03}.sql")), format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL);").into_bytes());
    let files = (0..3).map(table).collect::<BTreeMap<_, _>>();
    let schema = Desired::Declared { declaration: Declaration { files: &files, allowed_hazards: const { &BTreeSet::new() }, .. }, evaluation: shared.evaluation() };
    let copies = iter::repeat_with(|| App {
        extensions: BTreeMap::from([("vector".to_owned(), None)]),
        settings: BTreeMap::from([("statement_timeout".to_owned(), "1137ms".to_owned())]),
        ..App::on(&shared, "tests")
    });
    let copies = copies.take(4).collect::<Vec<_>>();
    let entering = join_all(copies.iter().map(async |copy| {
        let relay = format!("{}_relay", copy.name);
        let databases = vec![copy.creating(Contents { schema: Some(schema), ..copy.contents() })];
        let logins = vec![LoginSpec { role: &relay, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
        let credentials = copy.roles.iter().chain([relay.as_str()]).map(|role| (role, shared.password)).collect();
        copy.server().copy(&ServerSpec { databases, logins, credentials, .. }).await?;
        login(shared.port, &relay, shared.password, "postgres").await?.close().await?;
        let mut writer = copy.login(&copy.roles.writer).await?;
        let found = "SELECT count(*), bool_and(tableowner = $1), current_setting('statement_timeout') FROM pg_tables WHERE schemaname = 'public'";
        Ok::<_, PostgresError>(sqlx::query_as::<_, (i64, bool, String)>(found).bind(&copy.roles.owner).fetch_one(&mut writer).await?)
    }));
    let visited = entering.await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(visited, BTreeSet::from([(3, true, "1137ms".to_owned())]), "tables of each copy, whether its own role owns them, and its setting");

    let first = copies.first().ok_or("no copy was made")?;
    let spec = first.server_spec(first.creating(Contents { schema: Some(schema), ..first.contents() }));
    let plan = planned(&first.server(), &spec).await?;
    let is_same =
        |database: &DatabasePlan<'_>| database.schema.as_ref().is_some_and(|proposal| proposal.steps.is_empty()) && DatabasePlan { schema: None, grants: Vec::new(), ..database.clone() }.is_empty();
    let is_settled = plan.databases.values().all(is_same) && plan.roles.values().flat_map(|role| &role.changes).all(|change| matches!(change, RoleChange::LimitConnections(_)));
    assert!(is_settled, "{plan:?} for a copy, where the connection limits alone may be left");

    let dropped = join_all(copies.iter().map(async |copy| {
        let relay = format!("{}_relay", copy.name);
        let logins = vec![LoginSpec { role: &relay, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
        copy.server().drop_databases(&ServerSpec { databases: vec![copy.spec()], logins, .. }).await?;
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
