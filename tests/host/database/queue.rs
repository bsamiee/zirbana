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
use zirbana::host::SYSTEM;
use zirbana::service::ServiceKind;
use zirbana_deployment::services::postgres::DatabaseRequest;
use zirbana_deployment::services::queues::{QueueRequest, queue_definitions, roles};
use zirbana_deployment::shares::{self, DatabasePlan, SharePlan, ShareRequests};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{OutboxRelay, RelayOutcome};
use zirbana_jobs::{InitialPosition, Outcome, Poll, Postgres, WorkerEvent};
use zirbana_placement::catalog::postgres::{EngineRole, engine_role};
use zirbana_placement::connection::Bindings;
use zirbana_placement::resources::resolved;
use zirbana_placement::services::{ShareKind, spelled};
use zirbana_postgres::connection::maintenance_options;
use zirbana_state::record::CredentialKind;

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
    let resources = resolved(&zirbana::project::Project::from_json(document.to_string().as_bytes())?.into_document(), SYSTEM).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let transfers = Bindings::new(&resources.instances).transfer_counts();
    let databases = resources
        .instances
        .iter()
        .flat_map(|instance| &instance.shares)
        .filter_map(|share| match &share.kind {
            ShareKind::Database { queues, streams, .. } => {
                let (rows, replicas) = queue_definitions(queues, streams);
                Some((&share.owner, spelled(&share.owner, ServiceKind::RelationalDatabase), rows, replicas))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let asks = databases.iter().flat_map(|(_, name, rows, _)| [name.clone(), engine_role(name, EngineRole::Reader)].into_iter().chain(roles(name, rows))).map(|role| (role, CredentialKind::Login));
    let case = begun("host-queue", [], asks.collect()).await?;
    let address = case.address()?;
    let wanted = databases
        .iter()
        .map(|(owner, spelling, definitions, producers)| {
            let queues = QueueRequest { definitions, relay_targets: transfers.get(owner).copied().unwrap_or_default(), producers };
            DatabaseRequest { queues, ..DatabaseRequest::new(owner, spelling, const { &BTreeSet::new() }, const { &BTreeMap::new() }, None, 1) }
        })
        .collect::<Vec<_>>();
    let plan = async |wanted| {
        shares::plan(ShareRequests::Postgres(wanted), &case.docker, &case.project, &case.instance, &case.held, NonZero::<usize>::MIN).await.map_err(|errors| io::Error::other(format!("{errors:?}")))
    };
    let first = plan(wanted.clone()).await?;
    let created = shares::apply(&case.docker, &case.project, &case.instance, &case.held, &first).await.map_err(|errors| io::Error::other(format!("{errors:?}")))?;
    assert_eq!(created, ["api_db", "api_events", "media_inbox"].map(str::to_owned).into());
    assert_eq!(plan(wanted).await?, SharePlan::Databases(DatabasePlan::default()));

    let open = async |role, database| -> Result<sqlx::PgConnection, Box<dyn Error>> { Ok(login(address.server, role, case.credential(role)?, database).await?) };
    let work = async |database| -> Result<(OutboxRelay, Postgres), Box<dyn Error>> {
        let role = engine_role(database, EngineRole::Mover);
        let password = case.credential(&role)?;
        let pool = PgPoolOptions::new().max_connections(2).connect_with(options(address.server, &role, password, database)).await?;
        Ok((OutboxRelay::new(maintenance_options(address.server, &role, password, database)?, Schema::default()), Postgres::new(pool, Schema::default())))
    };
    let ((source_relay, source), (destination_relay, home), (stream_relay, log)) = (work("api_db").await?, work("media_inbox").await?, work("api_events").await?);
    let mut api = open("api_db", "api_db").await?;
    let mut observer = open("api_db", "api_db").await?;
    sqlx::query("CREATE TABLE upload (id int PRIMARY KEY)").execute(&mut api).await?;
    let mut together = api.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (17)").execute(&mut *together).await?;
    let committed = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":17}'::json, 'receipt-17')").fetch_one(&mut *together).await?;
    let event = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('api_events', '{\"kind\":\"uploaded\",\"id\":17}'::json)").fetch_one(&mut *together).await?;
    let uploads = "SELECT id FROM upload ORDER BY id";
    assert!(sqlx::query_scalar::<_, i32>(uploads).fetch_all(&mut observer).await?.is_empty());
    assert_eq!((source.relay_batch(home.pool()).await?, source.relay_batch(log.pool()).await?), (Vec::new(), Vec::new()));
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
    let homes = [destination_relay, stream_relay.clone()];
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
    let (completion, served, appended) = timeout(Duration::from_secs(35), async { tokio::join!(monitor, serve(), append()) }).await?;
    served?;
    appended?;
    completion??;
    assert_eq!(sqlx::query("UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL WHERE id = $1").bind(committed).execute(source.pool()).await?.rows_affected(), 1);
    assert_eq!(source.relay_batch(home.pool()).await?, [RelayOutcome::Duplicate]);

    let mut media = open("media_inbox", "media_inbox").await?;
    let messages = sqlx::query_as::<_, (Uuid, i32)>("SELECT id, (message->>'id')::int FROM jobs.lease('uploads', 5, 5, '30 seconds', NULL)").fetch_all(&mut media).await?;
    assert_eq!(messages, [(admitted, 31), (committed, 17)]);
    let senders = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM jobs.queue WHERE name = 'uploads'").fetch_one(&mut media).await?;
    assert_eq!(senders, ["notify_uploads"]);
    let events = PgPoolOptions::new().max_connections(1).connect_with(options(address.server, "api_events", case.credential("api_events")?, "api_events")).await?;
    let reader = Postgres::new(events.clone(), Schema::default()).stream("api_events".to_owned(), "api/notifications".to_owned(), InitialPosition::Start, Default::default());
    let WorkerEvent::Work(entry) = timeout(Duration::from_secs(5), reader.poll(Poll { slots: 1 })).await?? else {
        return Err(io::Error::other("the event stream supplied no entry").into());
    };
    assert_eq!((entry.lease.id.parse::<Uuid>()?, entry.position, entry.decode::<serde_json::Value>()?), (event, Some(0), json!({"kind":"uploaded","id":17})));
    reader.complete(entry.lease.completion(Outcome::Completed)).await?;
    reader.shutdown(Default::default());
    assert!(matches!(timeout(Duration::from_secs(5), reader.poll(Poll { slots: 0 })).await??, WorkerEvent::Shutdown));
    let cursor = sqlx::query_as::<_, (i64, bool)>("SELECT position, token IS NULL FROM jobs.consumer_group WHERE stream = 'api_events' AND name = 'api/notifications'").fetch_one(log.pool()).await?;
    assert_eq!(cursor, (1, true));
    let rows = sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT name, stream, remote_app FROM jobs.queue ORDER BY name").fetch_all(&mut api).await?;
    assert_eq!(rows, [("api_events".to_owned(), true, Some("api".to_owned())), ("uploads".to_owned(), false, Some("media".to_owned()))]);

    api.close().await?;
    media.close().await?;
    tokio::join!(source.pool().close(), home.pool().close(), log.pool().close(), events.close());
    Ok(case.cleanup.closed().await?)
}
