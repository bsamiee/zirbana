use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{Either, join};
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection, PgPool};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::{Fault, Pause, Unreached, sweep, wire};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::moves::{Blocker, Home, Losses, Move, Obstacle, Progress, Review, Step};
use zirbana_jobs::postgres::schema::{History, QueueDefinition, QueueLocation, QueueStorage, Residence, Schema, StoredQueue, StreamStorage};
use zirbana_jobs::{ErrorCode, InitialPosition, JobsError, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::postgres::{created, installed, local, receiver, remote, stored, stream, trusted};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{SharedServer, replicated_server, sqlstate, unique, until};

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";
const EVENTS: &str = "events";
const HOME: &str = "home";
const FORMER: &str = "mail";

const ROWS: &str = "
SELECT 'job ' || (to_jsonb(j) - 'visible_at' - 'deadline')::text FROM jobs.job j WHERE j.queue = $1
UNION ALL SELECT 'step ' || (to_jsonb(s) - 'deadline')::text FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.queue = $1
UNION ALL SELECT 'key ' || (to_jsonb(c) - 'expires_at')::text FROM jobs.key_claim c WHERE c.queue = $1
UNION ALL SELECT 'signal ' || (to_jsonb(s) - 'sent_at' - 'expires_at')::text FROM jobs.signal s WHERE s.queue = $1
UNION ALL SELECT 'schedule ' || to_jsonb(s)::text FROM jobs.schedule s WHERE s.queue = $1
UNION ALL SELECT 'receipt ' || to_jsonb(r)::text FROM jobs.inbox r WHERE r.queue = $1
UNION ALL SELECT 'record ' || to_jsonb(r)::text FROM jobs.stream_record r WHERE r.stream = $1
UNION ALL SELECT 'group ' || to_jsonb(g)::text FROM jobs.consumer_group g WHERE g.stream = $1";

const DELAYED: &str = "
SELECT visible_at - jobs.now() BETWEEN interval '55 minutes' AND interval '1 hour' AND deadline - jobs.now() BETWEEN interval '115 minutes' AND interval '2 hours'
FROM jobs.job WHERE message #>> '{}' = 'delayed'";

const PARTITIONS: StreamStorage = StreamStorage { partition_size: const { NonZero::new(3).unwrap() }, max_bytes: None };

struct Trial {
    source: PgPool,
    target: PgPool,
    sender: PgPool,
}

impl Trial {
    fn pools(&self) -> [&PgPool; 3] { [&self.source, &self.target, &self.sender] }

    async fn filled(server: &SharedServer) -> Result<Self, Box<dyn Error>> {
        let schema = Schema::default();
        let source = installed(server, "source", &[local(ORDERS), stream(EVENTS, PARTITIONS)]).await?;
        let trial = Self { source, target: installed(server, "target", &[remote(ORDERS)]).await?, sender: installed(server, "sender", &[remote(ORDERS)]).await? };
        sqlx::query("UPDATE jobs.installation SET clock_offset = interval '1 hour'").execute(&trial.source).await?;
        let orders = Postgres::new(trial.source.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
        for (job, outcome) in
            [(NewJob::new(&"settled")?.with_retained_key("K".to_owned(), PositiveDuration::week()), Outcome::Completed), (NewJob::new(&"declined")?, Outcome::Failed { reason: None })]
        {
            schema.queue(ORDERS).typed().send(&trial.source, &job).await?;
            work(&orders).await?.complete(outcome).await?;
        }
        trial.send(&trial.source, ORDERS, "suspended").await?;
        let mut suspended = work(&orders).await?;
        suspended.step("charge", async |_| Ok::<_, JobsError>(7)).await?;
        assert!(suspended.wait("approved", PositiveDuration::week()).await.is_err(), "an approval nobody sent");
        orders.close().await?;
        let delayed = NewJob::new(&"delayed")?.with_delay(hours(1)?).with_deadline(hours(2)?);
        schema.queue(ORDERS).typed().send(&trial.source, &delayed).await?;
        schema.queue(ORDERS).signal(&trial.source, "shipped", &1).await?;
        sqlx::query("INSERT INTO jobs.schedule (queue, name, last_scheduled_at) VALUES ($1, 'nightly', now())").bind(ORDERS).execute(&trial.source).await?;

        trial.send(&trial.sender, ORDERS, "accepted").await?;
        let peer = receiver(&trial.sender, &trial.source, FORMER).await?;
        let batch = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1::json, NULL)").bind(peer).fetch_one(&trial.sender).await?;
        sqlx::query("SELECT jobs.accept_messages($1::json)").bind(batch).execute(&trial.source).await?;
        trial.send(&trial.sender, ORDERS, "waiting").await?;
        trial.send(&trial.target, ORDERS, "from the target").await?;

        for number in 0..7 {
            schema.queue(EVENTS).typed().send(&trial.source, &NewJob::new(&number)?).await?;
        }
        let reader = Postgres::new(trial.source.clone(), Schema::default()).stream(EVENTS.to_owned(), "audit".to_owned(), InitialPosition::Start, WorkerConfig::default());
        for _ in 0..4 {
            work(&reader).await?.complete(Outcome::Completed).await?;
        }
        reader.close().await?;
        Ok(trial)
    }

    async fn template(server: &SharedServer, queue: &str) -> Result<(Self, BTreeSet<String>), Box<dyn Error>> {
        let trial = Self::filled(server).await?;
        let former = rows(&trial.source, queue).await?;
        for pool in trial.pools() {
            pool.close().await;
        }
        Ok((trial, former))
    }

    async fn copied(&self, server: &SharedServer) -> Result<Self, sqlx::Error> {
        let copy = async |pool: &PgPool| {
            let copy = unique("move").replace('-', "_");
            server.administer(format!("CREATE DATABASE {copy} TEMPLATE {}", pool.connect_options().get_database().unwrap_or_default())).await?;
            Ok::<_, sqlx::Error>(server.connect(&copy))
        };
        Ok(Self { source: copy(&self.source).await?, target: copy(&self.target).await?, sender: copy(&self.sender).await? })
    }

    async fn send(&self, pool: &PgPool, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().queue(queue).typed().send(pool, &NewJob::new(&payload)?).await?) }

    async fn moving<T>(&self, port: u16, definition: &QueueDefinition<QueueStorage>, run: impl AsyncFnOnce(&mut Move<'_>) -> Result<T, JobsError>) -> Result<T, JobsError> {
        let (mut source, mut target, schema) = (connected(&self.source, port).await?, connected(&self.target, port).await?, Schema::default());
        run(&mut Move { source: Home { connection: &mut source, schema: &schema }, target: Home { connection: &mut target, schema: &schema }, former: FORMER, destination: HOME, definition }).await
    }

    async fn moved(&self, port: u16, queue: &str) -> Result<Option<Blocker>, JobsError> {
        self.moving(port, &definition(queue), async |moving| match moving.run(Duration::ZERO).await? {
            Progress::Waiting(blocker) => Ok(Some(blocker)),
            Progress::Arrived(mut arrival) => {
                if queue == ORDERS {
                    let mut sender = connected(&self.sender, port).await?;
                    arrival.redirect(Home { connection: &mut sender, schema: &Schema::default() }).await?;
                }
                arrival.open().await.map(|_| None)
            }
        })
        .await
    }

    async fn opened(&self, port: u16, within: Duration) -> Result<Option<Blocker>, JobsError> {
        self.moving(port, &definition(ORDERS), async |moving| match moving.run(within).await? {
            Progress::Waiting(blocker) => Ok(Some(blocker)),
            Progress::Arrived(arrival) => arrival.open().await.map(|_| None),
        })
        .await
    }

    async fn residences(&self, queue: &str) -> Result<[Option<Residence>; 2], JobsError> {
        let schema = Schema::default();
        let [source, target] = [schema.queue(queue).find(&self.source).await?, schema.queue(queue).find(&self.target).await?];
        Ok([source, target].map(|stored| stored.map(|stored| stored.residence)))
    }

    async fn dropped(&self, server: &SharedServer) -> Result<(), sqlx::Error> {
        for pool in self.pools() {
            server.drop_database(pool).await?;
        }
        Ok(())
    }
}

fn hours(count: u64) -> Result<PositiveDuration, &'static str> { PositiveDuration::new(Duration::from_hours(count)).ok_or("a positive duration") }

fn definition(queue: &str) -> QueueDefinition<QueueStorage> { stored(queue, (queue == EVENTS).then_some(PARTITIONS)) }

fn at_home(queue: &str) -> Residence { Residence::Stored { storage: definition(queue).location } }

fn reached(pool: &PgPool, port: u16) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()).port(port) }

async fn connected(pool: &PgPool, port: u16) -> Result<PgConnection, sqlx::Error> { reached(pool, port).connect().await }

async fn rows(pool: &PgPool, queue: &str) -> Result<BTreeSet<String>, sqlx::Error> { Ok(sqlx::query_scalar(ROWS).bind(queue).fetch_all(pool).await?.into_iter().collect()) }

async fn payloads(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT message #>> '{}' FROM jobs.job WHERE queue = $1 ORDER BY 1").bind(ORDERS).fetch_all(pool).await }

async fn assert_moved(trial: &Trial, queue: &str, former: &BTreeSet<String>, context: &str) -> Result<(), Box<dyn Error>> {
    let origin = Schema::default().identity(&trial.target).await?;
    let former_home = Residence::Remote { destination: Some(HOME.to_owned()), is_stream: queue == EVENTS, receiver: Some(origin) };
    assert_eq!(trial.residences(queue).await?, [Some(former_home), Some(at_home(queue))], "{context}");
    Schema::default().retire_partitions(&mut *trial.source.acquire().await?).await?;
    let arrived = rows(&trial.target, queue).await?;
    assert_eq!((former.difference(&arrived).collect::<Vec<_>>(), rows(&trial.source, queue).await?), (Vec::new(), BTreeSet::new()), "rows that did not arrive, and rows that stayed, {context}");
    match queue {
        ORDERS => {
            let expected = ["accepted", "declined", "delayed", "from the target", "settled", "suspended", "waiting"];
            assert_eq!(payloads(&trial.target).await?, expected, "{context}");
            assert_eq!(sqlx::query_scalar::<_, bool>(DELAYED).fetch_all(&trial.target).await?, [true], "a delay and a deadline run on by the clock of their database, {context}");
        }
        _ => {
            let reader = Postgres::new(trial.target.clone(), Schema::default()).stream(EVENTS.to_owned(), "audit".to_owned(), InitialPosition::Start, WorkerConfig::default());
            assert_eq!(work(&reader).await?.envelope().decode::<u32>()?, 4, "where the group goes on, {context}");
            reader.close().await?;
        }
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[rstest]
#[tokio::test]
async fn everything_arrives_once_whichever_reply_of_the_move_is_lost(#[values(ORDERS, EVENTS)] queue: &str) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((template, former), upstream) = (Trial::template(&server, queue).await?, format!("127.0.0.1:{}", server.port));
    let swept = sweep(Fault::LostReply, 8, async |point| {
        let trial = template.copied(&server).await?;
        let (port, proxy) = wire::postgres(upstream.clone(), point).await?;
        let cut = trial.moved(port, queue).await;
        drop(proxy);
        if cut.is_err() {
            trial.moved(server.port.get(), queue).await?;
        }
        assert_moved(&trial, queue, &former, &point.to_string()).await?;
        Ok::<_, Box<dyn Error>>(trial.dropped(&server).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(template.dropped(&server).await?)
}

#[tokio::test]
async fn giving_up_beside_a_running_move_leaves_one_home_and_every_job_once() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((template, former), upstream) = (Trial::template(&server, ORDERS).await?, format!("127.0.0.1:{}", server.port));
    let swept = Pause::before_each(8, async |pause| {
        let (trial, context) = (template.copied(&server).await?, pause.to_string());
        let (port, _proxy) = wire::postgres(upstream.clone(), &pause.point).await?;
        let mut moving = pin!(trial.moved(port, ORDERS));
        match pause.during(&mut moving).await {
            Ok(paused) => {
                let orders = definition(ORDERS);
                let mut giving_up = pin!(trial.moving(server.port.get(), &orders, async |moving| moving.give_up().await));
                let early = timeout(Duration::from_millis(300), &mut giving_up).await;
                paused.resume();
                let late = early.map_or_else(|_| Either::Left(giving_up), |given_up| Either::Right(ready(given_up)));
                let (_, given_up) = join(moving, late).await;
                let residences = trial.residences(ORDERS).await?;
                assert_ne!(residences, [ORDERS; 2].map(|queue| Some(at_home(queue))), "{given_up:?} at {context}");
                trial.moved(server.port.get(), ORDERS).await?;
            }
            Err(Unreached { output, .. }) => drop(output?),
        }
        assert_moved(&trial, ORDERS, &former, &context).await?;
        Ok::<_, Box<dyn Error>>(trial.dropped(&server).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(template.dropped(&server).await?)
}

// --- [LEASES]

#[tokio::test]
async fn a_move_waits_for_running_deliveries_and_an_expired_one_settles_nothing() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let trial = Trial::filled(&server).await?;
    trial.send(&trial.source, ORDERS, "beside it").await?;
    let lease = async || sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM jobs.lease($1, ARRAY[uuidv7()], 5, interval '1 minute', NULL)").bind(ORDERS).fetch_optional(&trial.source).await;
    let [settling, stalling] = [lease().await?.ok_or("the first job")?, lease().await?.ok_or("the second job")?];
    let waiting = async || {
        let leases = match trial.moved(server.port.get(), ORDERS).await? {
            Some(Blocker::Leases(leases)) => leases,
            Some(Blocker::Standbys(_)) | None => Vec::new(),
        };
        Ok::<_, JobsError>(leases.into_iter().map(|lease| lease.job).collect::<BTreeSet<_>>())
    };
    assert_eq!(waiting().await?, BTreeSet::from([settling.0, stalling.0]), "jobs a move waits for");
    let is_renewed = sqlx::query_scalar::<_, bool>("SELECT jobs.update_deliveries(ARRAY[$1], ARRAY[$2], ARRAY['renew'], ARRAY[interval '1 minute'], NULL) = 'applied'");
    assert!(is_renewed.bind(stalling.0).bind(stalling.1).fetch_one(&trial.source).await?, "a running delivery keeps its lease while the queue closes");
    sqlx::query("SELECT jobs.complete($1, $2)").bind(settling.0).bind(settling.1).execute(&trial.source).await?;
    assert_eq!((lease().await?, waiting().await?), (None, BTreeSet::from([stalling.0])), "new leases, and jobs the move still waits for");

    let given_up = trial.moving(server.port.get(), &definition(ORDERS), async |moving| moving.give_up().await).await?;
    assert_eq!((given_up, schema.queue(ORDERS).find(&trial.source).await?.map(|stored| stored.residence)), (true, Some(at_home(ORDERS))), "a closing queue that is given up opens again");
    assert_eq!(waiting().await?, BTreeSet::from([stalling.0]));
    sqlx::query("UPDATE jobs.job SET visible_at = jobs.now() - interval '1 second' WHERE id = $1").bind(stalling.0).execute(&trial.source).await?;
    assert_eq!(waiting().await?, BTreeSet::new(), "once the last lease expired");
    let late = sqlx::query("SELECT jobs.complete($1, $2)").bind(stalling.0).bind(stalling.1).execute(&trial.source).await;
    let settled = "SELECT finished_at IS NOT NULL, attempt FROM jobs.job WHERE id = ANY($1) ORDER BY finished_at IS NULL";
    let settled = sqlx::query_as::<_, (bool, i32)>(settled).bind(vec![settling.0, stalling.0]).fetch_all(&trial.target).await?;
    assert_eq!((sqlstate(late)?.as_deref(), settled), (Some("JB001"), vec![(true, 1), (false, 1)]), "a worker that comes back after the move, and both jobs at the new home");
    Ok(trial.dropped(&server).await?)
}

#[tokio::test]
async fn a_move_waits_out_a_lease_that_ends_within_its_time() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let trial = Trial::filled(&server).await?;
    let lease = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.lease($1, ARRAY[uuidv7()], 5, interval '2 seconds', NULL)");
    let abandoned = lease.bind(ORDERS).fetch_one(&trial.source).await?;
    assert_eq!(trial.opened(server.port.get(), Duration::from_mins(1)).await?, None, "what the move still waits for");
    let waits = sqlx::query_scalar::<_, bool>("SELECT delivery IS NULL AND finished_at IS NULL FROM jobs.job WHERE id = $1").bind(abandoned).fetch_optional(&trial.target).await?;
    assert_eq!(waits, Some(true), "the abandoned job waits for its next attempt at the new home");
    Ok(trial.dropped(&server).await?)
}

// --- [SENDERS]

#[tokio::test]
async fn a_move_and_the_relay_of_a_sender_deliver_side_by_side() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (trial, port) = (Trial::filled(&server).await?, server.port.get());
    let former = rows(&trial.source, ORDERS).await?;
    let relay = [(FORMER, &trial.source), (HOME, &trial.target)]
        .into_iter()
        .fold(OutboxRelay::new(reached(&trial.sender, port), Schema::default()), |relay, (app, home)| relay.with_destination(app.to_owned(), reached(home, port), Schema::default()));
    let relaying = relay.spawn();
    trial.moved(port, ORDERS).await?;
    assert_moved(&trial, ORDERS, &former, "beside a relay").await?;
    relaying.failures().wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    Ok(trial.dropped(&server).await?)
}

#[tokio::test]
async fn a_sender_of_another_database_keeps_its_destination_and_the_move_stays_open_without_it() -> Result<(), Box<dyn Error>> {
    const ARCHIVE: &str = "archive";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let trial = Trial::filled(&server).await?;
    let former = rows(&trial.source, ORDERS).await?;
    let elsewhere = QueueDefinition { location: QueueLocation::Remote { destination: Some(ARCHIVE.to_owned()), receiver: None, is_stream: false }, ..remote(ORDERS) };
    let stranger = installed(&server, "stranger", &[elsewhere]).await?;
    let mistaken = Trial { source: trial.source.clone(), target: trial.target.clone(), sender: stranger.clone() };
    let refused = mistaken.moved(server.port.get(), ORDERS).await;
    let [_, arrived] = trial.residences(ORDERS).await?;
    assert_matches!((refused.err().and_then(|refusal| refusal.code()), arrived), (Some(ErrorCode::WrongQueueKind), Some(Residence::Copied { .. })));
    assert_eq!(schema.queue(ORDERS).find(&stranger).await?.as_ref().and_then(StoredQueue::destination), Some(ARCHIVE));
    trial.moved(server.port.get(), ORDERS).await?;
    assert_moved(&trial, ORDERS, &former, "with its own sender").await?;
    server.drop_database(&stranger).await?;
    Ok(trial.dropped(&server).await?)
}

#[rstest]
#[case::told_by_the_former_home(false)]
#[case::where_the_former_name_leads_to_the_present_home(true)]
#[tokio::test]
async fn a_sender_that_was_away_during_the_move_follows_it_by_its_relay(#[case] is_renamed: bool) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (trial, port) = (Trial::filled(&server).await?, server.port.get());
    let former = rows(&trial.source, ORDERS).await?;
    assert_eq!(trial.opened(port, Duration::ZERO).await?, None, "what the move waits for");
    assert_eq!(payloads(&trial.target).await?, ["accepted", "declined", "delayed", "from the target", "settled", "suspended"], "before the sender is back");
    let relay = OutboxRelay::new(reached(&trial.sender, port), Schema::default()).with_destination(HOME.to_owned(), reached(&trial.target, port), Schema::default());
    let relaying = relay.with_destination(FORMER.to_owned(), reached(if is_renamed { &trial.target } else { &trial.source }, port), Schema::default()).spawn();
    until(&trial.sender, "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL)").await?;
    relaying.failures().wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    assert_moved(&trial, ORDERS, &former, "after the sender came back").await?;
    let receiver = sqlx::query_scalar::<_, Uuid>("SELECT receiver FROM jobs.queue WHERE name = $1").bind(ORDERS).fetch_one(&trial.sender).await?;
    assert_eq!(receiver, Schema::default().identity(&trial.target).await?, "whom the sender delivers to from now on");
    Ok(trial.dropped(&server).await?)
}

#[tokio::test]
async fn a_relay_follows_the_queue_while_its_program_goes_on_sending() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (trial, port) = (Trial::filled(&server).await?, server.port.get());
    let relay = OutboxRelay::new(reached(&trial.sender, port), Schema::default()).with_destination(HOME.to_owned(), reached(&trial.target, port), Schema::default());
    let relaying = relay.with_destination(FORMER.to_owned(), reached(&trial.source, port), Schema::default()).spawn();
    let sending = async {
        loop {
            if let Err(failure) = trial.send(&trial.sender, ORDERS, "meanwhile").await {
                break failure;
            }
        }
    };
    let following = async {
        assert_eq!(trial.opened(port, Duration::ZERO).await?, None, "what the move waits for");
        until(&trial.sender, format!("(SELECT destination = '{HOME}' FROM jobs.queue WHERE name = '{ORDERS}')")).await
    };
    tokio::select! {
        failure = sending => return Err(failure),
        followed = following => followed?,
    }
    drop(relaying.close().await);
    Ok(trial.dropped(&server).await?)
}

// --- [FAILURES]

#[tokio::test]
async fn a_move_goes_on_once_the_standbys_have_what_a_failover_must_not_lose() -> Result<(), Box<dyn Error>> {
    let [main, standby] = replicated_server()?;
    let (admin, follower) = (trusted(main, "postgres"), trusted(standby, "postgres"));
    let trial = Trial { source: created(main, "source", &local(ORDERS)).await?, target: created(main, "target", &remote(ORDERS)).await?, sender: created(main, "sender", &remote(ORDERS)).await? };
    trial.send(&trial.source, ORDERS, "paid").await?;
    let receiver = sqlx::query_scalar::<_, i32>("SELECT pid FROM pg_stat_wal_receiver").fetch_one(&follower).await?;
    let signal = async |signal: &str| sqlx::raw_sql(AssertSqlSafe(format!("COPY (SELECT 1) TO PROGRAM 'cat; kill -{signal} {receiver}'"))).execute(&admin).await.map(drop);

    signal("STOP").await?;
    let blocker = trial.opened(main.get(), Duration::ZERO).await?;
    assert_eq!((blocker, payloads(&trial.source).await?), (Some(Blocker::Standbys(vec!["standby".to_owned()])), vec!["paid".to_owned()]), "while the standby receives nothing");
    signal("CONT").await?;
    assert_eq!(trial.opened(main.get(), Duration::from_mins(1)).await?, None, "what the move waits for once it receives again");
    assert_eq!([payloads(&trial.source).await?, payloads(&trial.target).await?], [Vec::new(), vec!["paid".to_owned()]]);
    Ok(())
}

#[tokio::test]
async fn a_login_moves_a_queue_beside_a_standby_only_when_it_may_see_the_standby_or_can_grant_itself_that() -> Result<(), Box<dyn Error>> {
    const LOGINS: &str = "CREATE ROLE plain LOGIN IN ROLE postgres; CREATE ROLE granting LOGIN IN ROLE postgres;
        GRANT pg_read_all_stats TO granting WITH ADMIN TRUE, INHERIT FALSE, SET FALSE";
    let [main, _] = replicated_server()?;
    let trial = Trial { source: created(main, "source", &local(ORDERS)).await?, target: created(main, "target", &remote(ORDERS)).await?, sender: created(main, "sender", &remote(ORDERS)).await? };
    trial.send(&trial.source, ORDERS, "paid").await?;
    sqlx::raw_sql(LOGINS).execute(&trusted(main, "postgres")).await?;
    let entering = |role: &str| {
        let entered = |pool: &PgPool| PgPool::connect_lazy_with(reached(pool, main.get()).username(role));
        Trial { source: entered(&trial.source), target: entered(&trial.target), sender: entered(&trial.sender) }
    };
    let follows = async |login: &Trial| login.moving(main.get(), &definition(ORDERS), async |moving| moving.source.follows_standbys().await).await;
    let held = async || Ok::<_, sqlx::Error>([payloads(&trial.source).await?, payloads(&trial.target).await?]);

    let plain = entering("plain");
    assert!(!follows(&plain).await?, "the server has a standby this login may not see");
    let refused = plain.opened(main.get(), Duration::ZERO).await.err().map(|error| format!("{error:?}"));
    assert!(refused.as_ref().is_some_and(|error| error.contains("cannot see how far the standbys")), "a move by a login that may not see the standby: {refused:?}");
    assert!(plain.moving(main.get(), &definition(ORDERS), async |moving| moving.give_up().await).await?, "the queue goes back to its former home");
    assert_eq!(held().await?, [vec!["paid".to_owned()], Vec::new()]);

    let granting = entering("granting");
    assert!(follows(&granting).await?, "this login can grant itself the right");
    assert_eq!(granting.opened(main.get(), Duration::from_mins(1)).await?, None, "what the move waits for");
    assert_eq!(held().await?, [Vec::new(), vec!["paid".to_owned()]]);
    Ok(())
}

#[tokio::test]
async fn a_former_home_that_lost_the_release_in_a_failover_gives_up_its_copy() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (trial, port) = (Trial::filled(&server).await?, server.port.get());
    let former = rows(&trial.source, ORDERS).await?;
    assert_eq!(trial.moved(port, ORDERS).await?, None, "what the move waits for");
    sqlx::query("UPDATE jobs.queue SET moving = receiver WHERE name = $1").bind(ORDERS).execute(&trial.source).await?;
    trial.send(&trial.source, ORDERS, "sent to the frozen home").await?;
    let given_up = trial.moving(port, &definition(ORDERS), async |moving| moving.give_up().await).await;
    assert_matches!(given_up, Err(JobsError::MoveRefused { obstacle: Obstacle::Arrived, .. }));
    assert_eq!(trial.moved(port, ORDERS).await?, None, "what the move waits for");
    let arrived = payloads(&trial.target).await?;
    assert_eq!((former.difference(&rows(&trial.target, ORDERS).await?).count(), arrived.len(), arrived.contains(&"sent to the frozen home".to_owned())), (0, 8, true), "{arrived:?}");
    assert_eq!(rows(&trial.source, ORDERS).await?, BTreeSet::new(), "what is left at the former home");
    Ok(trial.dropped(&server).await?)
}

#[tokio::test]
async fn either_database_ends_a_move_alone_once_the_other_one_is_lost() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let (trial, port) = (Trial::filled(&server).await?, server.port.get());
    let lease = "SELECT id, delivery FROM jobs.lease($1, ARRAY[uuidv7()], 5, interval '1 minute', NULL)";
    let (id, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>(lease).bind(ORDERS).fetch_one(&trial.source).await?;
    assert_matches!(trial.moved(port, ORDERS).await?, Some(Blocker::Leases(_)));
    let progress = schema.relay_progress(&mut *trial.target.acquire().await?, None).await?.ok_or("a job schema")?;
    let receivers = progress.outgoing.values().filter_map(|sent| sent.receiver).collect::<Vec<_>>();
    assert_eq!(receivers, [schema.identity(&trial.source).await?], "to whom a reserved target sent what it still holds");
    let ended = [schema.queue(ORDERS).forget_move(&trial.source).await?, schema.queue(ORDERS).forget_move(&trial.target).await?, schema.queue(ORDERS).forget_move(&trial.target).await?];
    let [source, target] = trial.residences(ORDERS).await?;
    assert_eq!((ended, source), ([true, true, false], Some(at_home(ORDERS))), "the source of a move whose target is lost");
    assert_matches!(target, Some(Residence::Remote { destination: Some(destination), .. }) if destination == FORMER);

    sqlx::query("SELECT jobs.complete($1, $2)").bind(id).bind(delivery).execute(&trial.source).await?;
    trial.moving(port, &definition(ORDERS), async |moving| moving.run(Duration::ZERO).await.map(drop)).await?;
    let is_leased = async || Ok::<_, sqlx::Error>(sqlx::query(lease).bind(ORDERS).fetch_optional(&trial.target).await?.is_some());
    assert_eq!([is_leased().await?, schema.queue(ORDERS).forget_move(&trial.target).await?, is_leased().await?], [false, true, true], "leases at the target before and after its source is given up");
    Ok(trial.dropped(&server).await?)
}

// --- [REVIEW]

#[tokio::test]
async fn a_review_names_what_a_shorter_retention_deletes_and_what_stands_in_the_way() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (trial, schema) = (Trial::filled(&server).await?, Schema::default());
    sqlx::query("UPDATE jobs.job SET finished_at = finished_at - interval '2 days' WHERE outcome = 'done' AND queue = $1").bind(ORDERS).execute(&trial.source).await?;
    let QueueDefinition { location, .. } = definition(ORDERS);
    let shorter = QueueDefinition { location: QueueStorage { retention: hours(24)?, ..location }, ..definition(ORDERS) };
    let review = async |definition: &QueueDefinition<QueueStorage>| trial.moving(server.port.get(), definition, async |moving| moving.review().await).await;
    let Review { next, preview } = review(&shorter).await?;
    assert_eq!((next, preview.map(|preview| preview.losses)), (Ok(Step::Reserve), Some(Losses { finished: 1, ..Losses::default() })));
    assert_eq!(review(&definition(ORDERS)).await?.preview.map(|preview| preview.losses), Some(Losses::default()), "with the retention it has");

    let mut forking = trial.target.begin().await?;
    schema.fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    assert_eq!(review(&definition(ORDERS)).await?.next, Err(Obstacle::SchedulesOff), "a target that runs no schedules");
    let refused = trial.moved(server.port.get(), ORDERS).await;
    assert!(matches!(refused, Err(JobsError::MoveRefused { obstacle: Obstacle::SchedulesOff, .. })), "{refused:?}");
    Ok(trial.dropped(&server).await?)
}

// --- [RETURN]

#[tokio::test]
async fn a_stream_comes_back_to_a_database_that_still_has_its_former_records() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let trial = Trial::filled(&server).await?;
    let former = rows(&trial.source, EVENTS).await?;
    trial.moved(server.port.get(), EVENTS).await?;
    let back = Trial { source: trial.target.clone(), target: trial.source.clone(), sender: trial.sender.clone() };
    back.moved(server.port.get(), EVENTS).await?;
    assert_moved(&back, EVENTS, &former, "on the way back").await?;
    Ok(trial.dropped(&server).await?)
}
