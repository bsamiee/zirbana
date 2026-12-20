use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::json;
use sqlx::Connection;
use sqlx::postgres::PgPoolOptions;
use zirbana_deployment::shares::{SharePlan, ShareRequests, apply_shares, plan_shares, worked};
use zirbana_document::catalog::postgres::{EngineRole, engine_role};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_plan::resources::resolved;
use zirbana_plan::shares::{ShareKind, spelled};
use zirbana_shares::postgres::{Desired, Plan, roles};
use zirbana_state::record::CredentialKind;
use zirbana_worker::postgres::maintenance::{Disposition, append, transfer};

use super::server::{begun, login, options, sqlstate};

#[tokio::test]
async fn a_cross_database_send_follows_the_source_commit_and_keeps_its_identity_on_replay() -> Result<(), Box<dyn Error>> {
    let document = json!({
        "schema": env!("CARGO_PKG_VERSION"), "backend": "upload-receipts",
        "apps": [
            {
                "id":"app:api", "source":{"node":{"folder":"./apps/api"}},
                "needs":{"db":{"postgres":{}}, "uploads":{"queue":{"name":"uploads", "retention":"3d"}}, "events":{"stream":{"retention":"5d"}}}
            },
            {"id":"app:media", "source":{"node":{"folder":"./apps/media"}}, "needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}}}},
            {"id":"app:notify", "source":{"node":{"folder":"./apps/notify"}}, "needs":{"uploads":{"queue":{"name":"uploads", "retention":"3d"}}}}
        ]
    });
    let resources = resolved(&Document::validated(document.to_string().as_bytes())?, SYSTEM).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let databases = resources
        .instances
        .iter()
        .flat_map(|instance| &instance.shares)
        .filter_map(|share| match &share.kind {
            ShareKind::Database { queues, streams, .. } => {
                let (rows, replicas) = worked(queues, streams);
                Some((&share.owner, spelled(&share.owner, Category::RelationalDatabase), rows, replicas))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let asks = databases.iter().flat_map(|(_, name, rows, _)| [name.clone(), engine_role(name, EngineRole::Reader)].into_iter().chain(roles(name, rows))).map(|role| (role, CredentialKind::Login));
    let case = begun("host-queue", [], asks.collect()).await?;
    let address = case.address()?;
    let wanted = databases
        .iter()
        .map(|(owner, spelling, work, sender_replicas)| Desired {
            owner,
            spelling,
            extensions: const { &BTreeSet::new() },
            settings: const { &BTreeMap::new() },
            folder: None,
            replicas: 1,
            work,
            sender_replicas,
        })
        .collect::<Vec<_>>();
    let plan = async |wanted| {
        plan_shares(ShareRequests::Postgres(wanted), &case.docker, &case.project, &case.instance, &case.held, NonZero::<usize>::MIN).await.map_err(|errors| io::Error::other(format!("{errors:?}")))
    };
    let first = plan(wanted.clone()).await?;
    let created = apply_shares(&case.docker, &case.project, &case.instance, &case.held, &first).await.map_err(|errors| io::Error::other(format!("{errors:?}")))?;
    assert_eq!(created, ["api_db", "api_events", "media_inbox"].map(str::to_owned).into());
    assert_eq!(plan(wanted).await?, SharePlan::Databases(Plan::default()));

    let open = async |role, database| -> Result<sqlx::PgConnection, Box<dyn Error>> { Ok(login(address.server, role, case.credential(role)?, database).await?) };
    let mover = async |role, database| -> Result<sqlx::PgPool, Box<dyn Error>> {
        Ok(PgPoolOptions::new().max_connections(1).connect_with(options(address.server, role, case.credential(role)?, database)).await?)
    };
    let (source, home, log) = (mover("api_db_mover", "api_db").await?, mover("media_inbox_mover", "media_inbox").await?, mover("api_events_mover", "api_events").await?);
    let mut api = open("api_db", "api_db").await?;
    sqlx::query("CREATE TABLE upload (id int PRIMARY KEY)").execute(&mut api).await?;
    let mut together = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (17)").execute(&mut *together).await?;
    let committed = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{\"id\":17}'::json, 'receipt-17')::text").fetch_one(&mut *together).await?;
    sqlx::query("SELECT zirbana.send('api_events', '{\"kind\":\"uploaded\",\"id\":17}'::json)").execute(&mut *together).await?;
    assert_eq!((transfer(&source, &home).await?, transfer(&source, &log).await?), (Vec::new(), Vec::new()));
    together.commit().await?;
    let mut undone = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (29)").execute(&mut *undone).await?;
    sqlx::query("SELECT zirbana.send('uploads', '{\"id\":29}'::json)").execute(&mut *undone).await?;
    undone.rollback().await?;
    let saved = sqlx::query_scalar::<_, i32>("SELECT id FROM upload ORDER BY id").fetch_all(&mut api).await?;
    assert_eq!(saved, [17]);

    let mut notify = open("notify_uploads", "media_inbox").await?;
    let admitted = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{\"id\":31}'::json)::text").fetch_one(&mut notify).await?;
    let read = sqlstate(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&mut notify).await)?;
    let keyed = sqlstate(sqlx::query("SELECT zirbana.key(uuidv7(), 'a')").execute(&mut notify).await)?;
    assert_eq!((read.as_deref(), keyed.as_deref()), (Some("42501"), Some("42501")));
    notify.close().await?;

    let moved = (transfer(&source, &home).await?, transfer(&source, &log).await?);
    assert_eq!(moved, (vec![Disposition::Job], vec![Disposition::Job]));
    assert!(transfer(&source, &home).await?.is_empty());
    assert_eq!(sqlx::query("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL WHERE id = $1::uuid").bind(&committed).execute(&source).await?.rows_affected(), 1);
    assert_eq!(transfer(&source, &home).await?, [Disposition::Duplicate]);
    assert_eq!(append(&log, "api_events").await?, 1);

    let mut media = open("media_inbox", "media_inbox").await?;
    let messages = sqlx::query_as::<_, (String, i32)>("SELECT id, (message->>'id')::int FROM zirbana.lease('uploads', 5, 5, '30 seconds', NULL)").fetch_all(&mut media).await?;
    assert_eq!(messages, [(admitted, 31), (committed, 17)]);
    let senders = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM zirbana.queue WHERE name = 'uploads'").fetch_one(&mut media).await?;
    assert_eq!(senders, ["notify_uploads"]);
    let mut events = open("api_events", "api_events").await?;
    let entries = sqlx::query_as::<_, (String, i32)>("SELECT payload->>'kind', (payload->>'id')::int FROM zirbana.log").fetch_all(&mut events).await?;
    assert_eq!(entries, [("uploaded".to_owned(), 17)]);
    let rows = sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT name, stream, receiver FROM zirbana.queue ORDER BY name").fetch_all(&mut api).await?;
    assert_eq!(rows, [("api_events".to_owned(), true, Some("api".to_owned())), ("uploads".to_owned(), false, Some("media".to_owned()))]);

    api.close().await?;
    media.close().await?;
    events.close().await?;
    tokio::join!(source.close(), home.close(), log.close());
    Ok(case.cleanup.closed().await?)
}
