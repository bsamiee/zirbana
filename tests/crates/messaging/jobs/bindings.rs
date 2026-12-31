use core::{assert_matches, error::Error, future::pending, time::Duration};
use std::collections::BTreeMap;
use std::{env, io};

use rstest::rstest;
use schemars::{Schema, generate::SchemaSettings, transform::RecursiveTransform};
use serde::Deserialize;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, duplex, sink, split};
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_jobs::bindings::{Initialize, Request, Response, ServeError, Source, protocol, serve};
use zirbana_jobs::{DeadLetterCause, JobStatus, JobsError, MemoryQueue, MessageSchema, NewJob, PositiveDuration, Worker, WorkerConfig};

use crate::{decode, seconds};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const PATIENCE: Duration = Duration::from_secs(30);

// --- [MESSAGES]

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Line {
    Work(Work),
    Answer { delivery: Uuid, request: u32, value: Answer },
    Refused { delivery: Uuid, request: u32 },
    Cancel { delivery: Uuid, reason: String },
    Revoke { delivery: Uuid, reason: String },
    Shutdown,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Work {
    pub(crate) id: Uuid,
    pub(crate) delivery: Uuid,
    pub(crate) attempt: u32,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) payload: Value,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Answer {
    Opened { key: Uuid, unknown: bool, receipt: Option<String> },
    Recorded(Value),
}

// --- [CLIENTS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum Ending {
    InputClosed,
    ShutdownRequested,
    Stopped,
}

pub(crate) struct Client {
    pub(crate) serving: JoinHandle<Result<(), ServeError>>,
    stop: CancellationToken,
    requests: WriteHalf<DuplexStream>,
    responses: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl Client {
    pub(crate) async fn connect(source: &Value, worker: &Value, open: impl AsyncFnOnce(Source, WorkerConfig) -> Result<Worker, JobsError> + 'static) -> Result<(Self, Work), Box<dyn Error>> {
        let (engine, app) = duplex(1 << 16);
        let ((input, output), (responses, requests), stop) = (split(engine), split(app), CancellationToken::new());
        let serving = spawn_local(serve(input, output, stop.clone().cancelled_owned(), open));
        let mut client = Self { serving, stop, requests, responses: BufReader::new(responses).lines() };
        client.send(&json!({ "protocol": protocol(), "source": source, "worker": worker })).await?;
        match client.read().await? {
            Line::Work(work) => Ok((client, work)),
            other => Err(format!("expected a job, got {other:?}").into()),
        }
    }

    async fn send(&mut self, request: &Value) -> io::Result<()> { self.requests.write_all(format!("{request}\n").as_bytes()).await }

    async fn open(&mut self, work: &Work, operation: &Value) -> Result<Result<Answer, Line>, Box<dyn Error>> { self.call(work, 1, &json!({ "open": { "operation": operation } })).await }

    async fn call(&mut self, work: &Work, request: u32, action: &Value) -> Result<Result<Answer, Line>, Box<dyn Error>> {
        self.send(&json!({ "call": { "delivery": work.delivery, "request": request, "action": action } })).await?;
        Ok(match self.read().await? {
            Line::Answer { delivery, request: answered, value } if (delivery, answered) == (work.delivery, request) => Ok(value),
            other => Err(other),
        })
    }

    pub(crate) async fn complete(&mut self, work: &Work) -> io::Result<()> { self.send(&json!({ "complete": { "delivery": work.delivery, "outcome": "completed" } })).await }

    pub(crate) async fn end(&mut self, ending: Ending) -> io::Result<()> {
        match ending {
            Ending::InputClosed => self.requests.shutdown().await,
            Ending::ShutdownRequested => self.send(&json!("shutdown")).await,
            Ending::Stopped => {
                self.stop.cancel();
                Ok(())
            }
        }
    }

    async fn read(&mut self) -> Result<Line, Box<dyn Error>> {
        match timeout(PATIENCE, self.responses.next_line()).await?? {
            Some(line) => Ok(decode(&line)?),
            None => Err(format!("the worker ended with {:?}", (&mut self.serving).await).into()),
        }
    }

    pub(crate) async fn remaining(&mut self) -> Result<Vec<Line>, Box<dyn Error>> {
        let mut lines = Vec::new();
        while let Some(line) = timeout(PATIENCE, self.responses.next_line()).await?? {
            lines.push(decode(&line)?);
        }
        Ok(lines)
    }

    pub(crate) async fn finish(mut self) -> Result<Vec<Line>, Box<dyn Error>> {
        let lines = self.remaining().await?;
        self.serving.await??;
        Ok(lines)
    }
}

struct Uploads {
    queue: MemoryQueue,
    worker: Value,
    job: Uuid,
}

impl Uploads {
    fn new(job: NewJob<u32>, worker: Value) -> Self {
        let queue = MemoryQueue::new(PositiveDuration::week());
        let job = queue.send(job);
        Self { queue, worker, job }
    }

    async fn connect(&self) -> Result<(Client, Work), Box<dyn Error>> {
        let queue = self.queue.clone();
        Client::connect(&json!({ "url": "postgres://db.invalid/media", "name": "uploads" }), &self.worker, async move |_, config| Ok(queue.worker(config))).await
    }

    async fn complete(&self, mut client: Client, work: &Work) -> Result<Option<JobStatus>, Box<dyn Error>> {
        client.complete(work).await?;
        client.end(Ending::ShutdownRequested).await?;
        assert_eq!(client.finish().await?, [Line::Shutdown], "the lines after a completion");
        Ok(self.queue.status(self.job))
    }
}

// --- [EXAMPLES]

#[derive(Deserialize)]
struct Contract {
    opening: Opening,
    scenarios: Vec<Scenario>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Opening {
    source: Map<String, Value>,
    worker: Map<String, Value>,
    slots: Value,
}

#[derive(Deserialize)]
struct Scenario {
    #[serde(default)]
    group: Value,
    #[serde(default)]
    schedules: Vec<Value>,
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Option<Value>>,
    worker: Vec<Value>,
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROTOCOL]

#[test]
fn the_lines_of_the_sdk_suites_are_messages_of_this_worker() -> Result<(), Box<dyn Error>> {
    let closed = |schema: &mut Schema| {
        let is_record = schema.get("properties").is_some();
        is_record.then(|| schema.insert("additionalProperties".to_owned(), false.into()));
    };
    let schemas = SchemaSettings::draft2020_12().with_transform(RecursiveTransform(closed)).into_generator();
    let response = MessageSchema::try_from(schemas.into_root_schema_for::<Response<'_>>().to_value())?;
    let Contract { opening, scenarios } = decode(include_str!("../../../sdks/jobs.json"))?;
    for Scenario { group, schedules, turns } in scenarios {
        let Opening { mut source, mut worker, slots } = opening.clone();
        source.insert("group".to_owned(), group);
        worker.insert("schedules".to_owned(), schedules.into());
        let line = json!({ "protocol": protocol(), "source": source, "worker": worker, "slots": slots }).to_string();
        decode::<Initialize>(&line).map_err(|error| format!("{line}: {error}"))?;
        for Turn { engine, worker } in turns {
            for line in worker {
                let line = line.to_string().replace(r#""delivery":""#, &format!(r#""delivery":"{:0>30}"#, ""));
                decode::<Request>(&line).map_err(|error| format!("{line}: {error}"))?;
            }
            for line in engine.into_iter().flatten() {
                response.check(&to_raw_value(&line)?).map_err(|mismatch| format!("{line}: {mismatch}"))?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_client_is_refused_by_its_version_first_and_then_by_the_option_no_worker_has() -> Result<(), Box<dyn Error>> {
    let refusal = async |protocol: &str| {
        let opening = json!({ "protocol": protocol, "source": { "url": "postgres://db.invalid/media", "name": "uploads" }, "worker": { "retry": { "backoff": "8s" } } });
        serve(format!("{opening}\n").as_bytes(), sink(), pending(), Source::open).await
    };
    let executable = env::current_exe()?;
    assert_matches!(refusal("0f0f0f0f").await, Err(ServeError::Protocol { client: Some(client), engine }) if client == "0f0f0f0f" && engine == executable);
    assert_matches!(refusal(&protocol()).await, Err(ServeError::Worker(JobsError::Payload { source })) if source.path().to_string() == "worker.retry.backoff");
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_malformed_line_fails_the_job_it_names_and_one_that_names_none_ends_the_worker() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({}));
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "opne": {} })).await?, Err(Line::Revoke { delivery, .. }) if delivery == work.delivery);
    let _next = uploads.queue.send(NewJob::new(&RawValue::from_string("[\r\n18]".to_owned())?)?);
    assert_matches!(client.read().await?, Line::Work(next) if next.payload == json!([18]), "a payload of two lines");
    assert_matches!(uploads.queue.status(uploads.job), Some(JobStatus::Failed { cause: DeadLetterCause::Failed, .. }));
    client.send(&json!({ "finished": true })).await?;
    client.remaining().await?;
    assert_matches!(client.serving.await?, Err(ServeError::Worker(JobsError::Payload { .. })));
    Ok(())
}

// --- [CALLS]

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_lost_client_leaves_the_key_and_the_receipt_of_its_charge_to_the_next_attempt() -> Result<(), Box<dyn Error>> {
    let (uploads, charge) = (Uploads::new(NewJob::new(&17)?, json!({})), json!({ "effect": { "name": "charge" } }));
    let (mut lost, work) = uploads.connect().await?;
    let key = match lost.open(&work, &charge).await? {
        Ok(Answer::Opened { key, unknown: false, receipt: None }) => Ok(key),
        other => Err(format!("expected a new reservation, got {other:?}")),
    }?;
    let saved = || Ok(Answer::Opened { key, unknown: true, receipt: Some("r-41".to_owned()) });
    assert_eq!(lost.call(&work, 1, &json!({ "record": { "receipt": "r-41" } })).await?, saved());
    lost.end(Ending::InputClosed).await?;
    assert_eq!(lost.finish().await?, Vec::<Line>::new());
    let (mut client, retried) = uploads.connect().await?;
    assert_eq!((retried.attempt, client.open(&retried, &charge).await?), (2, saved()));
    Ok(())
}

#[rstest]
#[case::a_sleep_in_a_step(json!({ "within": 1, "operation": { "sleep": { "duration": "1000000us" } } }))]
#[case::a_completion_in_a_step(json!({ "within": 1, "operation": "completion" }))]
#[case::a_completion_beside_an_open_step(json!({ "operation": "completion" }))]
#[case::a_step_in_a_step_that_never_opened(json!({ "within": 7, "operation": { "step": { "name": "mail" } } }))]
#[case::a_step_in_a_supplier_callback(json!({ "within": 1, "operation": { "step": { "name": "order" } } }), json!({ "effect": { "name": "charge" } }))]
#[tokio::test(flavor = "local", start_paused = true)]
async fn an_operation_in_the_wrong_place_is_refused_and_its_attempt_fails(#[case] second: Value, #[case(default(json!({ "step": { "name": "order" } })))] first: Value) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({ "retry": { "attempts": 1 } }));
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.open(&work, &first).await?, Ok(Answer::Opened { .. }));
    assert_eq!(client.call(&work, 2, &json!({ "open": second })).await?, Err(Line::Refused { delivery: work.delivery, request: 2 }), "{second}");
    assert_matches!(uploads.complete(client, &work).await?, Some(JobStatus::Failed { cause: DeadLetterCause::Attempts, .. }));
    Ok(())
}

#[rstest]
#[case::in_a_changed_workflow(json!({ "reason": "unread steps", "code": "JB004" }), DeadLetterCause::Diverged)]
#[case::at_its_commit(json!({ "reason": "the commit was refused" }), DeadLetterCause::Attempts)]
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_transaction_that_failed_completes_no_job(#[case] failure: Value, #[case] cause: DeadLetterCause) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({ "retry": { "attempts": 1 } }));
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.open(&work, &json!("completion")).await?, Ok(Answer::Opened { .. }));
    assert_matches!(client.call(&work, 1, &json!("read")).await?, Ok(Answer::Opened { .. }), "nothing committed");
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1, "failure": failure } })).await?;
    assert_matches!(uploads.complete(client, &work).await?, Some(JobStatus::Failed { cause: ended, .. }) if ended == cause);
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_sleep_takes_the_delivery_back_and_the_next_one_reads_that_it_is_over() -> Result<(), Box<dyn Error>> {
    let (uploads, sleep) = (Uploads::new(NewJob::new(&17)?, json!({})), json!({ "sleep": { "duration": "20000000us" } }));
    let (mut client, first) = uploads.connect().await?;
    assert_eq!(client.open(&first, &sleep).await?, Err(Line::Revoke { delivery: first.delivery, reason: "suspended".to_owned() }));
    let Line::Work(second) = client.read().await? else { return Err("expected the job again".into()) };
    assert_eq!((second.id, second.attempt), (uploads.job, 1), "the job after its sleep");
    assert_eq!(client.open(&second, &sleep).await?, Ok(Answer::Recorded(json!(true))));
    Ok(())
}

// --- [ENDINGS]

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_client_told_of_its_timeout_records_and_completes_within_its_grace_period() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({ "timeout": "1000000us", "grace_period": "600000000us" }));
    let (mut client, work) = uploads.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: "timeout".to_owned() });
    assert_matches!(client.open(&work, &json!({ "step": { "name": "charge" } })).await?, Ok(Answer::Opened { .. }));
    assert_eq!(client.call(&work, 1, &json!({ "record": { "result": 41 } })).await?, Ok(Answer::Recorded(json!(41))));
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1 } })).await?;
    assert_matches!(uploads.complete(client, &work).await?, Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_call_after_the_timeout_ends_with_the_lease_when_another_took_the_job() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({ "timeout": "1000000us", "grace_period": "600000000us" }));
    let (mut client, work) = uploads.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: "timeout".to_owned() });
    assert!(uploads.queue.cancel(uploads.job), "the job is open");
    assert_eq!(client.open(&work, &json!({ "step": { "name": "charge" } })).await?, Err(Line::Revoke { delivery: work.delivery, reason: "lost".to_owned() }));
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    Ok(())
}

#[rstest]
#[case::timeout(json!({ "timeout": "1000000us", "retry": { "attempts": 1 } }), None, "timeout", DeadLetterCause::Attempts)]
#[case::deadline(json!({}), Some(1), "expired", DeadLetterCause::Expired)]
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_client_that_outstays_its_limit_is_asked_to_end_and_then_loses_its_lease(
    #[case] worker: Value,
    #[case] deadline: Option<u64>,
    #[case] reason: &str,
    #[case] cause: DeadLetterCause,
) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(deadline.map(seconds).into_iter().fold(NewJob::new(&17)?, NewJob::with_deadline), worker);
    let (mut client, Work { delivery, .. }) = uploads.connect().await?;
    let told = [client.read().await?, client.read().await?];
    assert_eq!(told, [Line::Cancel { delivery, reason: reason.to_owned() }, Line::Revoke { delivery, reason: reason.to_owned() }]);
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_matches!(uploads.queue.status(uploads.job), Some(JobStatus::Failed { cause: ended, .. }) if ended == cause);
    Ok(())
}

#[rstest]
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_shutdown_takes_an_open_delivery_back_and_spends_no_attempt(#[values(Ending::ShutdownRequested, Ending::Stopped)] ending: Ending) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(NewJob::new(&17)?, json!({}));
    let (mut client, Work { delivery, .. }) = uploads.connect().await?;
    client.end(ending).await?;
    assert_eq!(client.finish().await?, [Line::Revoke { delivery, reason: "shutdown".to_owned() }, Line::Shutdown], "{ending:?}");
    let (_client, work) = uploads.connect().await?;
    assert_eq!(work.attempt, 1, "the attempt after {ending:?}");
    Ok(())
}
