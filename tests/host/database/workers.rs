use core::error::Error;
use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use futures::future::join_all;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sqlx::{ConnectOptions, PgPool};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;

use super::queue::{installed, local, remote};
use super::server::{sqlstate, until};
use crate::support::ENGINE;
use crate::support::shared::{self, Shared};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Contract {
    opening: Map<String, Value>,
    served: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    name: String,
    #[serde(default)]
    worker: Value,
    jobs: BTreeMap<String, Value>,
    turns: Vec<Turn>,
    left: Vec<(String, i32)>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Value>,
    #[serde(default)]
    worker: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parting {
    Asked,
    Terminated,
    Closed,
    Garbled,
    Mistaken,
    Oversized,
}

struct Client {
    process: Child,
    answers: Lines<BufReader<ChildStdout>>,
    requests: Option<ChildStdin>,
}

impl Client {
    async fn open(pool: &PgPool, settings: &Value) -> Result<Self, Box<dyn Error>> {
        let mut process = Command::new(ENGINE).args(["internal", "work"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let (answers, requests) = process.stdout.take().zip(process.stdin.take()).ok_or("the worker has no pipes")?;
        let mut client = Self { process, answers: BufReader::new(answers).lines(), requests: Some(requests) };
        client.say(merged(&json!({ "source": { "url": url(pool), "name": QUEUE } }), settings)).await;
        Ok(client)
    }

    async fn say(&mut self, line: impl Display) {
        if let Some(requests) = &mut self.requests {
            drop(requests.write_all(format!("{line}\n").as_bytes()).await);
        }
    }

    async fn next(&mut self) -> Result<Option<Value>, Box<dyn Error>> { Ok(self.answers.next_line().await?.map(|line| line.parse::<Value>()).transpose()?) }

    async fn work(&mut self) -> Result<Value, Box<dyn Error>> {
        let line = self.next().await?;
        Ok(line.as_ref().and_then(|event| event.get("work")).cloned().ok_or_else(|| format!("{line:?} in place of work"))?)
    }

    async fn part(&mut self, how: Parting, held: &Value) -> io::Result<()> {
        match how {
            Parting::Asked => self.say(json!("shutdown")).await,
            Parting::Terminated => terminate(&self.process)?,
            Parting::Closed => self.requests = None,
            Parting::Garbled => self.say("work").await,
            Parting::Mistaken => self.say(completed(&json!({ "id": held.get("id"), "delivery": held.get("id") }))).await,
            Parting::Oversized => self.say(format!("{}\"shutdown\"", " ".repeat(1 << 20))).await,
        }
        Ok(())
    }

    async fn ended(mut self) -> Result<(Vec<Value>, ExitCode), Box<dyn Error>> {
        let mut lines = Vec::new();
        while let Some(line) = self.next().await? {
            lines.push(line);
        }
        Ok((lines, ExitCode::try_from(self.process.wait().await?).map_err(io::Error::other)?))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const QUEUE: &str = "uploads";
const CARGO: &str = r#"{"order_id":[9007199254740993,18446744073709551617],"ratio":0.1,"note":"one\u2028two 𐍈","quoted":"{\"order\":17}","lines":[null,true,"null",{},[]]}"#;

fn url(pool: &PgPool) -> String {
    let mut url = pool.connect_options().to_url_lossy();
    url.set_query(None);
    url.into()
}

fn merged(base: &Value, stated: &Value) -> Value {
    let fields = [base, stated].into_iter().filter_map(Value::as_object).flatten().filter(|(name, _)| *name != "of");
    fields.map(|(name, value)| (name.clone(), value.clone())).collect()
}

fn completed(held: &Value) -> Value { json!({ "complete": { "id": held.get("id"), "delivery": held.get("delivery"), "outcome": "completed" } }) }

async fn sent(pool: &PgPool, queue: &str, payload: &impl Serialize) -> Result<String, Box<dyn Error>> { Ok(Schema::default().send(pool, queue, &NewJob::new(payload)?).await?.to_string()) }

async fn states(pool: &PgPool) -> Result<Vec<(String, i32)>, sqlx::Error> {
    sqlx::query_as("SELECT coalesce(outcome::text, 'waiting'), attempt FROM jobs.job ORDER BY enqueued_at").fetch_all(pool).await
}

fn terminate(child: &Child) -> io::Result<()> {
    let process = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("the process ended before its SIGTERM"))?;
    Ok(kill_process(process, Signal::TERM)?)
}

fn courier(program: &str, script: &str, url: &str) -> io::Result<Child> {
    let couriers = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/couriers/");
    let sdk = concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python");
    Command::new(program).arg(format!("{couriers}{script}")).args([ENGINE, url]).env("PYTHONPATH", sdk).stdin(Stdio::null()).kill_on_drop(true).spawn()
}

// --- [CONTRACT]

fn lease(line: &Value) -> Option<(&str, &str)> { line.as_object()?.values().next()?.get("of")?.as_str()?.split_at_checked(1) }

fn spelled(line: &Value, fields: &Value) -> Value { line.as_object().map_or_else(|| line.clone(), |acts| acts.iter().map(|(verb, stated)| (verb.clone(), merged(fields, stated))).collect()) }

async fn replayed(server: &Shared, contract: &Contract, row: &Row) -> Result<(), Box<dyn Error>> {
    const TAKEN: &str = "UPDATE jobs.job SET delivery = uuidv7(), visible_at = jobs.now() + interval '1 hour'";
    const FREED: &str = "WITH freed AS (UPDATE jobs.job SET visible_at = jobs.now() RETURNING queue) SELECT jobs.notify_workers(queue) FROM freed";
    let (pool, name) = (installed(server, "contract", &[local(QUEUE)]).await?, &row.name);
    let worker = contract.opening.get("worker").map(|stated| merged(stated, &row.worker));
    let mut client = Client::open(&pool, &json!({ "slots": contract.opening.get("slots"), "worker": worker })).await?;
    let (mut ids, mut deliveries) = (BTreeMap::new(), BTreeMap::new());
    for turn in &row.turns {
        for line in &turn.engine {
            let is_taken = line.pointer("/cancel/reason") == Some(&json!("lost"));
            if is_taken {
                sqlx::query(TAKEN).execute(&pool).await?;
            }
            let (named, is_work) = (lease(line), line.get("work").is_some());
            if let Some((job, "1")) = named
                && is_work
            {
                ids.insert(job, sent(&pool, QUEUE, &row.jobs.get(job)).await?);
            }
            let got = client.next().await?.ok_or_else(|| format!("the engine ended before {line} in: {name}"))?;
            let field = |key: &str| got.as_object().and_then(|acts| acts.values().next()?.get(key)).cloned().unwrap_or_default();
            let expected = named.map_or_else(
                || line.clone(),
                |(job, attempt)| {
                    let delivery = deliveries.entry((job, attempt)).or_insert_with(|| field("delivery"));
                    let known = spelled(line, &json!({ "id": ids.get(job), "delivery": delivery, "attempt": attempt.parse::<u32>().ok() }));
                    if is_work { spelled(&known, &json!({ "enqueued": field("enqueued"), "headers": {}, "payload": row.jobs.get(job) })) } else { known }
                },
            );
            assert_eq!(got, expected, "the engine's line in: {name}");
            if is_taken {
                sqlx::query(FREED).execute(&pool).await?;
            }
        }
        for line in &turn.worker {
            let held = lease(line).map(|(job, attempt)| json!({ "id": ids.get(job), "delivery": deliveries.get(&(job, attempt)) }));
            client.say(spelled(line, &held.unwrap_or_default())).await;
        }
    }
    assert_eq!(deliveries.values().map(Value::to_string).collect::<BTreeSet<_>>().len(), deliveries.len(), "each attempt has a delivery of its own in: {name}");
    assert_eq!((client.ended().await?, states(&pool).await?), ((Vec::new(), ExitCode::Ok), row.left.clone()), "lines left over, exit, and jobs after: {name}");
    Ok(server.dropped(&pool).await?)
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
async fn workers_of_two_languages_hand_each_parcel_on_once_and_unchanged() -> Result<(), Box<dyn Error>> {
    const COURIERS: [&str; 2] = ["python", "typescript"];
    let server = shared::postgres().await?;
    let pool = installed(&server, "couriers", &["archive", "python", "typescript"].map(local)).await?;
    sqlx::raw_sql("CREATE TABLE receipt (job uuid)").execute(&pool).await?;
    for (first, second) in COURIERS.into_iter().zip(COURIERS.into_iter().rev()) {
        sent(&pool, first, &RawValue::from_string(format!(r#"{{"parcel":"{first}","route":["{second}"],"cargo":{CARGO}}}"#))?).await?;
    }
    let address = url(&pool);
    let mut programs = [courier(concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), "courier.py", &address)?, courier("node", "courier.ts", &address)?];
    until(&pool, "(SELECT count(*) = 4 FROM jobs.job WHERE queue = 'archive') OR EXISTS (SELECT FROM jobs.job WHERE outcome <> 'done')").await?;
    for program in &mut programs {
        terminate(program)?;
        program.wait().await?.exit_ok()?;
    }
    let carried = sqlx::query_as::<_, (String, i64, bool)>(
        "SELECT queue, count(*), bool_and(outcome IS NOT DISTINCT FROM 'done' AND attempt > 1) FROM jobs.job WHERE queue <> 'archive' GROUP BY queue ORDER BY queue",
    );
    assert_eq!(carried.fetch_all(&pool).await?, COURIERS.map(|name| (name.to_owned(), 2, true)), "jobs of each courier, each done in a later attempt than its first");
    let archived = sqlx::query_as::<_, (String, String, bool, i64)>(
        "SELECT message->>'parcel', headers->>'stop', (message->'cargo')::jsonb = $1::jsonb AND (message->>'attempt')::int > 1 AND visible_at > enqueued_at + interval '59 minutes',
                (SELECT count(*) FROM receipt r WHERE r.job = j.id)
         FROM jobs.job j WHERE queue = 'archive' ORDER BY 1, 2",
    );
    let expected = COURIERS.into_iter().flat_map(|parcel| COURIERS.map(|name| (parcel.to_owned(), name.to_owned(), true, 2))).collect::<Vec<_>>();
    assert_eq!(archived.bind(CARGO).fetch_all(&pool).await?, expected, "each parcel at each stop, whether it is as sent, and the receipts of its two sends");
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

// --- [EXITS]

#[rstest]
#[tokio::test]
async fn an_ending_worker_waits_for_its_settlement_and_reports_one_the_database_never_confirmed(
    #[values(Parting::Asked, Parting::Terminated, Parting::Closed)] ending: Parting,
    #[values(true, false)] is_confirmed: bool,
) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "ending", &[local(QUEUE)]).await?;
    sent(&pool, QUEUE, &1).await?;
    let mut client = Client::open(&pool, &json!({ "worker": { "lease": "2s", "grace_period": if is_confirmed { "1m" } else { "1s" } } })).await?;
    let held = client.work().await?;
    let mut blocker = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job FOR UPDATE").execute(&mut *blocker).await?;
    client.say(completed(&held)).await;
    client.part(ending, &held).await?;
    let announced = if ending == Parting::Closed { Vec::new() } else { vec![json!("shutdown")] };
    let attempts = if is_confirmed {
        blocker.rollback().await?;
        assert_eq!(client.ended().await?, (announced, ExitCode::Ok), "lines and exit after {ending:?}");
        1
    } else {
        assert_eq!(client.ended().await?, (announced, ExitCode::Unavailable), "lines and exit after {ending:?}");
        blocker.rollback().await?;
        let replacement = Postgres::new(pool.clone(), Schema::default()).queue(QUEUE.to_owned(), WorkerConfig::default());
        replacement.complete(work(&replacement).await?.lease.completion(Outcome::Completed)).await?;
        2
    };
    assert_eq!(states(&pool).await?, [("done".to_owned(), attempts)], "the job after {ending:?}");
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::closing_its_input(Parting::Closed, ExitCode::Ok)]
#[case::sending_no_json(Parting::Garbled, ExitCode::DataErr)]
#[case::settling_an_unknown_delivery(Parting::Mistaken, ExitCode::Software)]
#[case::exceeding_the_length_of_a_line(Parting::Oversized, ExitCode::DataErr)]
#[tokio::test]
async fn a_client_that_leaves_spends_the_attempt_it_held_and_no_other(#[case] leaving: Parting, #[case] exit: ExitCode) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "leaving", &[local(QUEUE)]).await?;
    for number in 0..2 {
        sent(&pool, QUEUE, &number).await?;
    }
    let mut client = Client::open(&pool, &json!({ "worker": { "retry": { "attempts": 1 } } })).await?;
    let held = client.work().await?;
    client.part(leaving, &held).await?;
    let left = vec![("attempts".to_owned(), 1), ("waiting".to_owned(), 0)];
    assert_eq!((client.ended().await?, states(&pool).await?), ((Vec::new(), exit), left), "lines, exit and both jobs after a client {leaving:?}");
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::whose_database_is_gone(true, Vec::new(), ExitCode::Unavailable)]
#[case::whose_queue_is_unknown(false, vec![json!("shutdown")], ExitCode::DataErr)]
#[tokio::test]
async fn a_worker_tells_a_lost_database_from_a_refusal(#[case] is_lost: bool, #[case] announced: Vec<Value>, #[case] exit: ExitCode) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "refusing", &[]).await?;
    if is_lost {
        server.dropped(&pool).await?;
    }
    assert_eq!(Client::open(&pool, &json!({})).await?.ended().await?, (announced, exit), "lines and exit");
    Ok(server.dropped(&pool).await?)
}
