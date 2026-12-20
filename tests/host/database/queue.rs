use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgPool};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_deployment::shares::{self, SharePlan, ShareRequests, worked};
use zirbana_document::catalog::postgres::{EngineRole, engine_role};
use zirbana_document::category::Category;
use zirbana_document::host::SYSTEM;
use zirbana_plan::connection::Bindings;
use zirbana_plan::resources::resolved;
use zirbana_plan::services::{ShareKind, spelled};
use zirbana_shares::postgres::server::mover;
use zirbana_shares::postgres::{Desired, Plan, roles};
use zirbana_state::record::CredentialKind;
use zirbana_worker::postgres::Postgres;
use zirbana_worker::postgres::maintenance::{Disposition, Mover, transfer};
use zirbana_worker::protocol::{Answer, InitialPosition, Outcome, Poll};

use super::server::{begun, login, options, sqlstate};

#[tokio::test]
async fn a_cross_database_send_follows_the_source_commit_and_recovers_a_blocked_destination() -> Result<(), Box<dyn Error>> {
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
    let resources = resolved(&zirbana_document::definition::Project::from_json(document.to_string().as_bytes())?.into_document(), SYSTEM).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let transfers = Bindings::new(&resources.instances).transfer_counts();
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
            transfers: transfers.get(owner).copied().unwrap_or_default(),
            sender_replicas,
        })
        .collect::<Vec<_>>();
    let plan = async |wanted| {
        shares::plan(ShareRequests::Postgres(wanted), &case.docker, &case.project, &case.instance, &case.held, NonZero::<usize>::MIN).await.map_err(|errors| io::Error::other(format!("{errors:?}")))
    };
    let first = plan(wanted.clone()).await?;
    let created = shares::apply(&case.docker, &case.project, &case.instance, &case.held, &first).await.map_err(|errors| io::Error::other(format!("{errors:?}")))?;
    assert_eq!(created, ["api_db", "api_events", "media_inbox"].map(str::to_owned).into());
    assert_eq!(plan(wanted).await?, SharePlan::Databases(Plan::default()));

    let open = async |role, database| -> Result<sqlx::PgConnection, Box<dyn Error>> { Ok(login(address.server, role, case.credential(role)?, database).await?) };
    let work = async |database| -> Result<(Mover, PgPool), Box<dyn Error>> {
        let role = engine_role(database, EngineRole::Mover);
        let password = case.credential(&role)?;
        let pool = PgPoolOptions::new().max_connections(2).connect_with(options(address.server, &role, password, database)).await?;
        Ok((mover(address.server, database, password)?, pool))
    };
    let ((source_mover, source), (home_mover, home), (stream_mover, log)) = (work("api_db").await?, work("media_inbox").await?, work("api_events").await?);
    let mut api = open("api_db", "api_db").await?;
    let mut observer = open("api_db", "api_db").await?;
    sqlx::query("CREATE TABLE upload (id int PRIMARY KEY)").execute(&mut api).await?;
    let mut together = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (17)").execute(&mut *together).await?;
    let committed = sqlx::query_scalar::<_, Uuid>("SELECT zirbana.send('uploads', '{\"id\":17}'::json, 'receipt-17')").fetch_one(&mut *together).await?;
    let event = sqlx::query_scalar::<_, Uuid>("SELECT zirbana.send('api_events', '{\"kind\":\"uploaded\",\"id\":17}'::json)").fetch_one(&mut *together).await?;
    let uploads = "SELECT id FROM upload ORDER BY id";
    assert!(sqlx::query_scalar::<_, i32>(uploads).fetch_all(&mut observer).await?.is_empty());
    assert_eq!((transfer(&source, &home).await?, transfer(&source, &log).await?), (Vec::new(), Vec::new()));
    together.commit().await?;
    let mut undone = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (29)").execute(&mut *undone).await?;
    let aborted = sqlx::query_scalar::<_, Uuid>("SELECT zirbana.send('uploads', '{\"id\":29}'::json)").fetch_one(&mut *undone).await?;
    undone.rollback().await?;
    assert_eq!(sqlx::query_scalar::<_, i32>(uploads).fetch_all(&mut observer).await?, [17]);
    let outbox = sqlx::query_scalar::<_, Uuid>("SELECT id FROM zirbana.outbox ORDER BY position").fetch_all(&source).await?;
    assert_eq!(outbox, [committed, event], "only the committed transaction publishes work, excluding {aborted}");
    observer.close().await?;

    let mut notify = open("notify_uploads", "media_inbox").await?;
    let admitted = sqlx::query_scalar::<_, Uuid>("SELECT zirbana.send('uploads', '{\"id\":31}'::json)").fetch_one(&mut notify).await?;
    let read = sqlstate(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&mut notify).await)?;
    let keyed = sqlstate(sqlx::query("SELECT zirbana.key(uuidv7(), 'a')").execute(&mut notify).await)?;
    assert_eq!((read.as_deref(), keyed.as_deref()), (Some("42501"), Some("42501")));
    notify.close().await?;

    let mut blocked = home.begin().await?;
    sqlx::query("LOCK TABLE zirbana.job IN ACCESS EXCLUSIVE MODE").execute(&mut *blocked).await?;
    let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *blocked).await?;
    let shutdown = CancellationToken::new();
    let homes = [home_mover, stream_mover.clone()];
    let serve = async || Ok::<(), Box<dyn Error>>(source_mover.run(&homes, shutdown.clone()).await?);
    let append = async || Ok::<(), Box<dyn Error>>(stream_mover.run(&[], shutdown.clone()).await?);
    let finish = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))";
        while !sqlx::query_scalar::<_, bool>(waiting).bind(holder).fetch_one(&home).await? {
            sleep(Duration::from_millis(25)).await;
        }
        let pending = "SELECT id FROM zirbana.outbox WHERE acked_at IS NULL ORDER BY position";
        let delivered = "SELECT EXISTS (SELECT FROM zirbana.log WHERE id = $1)";
        let acknowledged = "SELECT acked_at IS NOT NULL FROM zirbana.outbox WHERE id = $1";
        while !(sqlx::query_scalar::<_, bool>(delivered).bind(event).fetch_one(&log).await? && sqlx::query_scalar::<_, bool>(acknowledged).bind(event).fetch_one(&source).await?) {
            sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(sqlx::query_scalar::<_, Uuid>(pending).fetch_all(&source).await?, [committed]);
        blocked.rollback().await?;
        while sqlx::query_scalar::<_, Uuid>(pending).fetch_optional(&source).await?.is_some() {
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), Box<dyn Error>>(())
    };
    let monitor = async {
        let completion = timeout(Duration::from_secs(30), finish).await;
        shutdown.cancel();
        completion
    };
    let (completion, served, appended) = timeout(Duration::from_secs(35), async { tokio::join!(monitor, serve(), append()) }).await?;
    served?;
    appended?;
    completion??;
    assert_eq!(sqlx::query("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL WHERE id = $1").bind(committed).execute(&source).await?.rows_affected(), 1);
    assert_eq!(transfer(&source, &home).await?, [Disposition::Duplicate]);

    let mut media = open("media_inbox", "media_inbox").await?;
    let messages = sqlx::query_as::<_, (Uuid, i32)>("SELECT id, (message->>'id')::int FROM zirbana.lease('uploads', 5, 5, '30 seconds', NULL)").fetch_all(&mut media).await?;
    assert_eq!(messages, [(admitted, 31), (committed, 17)]);
    let senders = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM zirbana.queue WHERE name = 'uploads'").fetch_one(&mut media).await?;
    assert_eq!(senders, ["notify_uploads"]);
    let events = PgPoolOptions::new().max_connections(1).connect_with(options(address.server, "api_events", case.credential("api_events")?, "api_events")).await?;
    let reader = Postgres::new(events.clone()).stream("api_events".to_owned(), "api/notifications".to_owned(), InitialPosition::Start, Default::default());
    let Answer::Work(entry) = timeout(Duration::from_secs(5), reader.poll(Poll { slots: 1 })).await?? else {
        return Err(io::Error::other("the event stream supplied no entry").into());
    };
    assert_eq!((entry.lease.id.parse::<Uuid>()?, entry.position, entry.decode::<serde_json::Value>()?), (event, Some(0), json!({"kind":"uploaded","id":17})));
    reader.complete(entry.lease.completion(Outcome::Completed)).await?;
    reader.shutdown(Default::default());
    assert!(matches!(timeout(Duration::from_secs(5), reader.poll(Poll { slots: 0 })).await??, Answer::Shutdown));
    let cursor = sqlx::query_as::<_, (i64, bool)>("SELECT position, token IS NULL FROM zirbana.reader WHERE stream = 'api_events' AND \"group\" = 'api/notifications'").fetch_one(&log).await?;
    assert_eq!(cursor, (1, true));
    let rows = sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT name, stream, receiver FROM zirbana.queue ORDER BY name").fetch_all(&mut api).await?;
    assert_eq!(rows, [("api_events".to_owned(), true, Some("api".to_owned())), ("uploads".to_owned(), false, Some("media".to_owned()))]);

    api.close().await?;
    media.close().await?;
    tokio::join!(source.close(), home.close(), log.close(), events.close());
    Ok(case.cleanup.closed().await?)
}
