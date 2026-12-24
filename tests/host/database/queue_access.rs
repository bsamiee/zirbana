use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::record::Instance;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};

use super::server::{options, sqlstate};
use super::worker::{leased, relay};
use crate::support::services::{LocalServices, credential, endpoints, shared};

// --- [FIXTURES] ------------------------------------------------------------------------

fn pool(held: &Instance, database: &str, role: &str) -> io::Result<PgPool> {
    let login = options(endpoints(held)?.server, role, credential(held, role, Generated::Password)?, database);
    Ok(PgPoolOptions::new().max_connections(1).connect_lazy_with(login))
}

fn mover(held: &Instance, database: &str) -> io::Result<PgPool> { pool(held, database, &engine_role(database, EngineRole::Mover)) }

async fn send(writer: &PgPool, queue: &str) -> Result<String, sqlx::Error> { sqlx::query_scalar("SELECT jobs.send($1, '{}')::text").bind(queue).fetch_one(writer).await }

async fn complete(writer: &PgPool, (id, delivery): &(String, String)) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT jobs.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).fetch_one(writer).await
}

async fn send_and_lease(writer: &PgPool, queue: &str) -> Result<[String; 2], sqlx::Error> {
    let lease = sqlx::query("SELECT FROM jobs.lease($1, 5, 1, '10 min', NULL)").bind(queue).execute(writer).await;
    Ok([sqlstate(send(writer, queue).await)?, sqlstate(lease)?].map(|refusal| refusal.unwrap_or_else(|| "00000".to_owned())))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_withdrawn_receiver_finishes_a_job_still_waiting_at_its_source_then_loses_access() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-late-receiver").await?;
    let database = json!({"postgres":{}});
    let queue = |name: &str| json!({"queue":{"name":name,"retention":"3d"}});
    let receive = |name, key| json!({"receive":{"queue":{"name":name,"retention":"3d"}, "database":key}});
    let mut sender = BTreeMap::from([("db", database.clone()), ("alerts", queue("alerts"))]);
    let mut receiver = BTreeMap::from([("db", database.clone()), ("log", database), ("alerts", receive("alerts", "log"))]);
    let withdrawn = json!({"api":sender, "media":receiver});
    sender.insert("uploads", queue("uploads"));
    receiver.insert("inbox", receive("uploads", "db"));
    let serving = json!({"api":sender, "media":receiver});
    let apply = |apps| case.apply(apps, shared(ResourceKind::Postgres, &[]));
    apply(serving).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let app = |name| pool(&held, name, name);
    let (api, media, log, outbox) = (app("api_db")?, app("media_db")?, app("media_log")?, mover(&held, "api_db")?);
    let upload = send(&api, "uploads").await?;

    for deployment in ["withdrawal", "repeated withdrawal"] {
        apply(withdrawn.clone()).await?;
        let access = [send_and_lease(&api, "uploads").await?, send_and_lease(&media, "uploads").await?];
        assert_eq!(access, [["JB006", "42501"], ["JB006", "00000"]], "api_db and media_db on uploads after {deployment}, with {upload} at api_db");
    }
    let alert = send(&api, "alerts").await?;
    assert_eq!(relay(&outbox, &mover(&held, "media_db")?).await?, ["accepted"], "api_db forwards {upload} to the retired queue");
    let delivery = leased(&media, "uploads", "10 min").await?;
    assert_eq!(delivery.0, upload, "media_db leases the late upload");
    apply(withdrawn.clone()).await?;
    assert!(complete(&media, &delivery).await?, "the lease alone keeps access to {upload}");

    apply(withdrawn).await?;
    assert_eq!(send_and_lease(&media, "uploads").await?, ["42501"; 2], "media_db after its last upload, with {alert} pending for media_log");
    assert_eq!(relay(&outbox, &mover(&held, "media_log")?).await?, ["accepted"], "api_db forwards {alert} to media_log");
    let notification = leased(&log, "alerts", "10 min").await?;
    assert_eq!(notification.0, alert, "media_log leases the alert sent after the withdrawal");
    assert!(complete(&log, &notification).await?, "media_log completes {alert}");
    Ok(case.closed().await?)
}

#[tokio::test]
async fn a_publisher_finishes_its_retired_queue_and_its_events_keep_arriving() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-queue-access").await?;
    let mut requests = BTreeMap::from([("db", json!({"postgres":{}})), ("events", json!({"stream":{"retention":"5d"}}))]);
    let retired = json!({"media":requests});
    requests.insert("jobs", json!({"queue":{"retention":"3d"}}));
    let serving = json!({"media":requests});
    let retire = || case.apply(retired.clone(), shared(ResourceKind::Postgres, &[]));
    case.apply(serving, shared(ResourceKind::Postgres, &[])).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let (media, outbox, stream) = (pool(&held, "media_db", "media_db")?, mover(&held, "media_db")?, mover(&held, "media_events")?);
    let first = send(&media, "media_jobs").await?;
    let running = leased(&media, "media_jobs", "10 min").await?;
    let second = send(&media, "media_jobs").await?;

    retire().await?;
    assert_eq!(sqlstate(send(&media, "media_jobs").await)?.as_deref(), Some("JB006"), "retirement stops new jobs");
    let draining = send(&media, "media_events").await?;
    assert!(complete(&media, &running).await?, "finish {first} leased before retirement");

    retire().await?;
    let queued = leased(&media, "media_jobs", "10 min").await?;
    assert_eq!(queued.0, second, "a queued job alone keeps access");
    assert!(complete(&media, &queued).await?, "finish {second}");

    retire().await?;
    assert_eq!(send_and_lease(&media, "media_jobs").await?, ["42501"; 2], "media_db after its last job");
    let drained = send(&media, "media_events").await?;
    assert_eq!(relay(&outbox, &stream).await?, ["accepted", "accepted"], "media_db forwards {draining} and {drained}");
    let events = sqlx::query_scalar::<_, String>("SELECT id::text FROM jobs.stream_buffer WHERE stream = 'media_events'").fetch_all(&stream).await?;
    assert_eq!(BTreeSet::from_iter(events), BTreeSet::from([draining, drained]), "media_events holds the events sent while draining and afterwards");
    let jobs = sqlx::query_as::<_, (String, String)>("SELECT id::text, coalesce(outcome::text, 'waiting') FROM jobs.job").fetch_all(&outbox).await?;
    assert_eq!(BTreeMap::from_iter(jobs), BTreeMap::from([first, second].map(|id| (id, "done".to_owned()))), "media_db retains both completed jobs");
    Ok(case.closed().await?)
}
