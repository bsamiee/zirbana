use core::error::Error;
use core::time::Duration;
use std::io;

use serde_json::json;
use sqlx::Connection;
use sqlx::postgres::PgPoolOptions;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{InitialPosition, Outcome, Poll, Postgres, Shutdown, WorkerConfig, WorkerEvent};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::Endpoints;

use super::server::{login, options, sqlstate};
use super::worker::{leased, relay};
use crate::support::services::{LocalServices, credential, endpoints, shared};

#[tokio::test]
async fn a_cross_database_send_follows_the_source_commit_and_recovers_a_blocked_destination() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-queue").await?;
    let document = json!({
        "schema": env!("CARGO_PKG_VERSION"), "backend": case.backend, "local": shared(ResourceKind::Postgres, &[]),
        "apps": [
            {
                "id":"app:api", "source":{"node":{"folder":"./apps/api"}},
                "resources":{"db":{"postgres":{}}, "uploads":{"queue":{"name":"uploads", "retention":"3d"}}, "events":{"stream":{"retention":"5d"}}}
            },
            {"id":"app:media", "source":{"node":{"folder":"./apps/media"}}, "resources":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}}}},
            {"id":"app:notify", "source":{"node":{"folder":"./apps/notify"}}, "resources":{"uploads":{"queue":{"name":"uploads", "retention":"3d"}}}}
        ]
    });
    case.apply_document(&document).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let address = endpoints(&held)?;
    let password = |role: &str| credential(&held, role, Generated::Password);

    let open = async |role, database| -> Result<sqlx::PgConnection, Box<dyn Error>> { Ok(login(address.server, role, password(role)?, database).await?) };
    let work = async |database, connections| -> Result<(OutboxRelay, Postgres), Box<dyn Error>> {
        let role = engine_role(database, EngineRole::Mover);
        let secret = password(&role)?;
        let pool = PgPoolOptions::new().max_connections(connections).connect_with(options(address.server, &role, secret, database)).await?;
        Ok((OutboxRelay::new(Endpoints { administrator: &role, superuser: false, password: secret, ..address }.options(database)?, Schema::default()), Postgres::new(pool, Schema::default())))
    };
    let ((source_relay, source), (destination_relay, home), (stream_relay, log)) = (work("api_db", 1).await?, work("media_inbox", 2).await?, work("api_events", 1).await?);
    let mut api = open("api_db", "api_db").await?;
    let mut observer = open("api_db", "api_db").await?;
    sqlx::query("CREATE TABLE upload (id int PRIMARY KEY)").execute(&mut api).await?;
    let mut together = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (17)").execute(&mut *together).await?;
    let committed = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":17}'::json, 'receipt-17')").fetch_one(&mut *together).await?;
    let event = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('api_events', '{\"kind\":\"uploaded\",\"id\":17}'::json)").fetch_one(&mut *together).await?;
    let uploads = "SELECT id FROM upload ORDER BY id";
    assert_eq!(sqlx::query_scalar::<_, i32>(uploads).fetch_all(&mut observer).await?, Vec::<i32>::new());
    assert_eq!((relay(source.pool(), home.pool()).await?, relay(source.pool(), log.pool()).await?), (Vec::new(), Vec::new()));
    together.commit().await?;
    let mut undone = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (29)").execute(&mut *undone).await?;
    let aborted = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":29}'::json)").fetch_one(&mut *undone).await?;
    undone.rollback().await?;
    assert_eq!(sqlx::query_scalar::<_, i32>(uploads).fetch_all(&mut observer).await?, [17]);
    let outbox = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.outbox ORDER BY position").fetch_all(source.pool()).await?;
    assert_eq!(outbox, [committed, event], "only the committed transaction publishes work, excluding {aborted}");
    observer.close().await?;

    let mut notify = open("notify_uploads", "media_inbox").await?;
    let admitted = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":31}'::json)").fetch_one(&mut notify).await?;
    let read = sqlstate(sqlx::query("SELECT count(*) FROM jobs.job").execute(&mut notify).await)?;
    let keyed = sqlstate(sqlx::query("SELECT jobs.idempotency_key(uuidv7(), 'a')").execute(&mut notify).await)?;
    assert_eq!((read.as_deref(), keyed.as_deref()), (Some("42501"), Some("42501")));
    notify.close().await?;

    let mut blocked = home.pool().begin().await?;
    sqlx::query("LOCK TABLE jobs.job IN ACCESS EXCLUSIVE MODE").execute(&mut *blocked).await?;
    let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *blocked).await?;
    let shutdown = CancellationToken::new();
    let homes = [destination_relay.destination(["uploads"]), stream_relay.clone().destination(["api_events"])];
    let serve = async || Ok::<(), Box<dyn Error>>(source_relay.run(&homes, shutdown.clone()).await?);
    let append = async || Ok::<(), Box<dyn Error>>(stream_relay.run(&[], shutdown.clone()).await?);
    let finish = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))";
        while !sqlx::query_scalar::<_, bool>(waiting).bind(holder).fetch_one(home.pool()).await? {
            sleep(Duration::from_millis(25)).await;
        }
        let pending = "SELECT id FROM jobs.outbox WHERE acknowledged_at IS NULL ORDER BY position";
        let delivered = "SELECT EXISTS (SELECT FROM jobs.stream_record WHERE id = $1)";
        let acknowledged = "SELECT acknowledged_at IS NOT NULL FROM jobs.outbox WHERE id = $1";
        while !(sqlx::query_scalar::<_, bool>(delivered).bind(event).fetch_one(log.pool()).await? && sqlx::query_scalar::<_, bool>(acknowledged).bind(event).fetch_one(source.pool()).await?) {
            sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(sqlx::query_scalar::<_, Uuid>(pending).fetch_all(source.pool()).await?, [committed]);
        blocked.rollback().await?;
        while sqlx::query_scalar::<_, Uuid>(pending).fetch_optional(source.pool()).await?.is_some() {
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), Box<dyn Error>>(())
    };
    let monitor = async {
        let completion = timeout(Duration::from_secs(30), finish).await;
        shutdown.cancel();
        completion
    };
    let (completion, served, appended) = timeout(Duration::from_secs(35), async { tokio::join!(Box::pin(monitor), Box::pin(serve()), Box::pin(append())) }).await?;
    served?;
    appended?;
    completion??;
    assert_eq!(sqlx::query("UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL WHERE id = $1").bind(committed).execute(source.pool()).await?.rows_affected(), 1);
    assert_eq!(relay(source.pool(), home.pool()).await?, ["duplicate"]);

    let mut media = open("media_inbox", "media_inbox").await?;
    let messages = sqlx::query_as::<_, (Uuid, i32)>("SELECT id, (message->>'id')::int FROM jobs.lease('uploads', 5, 5, '30 seconds', NULL)").fetch_all(&mut media).await?;
    assert_eq!(messages, [(admitted, 31), (committed, 17)]);
    let senders = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM jobs.queue WHERE name = 'uploads'").fetch_one(&mut media).await?;
    assert_eq!(senders, ["notify_uploads"]);
    let events = PgPoolOptions::new().max_connections(1).connect_with(options(address.server, "api_events", password("api_events")?, "api_events")).await?;
    let reader = Postgres::new(events.clone(), Schema::default()).stream("api_events".to_owned(), "api/notifications".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let WorkerEvent::Work(entry) = timeout(Duration::from_secs(5), reader.poll(Poll { slots: 1 })).await?? else {
        return Err(io::Error::other("the event stream supplied no entry").into());
    };
    assert_eq!((entry.position, entry.decode::<serde_json::Value>()?), (Some(0), json!({"kind":"uploaded","id":17})));
    reader.complete(entry.lease.completion(Outcome::Completed)).await?;
    reader.shutdown(Shutdown::default());
    assert!(matches!(timeout(Duration::from_secs(5), reader.poll(Poll { slots: 0 })).await??, WorkerEvent::Shutdown));
    let groups = Schema::default().statistics(log.pool()).await?.consumer_groups;
    assert!(matches!(groups.as_slice(), [group] if group.name == "api/notifications" && (group.position, group.leased) == (1, 0)));
    let rows = sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT name, stream, remote_app FROM jobs.queue ORDER BY name").fetch_all(source.pool()).await?;
    assert_eq!(rows, [("api_events".to_owned(), true, Some("api".to_owned())), ("uploads".to_owned(), false, Some("media".to_owned()))]);

    api.close().await?;
    media.close().await?;
    tokio::join!(source.pool().close(), home.pool().close(), log.pool().close(), events.close());
    Ok(case.closed().await?)
}

#[tokio::test]
async fn a_queue_moves_only_once_its_former_home_holds_no_work_and_a_refusal_leaves_that_home_serving() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-queue-move").await?;
    let uploads = || json!({"queue":{"name":"uploads", "retention":"3d"}});
    let received = |by: &str| [(by.to_owned(), json!({"inbox":{"receive":{"queue":uploads()}}})), ("api".to_owned(), json!({"db":{"postgres":{}}, "uploads":uploads()}))];
    let apply = async |apps: &[(String, serde_json::Value)]| {
        let declared = ["api", "media", "archive"].map(|name| {
            let resources = apps.iter().find(|(app, _)| app == name).map_or_else(|| json!({"db":{"postgres":{}}}), |(_, resources)| resources.clone());
            (name.to_owned(), resources)
        });
        case.apply(serde_json::Value::Object(declared.into_iter().collect()), shared(ResourceKind::Postgres, &[])).await
    };
    apply(&received("media")).await?;
    let open = async |database: &str| -> Result<sqlx::PgPool, Box<dyn Error>> {
        let (held, role) = (case.stored(ServiceKind::RelationalDatabase).await?, engine_role(database, EngineRole::Mover));
        Ok(PgPoolOptions::new().max_connections(2).connect_with(options(endpoints(&held)?.server, &role, credential(&held, &role, Generated::Password)?, database)).await?)
    };
    let (source, former) = (open("api_db").await?, open("media_inbox").await?);
    let refused = async |holders: &[&str]| -> Result<(), Box<dyn Error>> {
        let outcome = apply(&received("archive")).await.map_err(|error| error.to_string());
        let serving = sqlx::query_scalar::<_, bool>("SELECT NOT retired FROM jobs.queue WHERE name = 'uploads' AND remote_app IS NULL").fetch_one(&former).await?;
        let destination = sqlx::query_scalar::<_, String>("SELECT remote_app FROM jobs.queue WHERE name = 'uploads' AND NOT retired").fetch_one(&source).await?;
        assert_eq!((serving, destination.as_str()), (true, "media"), "a refused move leaves the former home serving its sender: {outcome:?}");
        let named =
            ["api_db", "media_inbox", "archive_inbox"].into_iter().filter(|name| outcome.as_ref().is_err_and(|refusal| refusal.contains(&format!("uploads in main/{name}")))).collect::<Vec<_>>();
        assert_eq!(named, holders, "the refusal names every database still holding the queue: {outcome:?}");
        Ok(())
    };
    let forget = async || -> Result<(), Box<dyn Error>> {
        sqlx::raw_sql("UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '4 days'; SELECT jobs.delete_expired()").execute(&source).await?;
        let (origin, relayed) = sqlx::query_as::<_, (Uuid, String)>("SELECT origin, jobs.relayed_positions()::text FROM jobs.installation").fetch_one(&source).await?;
        sqlx::query("SELECT jobs.delete_receipts($1, $2::json)").bind(origin).bind(&relayed).execute(&former).await?;
        sqlx::query("SELECT jobs.receipts_pruned($1::json)").bind(&relayed).execute(&source).await?;
        Ok(())
    };

    sqlx::query("SELECT jobs.send('uploads', '{\"n\":1}')").execute(&source).await?;
    refused(&["api_db", "media_inbox"]).await?;
    assert_eq!(relay(&source, &former).await?, ["job"], "the refused move still delivers to the former home");
    refused(&["api_db", "media_inbox"]).await?;
    forget().await?;
    refused(&["media_inbox"]).await?;
    let (id, delivery) = leased(&former, "uploads", "1 min").await?;
    assert!(Schema::default().complete(&former, &id, &delivery).await?);
    sqlx::query("SELECT jobs.enqueue_scheduled('uploads', '2026-01-01T03:00:00Z', false)").execute(&former).await?;
    let (id, delivery) = leased(&former, "uploads", "1 min").await?;
    assert!(Schema::default().complete(&former, &id, &delivery).await?);
    refused(&["media_inbox"]).await?;

    apply(&[]).await?;
    apply(&received("archive")).await?;
    let home = open("archive_inbox").await?;
    sqlx::query("SELECT jobs.send('uploads', '{\"n\":2}')").execute(&source).await?;
    assert_eq!(relay(&source, &home).await?, ["job"], "a withdrawn and drained queue starts over in its new home");
    sqlx::query("INSERT INTO jobs.signal (queue, name, payload) VALUES ('uploads', 'late', '{}')").execute(&former).await?;
    apply(&received("archive")).await?;

    tokio::join!(source.close(), former.close(), home.close());
    Ok(case.closed().await?)
}
