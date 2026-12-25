use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use sqlx::{PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::schema::{QueueDefinition, Schema, StreamStorage};
use zirbana_jobs::postgres::{ConflictResolution, OutboxRelay, RelayGroup};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;

use super::delivery::{CONTENDED, ORDERS, listening, reached, send, woken};
use super::queue::{installed, local, remote};
use super::server::until;
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [VALUES] --------------------------------------------------------------------------

const MAIL: &str = "mail";
const EVENTS: &str = "events";
const BOTH: &[&str] = &[MAIL, EVENTS];
const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)";
const HANDLED: &str = "CREATE TABLE public.handled (turn bigint GENERATED ALWAYS AS IDENTITY, payload text);
CREATE FUNCTION public.handle() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN INSERT INTO public.handled (payload) VALUES (coalesce(to_jsonb(new) -> 'message', to_jsonb(new) -> 'payload') #>> '{}'); RETURN NULL; END $$;
CREATE TRIGGER handled BEFORE INSERT ON jobs.job FOR EACH ROW WHEN (new.queue = 'mail') EXECUTE FUNCTION public.handle();
CREATE TRIGGER handled BEFORE INSERT ON jobs.stream_buffer FOR EACH ROW EXECUTE FUNCTION public.handle();";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn pair(server: &Shared) -> Result<(PgPool, PgPool), Box<dyn Error>> {
    let events = |queue| QueueDefinition { stream: Some(StreamStorage::default()), ..queue };
    let source = installed(server, "source", &[local(ORDERS), remote(MAIL), events(remote(EVENTS))]).await?;
    let target = installed(server, "target", &[local(ORDERS), local(MAIL), events(local(EVENTS))]).await?;
    sqlx::raw_sql(HANDLED).execute(&target).await?;
    Ok((source, target))
}

async fn relaying(source: &PgPool, port: u16, targets: &[(&PgPool, &[&str])]) -> Result<RelayGroup<&'static str>, JobsError> {
    let (mut relays, relay) = (RelayGroup::default(), OutboxRelay::new(reached(source, port), Schema::default()));
    let routed = targets.iter().try_fold(relay, |routed, (target, queues)| routed.with_destination(reached(target, port), Schema::default(), queues.iter().copied()))?;
    relays.start("source", routed).await;
    Ok(relays)
}

async fn handled(target: &PgPool) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT payload FROM handled ORDER BY turn").fetch_all(target).await }

async fn taken_back(server: &Shared, pool: &PgPool, run: impl AsyncFnOnce() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let name = pool.connect_options().get_database().unwrap_or_default().to_owned();
    server.administered(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await?;
    server.administered(format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await?;
    server.administered(format!("CREATE DATABASE {name}_point TEMPLATE {name}")).await?;
    server.administered(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await?;
    run().await?;
    server.administered(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(server.administered(format!("ALTER DATABASE {name}_point RENAME TO {name}")).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[rstest]
#[tokio::test]
async fn a_committed_send_is_handled_once_whichever_answer_its_relay_loses(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let swept = sweep(fault, 8, async |line| {
        let (source, target) = pair(&server).await?;
        for (queue, payload) in [(MAIL, "first"), (EVENTS, "record"), (MAIL, "second")] {
            send(&source, queue, payload).await?;
        }
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), line).await?;
        let relays = relaying(&source, port, &[(&target, BOTH)]).await?;
        let ended = line.until_killed(until(&source, DELIVERED)).await.transpose()?;
        drop(relays.close().await);
        if ended.is_none() {
            let _successor = relaying(&source, server.port.get(), &[(&target, BOTH)]).await?;
            until(&source, DELIVERED).await?;
        }
        let mut arrived = handled(&target).await?;
        arrived.sort_unstable();
        assert_eq!(arrived, ["first", "record", "second"], "{line}");
        server.dropped(&source).await?;
        server.dropped(&target).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn a_destination_holds_back_its_own_messages_until_it_can_take_them() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let source = installed(&server, "source", &[remote(MAIL), remote(EVENTS)]).await?;
    let (mail, events) = (installed(&server, "mail", &[]).await?, installed(&server, "events", &[local(EVENTS)]).await?);
    let (port, refused) = (server.port.get(), events.connect_options().get_database().unwrap_or_default().to_owned());
    server.administered(format!("ALTER DATABASE {refused} ALLOW_CONNECTIONS false")).await?;
    let first = relaying(&source, port, &[(&mail, &[MAIL]), (&events, &[EVENTS])]).await?;
    send(&source, EVENTS, "refused").await?;
    let failed = first.failures().wait_for(|held| !held.is_empty()).await?.keys().map(|(_, database)| database.clone()).collect::<Vec<_>>();
    assert!(matches!(failed.as_slice(), [database] if database.ends_with(&refused)), "{failed:?} failed, where {refused} refuses connections");

    send(&source, MAIL, "before its queue").await?;
    until(&mail, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query ~ 'jobs[.]delete_receipts')").await?;
    schema.define(&mail, &local(MAIL)).await?;
    let worker = listening(&mail, port, MAIL, WorkerConfig::default()).await?;
    worker.complete(work(&worker).await?.lease.completion(Outcome::Completed)).await?;
    woken(&worker, &mail, async || send(&source, MAIL, "after it").await).await?;

    let second = relaying(&source, port, &[(&mail, &[MAIL]), (&events, &[EVENTS])]).await?;
    until(&source, CONTENDED).await?;
    assert_eq!(first.close().await.len(), 1, "a closed relay returns what its destinations last failed with");
    let mut failures = second.failures();
    drop(failures.wait_for(|held| !held.is_empty()).await?);
    server.administered(format!("ALTER DATABASE {refused} ALLOW_CONNECTIONS true")).await?;
    drop(failures.wait_for(BTreeMap::is_empty).await?);
    until(&events, "EXISTS (SELECT FROM jobs.job)").await?;
    server.dropped(&source).await?;
    server.dropped(&mail).await?;
    Ok(server.dropped(&events).await?)
}

// --- [RESTORES_AND_CONFLICTS]

#[tokio::test]
async fn a_worker_and_a_relay_ride_out_a_restore_of_their_database_which_receives_only_what_it_lost() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let ((source, target), port) = (pair(&server).await?, server.port.get());
    let elsewhere = Postgres::new(source.clone(), Schema::default()).queue(MAIL.to_owned(), WorkerConfig::default()).poll(1).await;
    assert_eq!(elsewhere.err().and_then(|refusal| refusal.code()), Some(ErrorCode::WrongQueueKind), "a worker ends with an error its database keeps giving");
    let former = relaying(&source, port, &[(&target, BOTH)]).await?;
    send(&source, MAIL, "finished").await?;
    until(&source, DELIVERED).await?;
    drop(former.close().await);
    sqlx::query("UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '2 days'").execute(&source).await?;
    until(&source, "jobs.maintain() >= '0' AND NOT EXISTS (SELECT FROM jobs.outbox)").await?;
    let _relays = relaying(&source, port, &[(&target, BOTH)]).await?;
    until(&target, "NOT EXISTS (SELECT FROM jobs.inbox)").await?;

    let worker = listening(&target, port, ORDERS, WorkerConfig::default()).await?;
    let restoring = async {
        let losing = async || {
            send(&source, MAIL, "lost").await?;
            until(&source, DELIVERED).await
        };
        taken_back(&server, &target, losing).await?;
        send(&source, MAIL, "later").await?;
        until(&target, "(SELECT count(*) = 3 FROM handled)").await?;
        send(&target, ORDERS, "order").await
    };
    let receiving = async { Ok::<_, Box<dyn Error>>(work(&worker).await?.lease.id) };
    let (received, sent) = tokio::join!(receiving, restoring);
    assert_eq!(received?, sent?, "the worker's next job in the restored database");
    assert_eq!(handled(&target).await?, ["finished", "lost", "later"]);
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

async fn mailed(connection: &mut PgConnection, payload: &str) -> Result<String, JobsError> {
    let job = NewJob::new(&payload)?.with_header("traceparent".to_owned(), unique("trace"));
    Schema::default().send(connection, MAIL, &job).await
}

#[tokio::test]
async fn a_job_run_again_after_its_database_was_restored_sends_nothing_twice() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (source, target) = pair(&server).await?;
    let _relays = relaying(&source, server.port.get(), &[(&target, BOTH)]).await?;
    send(&source, ORDERS, "order").await?;
    let ordered = async || {
        let worker = Postgres::new(source.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
        let stop = CancellationToken::new();
        let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
            let receipt = delivery.step_in_transaction("receipt", async |connection| mailed(connection, "receipt").await).await;
            let billing = delivery.complete_in_transaction(async |connection| {
                mailed(&mut *connection, "invoice").await?;
                mailed(connection, "copy").await.map(drop)
            });
            let billed = billing.await;
            stop.cancel();
            receipt.and(billed).map_or(Outcome::Failed, |()| Outcome::Completed)
        });
        run.await?;
        until(&source, format!("{DELIVERED} AND (SELECT count(*) = 3 FROM jobs.outbox)")).await
    };
    taken_back(&server, &source, ordered).await?;
    ordered().await?;
    assert_eq!(handled(&target).await?, ["receipt", "invoice", "copy"], "messages of both runs");
    let conflicts = Schema::default().conflicts(&source, MAIL, NonZero::<u16>::MAX).await?;
    assert!(conflicts.is_empty(), "a repeated send differs in its trace alone: {conflicts:?}");
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

#[tokio::test]
async fn a_message_changed_after_its_receipt_waits_for_its_resolution_and_blocks_no_other() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let _relays = relaying(&source, server.port.get(), &[(&target, BOTH)]).await?;
    send(&source, MAIL, "first").await?;
    send(&source, MAIL, "second").await?;
    until(&source, DELIVERED).await?;
    let change = r#"UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '"changed"', digest = jobs.digest(queue, id, signal, key, delay, '"changed"', headers)"#;
    sqlx::query(change).execute(&source).await?;
    send(&source, MAIL, "later").await?;
    until(&source, DELIVERED).await?;
    assert_eq!(handled(&target).await?, ["first", "second", "later"], "while two messages differ from their receipts");
    let conflicts = schema.conflicts(&source, MAIL, NonZero::<u16>::MAX).await?;
    assert_eq!(conflicts.iter().map(|held| held.payload.get()).collect::<Vec<_>>(), [r#""changed""#; 2], "the messages that wait for a resolution");
    for (held, resolution) in conflicts.iter().zip([ConflictResolution::Discard, ConflictResolution::Requeue]) {
        let resolved = [schema.resolve_conflict(&source, MAIL, held.id, resolution).await?, schema.resolve_conflict(&source, MAIL, held.id, resolution).await?];
        assert_eq!(resolved, [true, false], "{resolution:?} ends a conflict once");
        until(&source, DELIVERED).await?;
    }
    assert_eq!(handled(&target).await?, ["first", "second", "later", "changed"], "after discarding one and sending the other again");
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}
