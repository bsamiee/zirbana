use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::process::Stdio;

use futures::future::join_all;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, PgPool};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;
use zirbana_jobs::bindings::{ServeError, serve};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{Delivery, JobsError, NewJob, Outcome, PositiveDuration, Postgres, RetryPolicy, WorkerConfig};
use zirbana_jobs_tests::work;

use super::queue::{installed, local, remote};
use super::server::{sqlstate, until};
use crate::support::ENGINE;
use crate::support::shared::{self, Shared};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Contract {
    opening: Opening,
    outcomes: BTreeMap<String, Value>,
    served: Vec<Row>,
}

#[derive(Deserialize)]
struct Opening {
    slots: u16,
    worker: Map<String, Value>,
}

#[derive(Deserialize)]
struct Row {
    name: String,
    #[serde(default)]
    worker: Map<String, Value>,
    turns: Vec<Turn>,
    jobs: Vec<(String, i32)>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Value>,
    worker: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Asked,
    Stopped,
    Disconnected,
}

#[derive(Debug, Clone, Copy)]
enum Leaving {
    Closing,
    Garbled,
    Mistaken,
    Oversized,
}

#[derive(Serialize, Deserialize)]
struct Parcel {
    #[serde(rename = "parcel")]
    name: String,
    route: VecDeque<String>,
    cargo: Box<RawValue>,
}

#[derive(Serialize)]
struct Archived<'parcel> {
    parcel: &'parcel str,
    attempt: NonZero<u32>,
    cargo: &'parcel RawValue,
}

struct Client<Answers, Requests> {
    answers: Lines<BufReader<Answers>>,
    requests: Option<Requests>,
}

impl<Answers: AsyncRead + Unpin, Requests: AsyncWrite + Unpin> Client<Answers, Requests> {
    fn new(answers: Answers, requests: Requests) -> Self { Self { answers: BufReader::new(answers).lines(), requests: Some(requests) } }

    async fn say(&mut self, line: &str) {
        if let Some(requests) = &mut self.requests {
            drop(requests.write_all(format!("{line}\n").as_bytes()).await);
        }
    }

    async fn next(&mut self) -> Result<Option<Value>, Box<dyn Error>> { Ok(self.answers.next_line().await?.map(|line| Value::deserialize(&mut serde_json::Deserializer::from_str(&line))).transpose()?) }

    async fn work(&mut self) -> Result<Value, Box<dyn Error>> {
        let line = self.next().await?;
        Ok(line.as_ref().and_then(|event| event.get("work")).cloned().ok_or_else(|| format!("{line:?} in place of work"))?)
    }

    async fn rest(&mut self) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut lines = Vec::new();
        while let Some(line) = self.next().await? {
            lines.push(line);
        }
        Ok(lines)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const QUEUE: &str = "uploads";
const COURIERS: [&str; 3] = ["python", "rust", "typescript"];
const CARGO: &str = r#"{"order_id":[9007199254740993,18446744073709551617],"ratio":0.1,"note":"one\u2028two 𐍈","quoted":"{\"order\":17}","lines":[null,true,"null",{},[]]}"#;

fn url(pool: &PgPool) -> String {
    let mut url = pool.connect_options().to_url_lossy();
    url.set_query(None);
    url.into()
}

fn options(pool: &PgPool, slots: u16, worker: impl Into<Value>) -> String { json!({ "source": { "url": url(pool), "name": QUEUE }, "slots": slots, "worker": worker.into() }).to_string() }

fn completed(held: &Value) -> String { json!({ "complete": { "id": held.get("id"), "delivery": held.get("delivery"), "outcome": "completed" } }).to_string() }

async fn sent(pool: &PgPool, payload: &impl Serialize) -> Result<String, Box<dyn Error>> { Ok(Schema::default().send(pool, QUEUE, &NewJob::new(payload)?).await?) }

async fn states(pool: &PgPool) -> Result<Vec<(String, i32)>, sqlx::Error> {
    sqlx::query_as("SELECT coalesce(outcome::text, 'waiting'), attempt FROM jobs.job ORDER BY enqueued_at").fetch_all(pool).await
}

async fn served<T>(
    options: String,
    stopped: impl Future<Output = ()>,
    run: impl AsyncFnOnce(Client<DuplexStream, DuplexStream>) -> Result<T, Box<dyn Error>>,
) -> Result<(T, Result<(), ServeError>), Box<dyn Error>> {
    let ((requests, input), (output, answers)) = (duplex(1 << 16), duplex(1 << 16));
    let mut client = Client::new(answers, requests);
    client.say(&options).await;
    let (ran, ended) = tokio::join!(run(client), serve(input, output, stopped));
    Ok((ran?, ended))
}

async fn started(options: &str) -> Result<(Child, Client<ChildStdout, ChildStdin>), Box<dyn Error>> {
    let mut child = Command::new(ENGINE).args(["internal", "work"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let (answers, requests) = child.stdout.take().zip(child.stdin.take()).ok_or("the worker has no pipes")?;
    let mut client = Client::new(answers, requests);
    client.say(options).await;
    Ok((child, client))
}

fn terminate(child: &Child) -> io::Result<()> {
    let process = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("the process ended before its SIGTERM"))?;
    Ok(kill_process(process, Signal::TERM)?)
}

// --- [CONTRACT]

fn known(names: &BTreeMap<String, String>, line: &Value) -> Result<Value, serde_json::Error> {
    Value::deserialize(&mut serde_json::Deserializer::from_str(&names.iter().fold(line.to_string(), |text, (name, held)| text.replace(&format!("{name:?}"), &format!("{held:?}")))))
}

async fn replayed(server: &Shared, contract: &Contract, row: &Row) -> Result<(), Box<dyn Error>> {
    const TAKEN: &str = "UPDATE jobs.job SET delivery = uuidv7(), visible_at = jobs.now() + interval '1 hour'";
    const FREED: &str = "WITH freed AS (UPDATE jobs.job SET visible_at = jobs.now() RETURNING queue) SELECT jobs.notify_workers(queue) FROM freed";
    let (pool, name) = (installed(server, "contract", &[local(QUEUE)]).await?, &row.name);
    let mut worker = contract.opening.worker.clone();
    worker.extend(row.worker.clone());
    let exchange = served(options(&pool, contract.opening.slots, worker), pending(), async |mut client| {
        let mut names = BTreeMap::<String, String>::new();
        for turn in &row.turns {
            for expected in &turn.engine {
                let is_taken = expected.pointer("/cancel/reason") == Some(&json!("lost"));
                if is_taken {
                    sqlx::query(TAKEN).execute(&pool).await?;
                }
                if let Some((Value::String(id), payload)) = expected.pointer("/work/id").zip(expected.pointer("/work/payload"))
                    && !names.contains_key(id)
                {
                    names.insert(id.clone(), sent(&pool, payload).await?);
                }
                let line = client.next().await?.ok_or_else(|| format!("the engine ended before {expected} in: {name}"))?;
                for field in ["/work/delivery", "/work/enqueued"] {
                    if let Some((Value::String(label), Value::String(held))) = expected.pointer(field).zip(line.pointer(field)) {
                        names.entry(label.clone()).or_insert_with(|| held.clone());
                    }
                }
                assert_eq!(line, known(&names, expected)?, "the engine's line in: {name}");
                if is_taken {
                    sqlx::query(FREED).execute(&pool).await?;
                }
            }
            for answer in &turn.worker {
                let line = match answer.get("outcome").and_then(Value::as_str) {
                    Some(word) => {
                        let outcome = contract.outcomes.get(word).ok_or_else(|| format!("no outcome {word} in the contract"))?;
                        json!({ "complete": { "id": answer.get("id"), "delivery": answer.get("delivery"), "outcome": outcome } })
                    }
                    None => answer.clone(),
                };
                client.say(&known(&names, &line)?.to_string()).await;
            }
        }
        assert_eq!(names.values().collect::<BTreeSet<_>>().len(), names.len(), "each job and attempt has an identity of its own in: {name}");
        client.rest().await
    });
    let (rest, ended) = Box::pin(exchange).await?;
    ended.map_err(|failure| format!("{failure:?} in: {name}"))?;
    assert_eq!((rest, states(&pool).await?), (Vec::new(), row.jobs.clone()), "lines left over and jobs after: {name}");
    Ok(server.dropped(&pool).await?)
}

// --- [COURIERS]

async fn carry(delivery: &Delivery<'_>) -> Result<Outcome, JobsError> {
    let (schema, attempt) = (Schema::default(), delivery.envelope().lease.attempt);
    let Parcel { name, mut route, cargo } = delivery.envelope().decode()?;
    let stamping = delivery.step_in_transaction("stamp", async |connection| {
        Ok::<String, JobsError>(sqlx::query_scalar("INSERT INTO stamp (parcel) VALUES ($1) RETURNING parcel").bind(&name).fetch_one(connection).await?)
    });
    let stamped = stamping.await?;
    if delivery.wait("cleared", PositiveDuration::week()).await?.is_none() || attempt == NonZero::<u32>::MIN {
        return Ok(Outcome::Retry { delay: None });
    }
    let next = route.pop_front();
    let archiving = delivery.complete_in_transaction(async |connection| {
        let hour = PositiveDuration::new(Duration::from_hours(1)).unwrap_or(PositiveDuration::MAX);
        let archived = NewJob::new(&Archived { parcel: &stamped, attempt, cargo: &cargo })?;
        let archived = archived.with_key(delivery.idempotency_key("archive").to_string()).with_delay(hour).with_header("stop".to_owned(), "rust".to_owned());
        for _ in 0..2 {
            let receipt = schema.send(&mut *connection, "archive", &archived).await?;
            sqlx::query("INSERT INTO receipt (job) VALUES ($1::uuid)").bind(receipt).execute(&mut *connection).await?;
        }
        if let Some(stop) = next {
            schema.send(&mut *connection, &stop, &NewJob::new(&Parcel { name, route, cargo })?).await?;
        }
        Ok::<_, JobsError>(())
    });
    archiving.await?;
    Ok(Outcome::Completed)
}

fn courier(program: &str, script: &str, url: &str) -> io::Result<Child> {
    let couriers = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/couriers/");
    let sdk = concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python");
    Command::new(program).arg(format!("{couriers}{script}")).args([ENGINE, url, url]).env("PYTHONPATH", sdk).stdin(Stdio::null()).kill_on_drop(true).spawn()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[tokio::test]
async fn the_engine_writes_the_lines_that_the_languages_are_held_to() -> Result<(), Box<dyn Error>> {
    let contract = Contract::deserialize(&mut serde_json::Deserializer::from_str(include_str!("../../sdks/jobs.json")))?;
    let server = shared::postgres().await?;
    join_all(contract.served.iter().map(|row| replayed(&server, &contract, row))).await.into_iter().collect()
}

#[tokio::test]
async fn workers_of_three_languages_hand_each_parcel_on_once_and_unchanged() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "couriers", &["archive", "python", "rust", "typescript"].map(local)).await?;
    sqlx::raw_sql("CREATE TABLE stamp (parcel text); CREATE TABLE receipt (job uuid)").execute(&pool).await?;
    for (turn, parcel) in COURIERS.into_iter().enumerate() {
        let mut route = VecDeque::from(COURIERS.map(str::to_owned));
        route.rotate_left(turn);
        let first = route.pop_front().unwrap_or_default();
        schema.send(&pool, &first, &NewJob::new(&Parcel { name: parcel.to_owned(), route, cargo: RawValue::from_string(CARGO.to_owned())? })?).await?;
    }

    let address = url(&pool);
    let mut programs = [courier(concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), "courier.py", &address)?, courier("node", "courier.ts", &address)?];
    let moment = PositiveDuration::new(Duration::from_millis(1)).unwrap_or(PositiveDuration::MAX);
    let config = WorkerConfig { retry: RetryPolicy { initial: moment, ..RetryPolicy::default() }, ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).with_notifications(PgConnectOptions::clone(&pool.connect_options())).queue("rust".to_owned(), config);
    let stop = CancellationToken::new();
    let working = worker.run(const { NonZero::new(2).unwrap() }, stop.cancelled(), async |delivery| carry(delivery).await.unwrap_or(Outcome::Failed));
    let watching = async {
        let _stopping = stop.drop_guard_ref();
        until(&pool, "EXISTS (SELECT FROM jobs.workflow_step WHERE kind = 'wait' AND result IS NULL)").await?;
        schema.signal(&pool, "rust", "cleared", &true).await?;
        until(&pool, "(SELECT count(*) = 9 FROM jobs.job WHERE queue = 'archive') OR EXISTS (SELECT FROM jobs.job WHERE outcome <> 'done')").await?;
        for program in &mut programs {
            terminate(program)?;
            program.wait().await?.exit_ok()?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let (ran, watched) = tokio::join!(working, watching);
    watched?;
    ran?;

    let carried = sqlx::query_as::<_, (String, i64, bool)>(
        "SELECT queue, count(*), bool_and(outcome IS NOT DISTINCT FROM 'done' AND attempt > 1) FROM jobs.job WHERE queue <> 'archive' GROUP BY queue ORDER BY queue",
    );
    assert_eq!(carried.fetch_all(&pool).await?, COURIERS.map(|name| (name.to_owned(), 3, true)), "jobs of each courier, each done in a later attempt than its first");
    let archived = sqlx::query_as::<_, (String, String, bool, i64)>(
        "SELECT message->>'parcel', headers->>'stop', (message->'cargo')::jsonb = $1::jsonb AND (message->>'attempt')::int > 1 AND visible_at > enqueued_at + interval '59 minutes',
                (SELECT count(*) FROM receipt r WHERE r.job = j.id)
         FROM jobs.job j WHERE queue = 'archive' ORDER BY 1, 2",
    );
    let expected = COURIERS.into_iter().flat_map(|parcel| COURIERS.map(|name| (parcel.to_owned(), name.to_owned(), true, 2))).collect::<Vec<_>>();
    assert_eq!(archived.bind(CARGO).fetch_all(&pool).await?, expected, "each parcel at each stop, whether it is as sent, and the receipts of its two sends");
    let stamps = sqlx::query_scalar::<_, String>("SELECT parcel FROM stamp ORDER BY parcel").fetch_all(&pool).await?;
    assert_eq!(stamps, COURIERS, "a step runs once, whatever its job waits for and however often it is tried");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_send_the_queue_cannot_keep_is_refused_where_it_is_sent() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "refused", &[local(QUEUE), remote("transcoded")]).await?;
    let huge = format!("1{}", "0".repeat(140_000));
    for queue in [QUEUE, "transcoded"] {
        for (message, delay, code) in [(r#""a\u0000b""#, None, "22P05"), (r#""\ud800""#, None, "22P02"), (huge.as_str(), None, "22003"), ("1", Some("-1 second"), "JB003")] {
            let sending = sqlx::query("SELECT jobs.send($1, $2::json, NULL, $3::interval)").bind(queue).bind(message).bind(delay).execute(&pool);
            assert_eq!(sqlstate(sending.await)?.as_deref(), Some(code), "{message:.20} to {queue} after {delay:?}");
        }
    }
    let kept = sqlx::query_scalar::<_, i64>("SELECT (SELECT count(*) FROM jobs.job) + (SELECT count(*) FROM jobs.outbox)").fetch_one(&pool).await?;
    assert_eq!(kept, 0, "refused sends that were kept");
    Ok(server.dropped(&pool).await?)
}

// --- [ENDINGS]

#[rstest]
#[tokio::test]
async fn an_ending_worker_waits_for_its_settlement_and_names_one_the_database_never_confirmed(
    #[values(Ending::Asked, Ending::Stopped, Ending::Disconnected)] ending: Ending,
    #[values(true, false)] is_confirmed: bool,
) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (pool, stop) = (installed(&server, "ending", &[local(QUEUE)]).await?, CancellationToken::new());
    sent(&pool, &1).await?;
    let grace = if is_confirmed { "1m" } else { "1s" };
    let exchange = served(options(&pool, 1, json!({ "lease": "2s", "grace_period": grace })), stop.cancelled(), async |mut client| {
        let held = client.work().await?;
        let mut blocker = pool.begin().await?;
        sqlx::query("SELECT FROM jobs.job FOR UPDATE").execute(&mut *blocker).await?;
        client.say(&completed(&held)).await;
        match ending {
            Ending::Asked => client.say(r#""shutdown""#).await,
            Ending::Stopped => stop.cancel(),
            Ending::Disconnected => client.requests = None,
        }
        if is_confirmed {
            blocker.rollback().await?;
            client.rest().await
        } else {
            let lines = client.rest().await?;
            blocker.rollback().await?;
            Ok(lines)
        }
    });
    let (lines, ended) = Box::pin(exchange).await?;
    let announced = (ending != Ending::Disconnected).then(|| json!("shutdown")).into_iter().collect::<Vec<_>>();
    assert_eq!(lines, announced, "lines after {ending:?}");
    if is_confirmed {
        ended?;
        assert_eq!(states(&pool).await?, [("done".to_owned(), 1)], "after {ending:?}");
    } else {
        assert!(matches!(&ended, Err(ServeError::Worker(JobsError::IncompleteShutdown { leases })) if leases.len() == 1), "{ended:?} after {ending:?}");
        let replacement = Postgres::new(pool.clone(), Schema::default()).queue(QUEUE.to_owned(), WorkerConfig::default());
        let retried = work(&replacement).await?;
        replacement.complete(retried.lease.completion(Outcome::Completed)).await?;
        assert_eq!(states(&pool).await?, [("done".to_owned(), 2)], "after {ending:?} and its replacement");
    }
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[tokio::test]
async fn a_client_that_leaves_spends_the_attempt_it_held_and_no_other(
    #[values(Leaving::Closing, Leaving::Garbled, Leaving::Mistaken, Leaving::Oversized)] leaving: Leaving,
) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "leaving", &[local(QUEUE)]).await?;
    for number in 0..2 {
        sent(&pool, &number).await?;
    }
    let exchange = served(options(&pool, 1, json!({ "retry": { "attempts": 1 } })), pending(), async |mut client| {
        let held = client.work().await?;
        match leaving {
            Leaving::Closing => client.requests = None,
            Leaving::Garbled => client.say("work").await,
            Leaving::Mistaken => client.say(&completed(&json!({ "id": held.get("id"), "delivery": held.get("id") }))).await,
            Leaving::Oversized => client.say(&"0".repeat((1 << 20) + 1)).await,
        }
        client.rest().await
    });
    let (lines, ended) = Box::pin(exchange).await?;
    let is_named = match (leaving, &ended) {
        (Leaving::Closing, Ok(())) | (Leaving::Garbled, Err(ServeError::Worker(JobsError::Payload { .. }))) | (Leaving::Mistaken, Err(ServeError::Worker(JobsError::UnexpectedReply))) => true,
        (Leaving::Oversized, Err(ServeError::Connection { source })) => source.kind() == io::ErrorKind::InvalidData,
        _ => false,
    };
    assert!(is_named, "{ended:?} for a client {leaving:?}");
    assert_eq!((lines, states(&pool).await?), (Vec::new(), vec![("attempts".to_owned(), 1), ("waiting".to_owned(), 0)]), "lines after a client {leaving:?}, and both jobs");
    Ok(server.dropped(&pool).await?)
}

// --- [EXITS]

#[rstest]
#[case::terminated(Ending::Stopped, vec![json!("shutdown")], "done")]
#[case::orphaned(Ending::Disconnected, Vec::new(), "waiting")]
#[tokio::test]
async fn a_worker_process_drains_on_sigterm_and_ends_with_its_parent(#[case] ending: Ending, #[case] announced: Vec<Value>, #[case] outcome: &str) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "process", &[local(QUEUE)]).await?;
    sent(&pool, &1).await?;
    let (mut child, mut client) = started(&options(&pool, 1, json!({}))).await?;
    let held = client.work().await?;
    if ending == Ending::Stopped {
        terminate(&child)?;
        client.say(&completed(&held)).await;
    } else {
        client.requests = None;
    }
    let (lines, status) = (client.rest().await?, ExitCode::try_from(child.wait().await?).map_err(io::Error::other)?);
    assert_eq!((lines, status, states(&pool).await?), (announced, ExitCode::Ok, vec![(outcome.to_owned(), 1)]), "lines, exit and job after {ending:?}");
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::whose_database_is_gone(true, Vec::new(), ExitCode::TempFail)]
#[case::whose_queue_is_unknown(false, vec![json!("shutdown")], ExitCode::DataErr)]
#[tokio::test]
async fn a_worker_process_tells_a_lost_database_from_a_refusal(#[case] is_lost: bool, #[case] announced: Vec<Value>, #[case] exit: ExitCode) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "refusing", &[]).await?;
    if is_lost {
        server.dropped(&pool).await?;
    }
    let (mut child, mut client) = started(&options(&pool, 1, json!({}))).await?;
    let (lines, status) = (client.rest().await?, ExitCode::try_from(child.wait().await?).map_err(io::Error::other)?);
    assert_eq!((lines, status), (announced, exit), "lines and exit");
    Ok(server.dropped(&pool).await?)
}
