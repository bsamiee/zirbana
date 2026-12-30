use core::{assert_matches, error::Error, future::pending, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use rstest::rstest;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, duplex, split};
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_jobs::bindings::{Initialize, Request, Response, ServeError, Source, protocol, serve};
use zirbana_jobs::{DeadLetterCause, JobStatus, JobsError, MemoryQueue, NewJob, PositiveDuration, Worker, WorkerConfig};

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

    pub(crate) async fn send(&mut self, request: &Value) -> io::Result<()> { self.requests.write_all(format!("{request}\n").as_bytes()).await }

    async fn call(&mut self, work: &Work, request: u32, action: &Value) -> Result<Line, Box<dyn Error>> {
        self.send(&json!({ "call": { "delivery": work.delivery, "request": request, "action": action } })).await?;
        self.read().await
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
}

impl Uploads {
    fn new(worker: Value) -> Self { Self { queue: MemoryQueue::new(PositiveDuration::week()), worker } }

    async fn connect(&self) -> Result<(Client, Work), Box<dyn Error>> {
        let queue = self.queue.clone();
        Client::connect(&json!({ "url": "postgres://db.invalid/media", "name": "uploads" }), &self.worker, async move |_, config| Ok(queue.worker(config))).await
    }

    fn cause(&self, id: Uuid) -> Option<DeadLetterCause> {
        match self.queue.status(id) {
            Some(JobStatus::Failed { cause, .. }) => Some(cause),
            Some(JobStatus::Pending { .. } | JobStatus::Completed { .. } | JobStatus::Cancelled { .. }) | None => None,
        }
    }
}

// --- [EXAMPLES]

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Opening {
    source: Map<String, Value>,
    worker: Map<String, Value>,
    slots: Value,
}

#[derive(Deserialize)]
struct Contract {
    opening: Opening,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    group: Option<Value>,
    schedules: Option<Value>,
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Value>,
    worker: Vec<Value>,
}

impl Contract {
    fn opening(&self, scenario: &Scenario) -> Value {
        let Opening { source, worker, slots } = &self.opening;
        let with = |part: &Map<String, Value>, field: &str, stated: Option<&Value>| {
            let stated = stated.map(|stated| (field.to_owned(), stated.clone()));
            part.clone().into_iter().chain(stated).collect::<Map<_, _>>()
        };
        json!({
            "protocol": protocol(),
            "source": with(source, "group", scenario.group.as_ref()),
            "worker": with(worker, "schedules", scenario.schedules.as_ref()),
            "slots": slots,
        })
    }

    fn lines(&self, side: impl Fn(&Turn) -> &[Value]) -> Vec<Value> { self.scenarios.iter().flat_map(|scenario| &scenario.turns).flat_map(side).filter(|line| !line.is_null()).map(with_ids).collect() }
}

fn with_ids(value: &Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(name, field)| {
                let field = match (name.as_str(), field) {
                    ("id" | "delivery", Value::String(short)) => Value::String(format!("{short:0>32}")),
                    ("payload" | "result" | "headers", _) => field.clone(),
                    _ => with_ids(field),
                };
                (name.clone(), field)
            })
            .collect(),
        _ => value.clone(),
    }
}

fn schema_paths(schema: &Value, root: &Value, path: &str) -> BTreeSet<String> {
    let schema = schema.get("$ref").and_then(Value::as_str).and_then(|reference| root.pointer(reference.trim_start_matches('#'))).unwrap_or(schema);
    let cases = ["oneOf", "anyOf"].into_iter().filter_map(|key| schema.get(key)?.as_array()).flatten().filter(|case| case.get("type").is_none_or(|kind| kind != "null"));
    let fields = schema.get("properties").and_then(Value::as_object).into_iter().flatten().flat_map(|(name, field)| schema_paths(field, root, &format!("{path}/{name}")));
    let words = schema.get("enum").and_then(Value::as_array).into_iter().flatten().chain(schema.get("const")).filter_map(Value::as_str).map(|word| format!("{path}/{word}"));
    let found = cases.flat_map(|case| schema_paths(case, root, path)).chain(fields).chain(words).collect::<BTreeSet<_>>();
    if found.is_empty() { BTreeSet::from([format!("{path}/*")]) } else { found }
}

fn message_paths(line: &Value, path: &str) -> BTreeSet<String> {
    match line {
        Value::Object(fields) if !fields.is_empty() => fields.iter().flat_map(|(name, field)| message_paths(field, &format!("{path}/{name}"))).collect(),
        Value::String(word) => BTreeSet::from([format!("{path}/{word}")]),
        _ => BTreeSet::from([format!("{path}/")]),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WORKER_OPTIONS]

#[rstest]
#[case::unknown_backoff(r#""worker":{"retry":{"backoff":"8s"}}"#, "worker.retry.backoff")]
#[case::without_slots(r#""slots":0"#, "slots")]
#[case::an_origin_without_its_release(r#""worker":{"origin":{"process":"app:mail/work"}}"#, "worker.origin")]
#[case::with_an_unknown_reference(r##""worker":{"message":{"$ref":"#/$defs/order"}}"##, "worker.message")]
#[case::on_no_schedule(r#""worker":{"schedules":[{"cron":"0,,5 3 * * *"}]}"#, "worker.schedules[0].cron")]
fn invalid_worker_options_report_the_field_path(#[case] setting: &str, #[case] field: &str) {
    let refused = decode::<Initialize>(&format!(r#"{{"protocol":"any","source":{{"url":"postgres://db/media","name":"uploads"}},{setting}}}"#));
    assert_eq!(refused.err().map(|error| error.path().to_string()).as_deref(), Some(field), "{setting}");
}

// --- [PROTOCOL]

#[test]
fn sdk_examples_cover_request_and_response_fields() -> Result<(), Box<dyn Error>> {
    let contract = decode::<Contract>(include_str!("../../../sdks/jobs.json"))?;
    contract.scenarios.iter().map(|scenario| contract.opening(scenario)).try_for_each(|line| decode::<Initialize>(&line.to_string()).map(drop).map_err(|error| format!("{line}: {error}")))?;
    let requests = contract.lines(|turn| &turn.worker);
    let responses = contract.lines(|turn| &turn.engine);
    requests.iter().try_for_each(|line| decode::<Request>(&line.to_string()).map(drop).map_err(|error| format!("{line}: {error}")))?;
    for (messages, schema) in [(requests, schema_for!(Request).to_value()), (responses, schema_for!(Response<'_>).to_value())] {
        let declared = schema_paths(&schema, &schema, "");
        let examples = messages.iter().flat_map(|line| message_paths(line, "")).collect::<BTreeSet<_>>();
        let unknown = |path: &&String| !declared.iter().any(|field| field.starts_with(path.as_str()) || field.strip_suffix('*').is_some_and(|prefix| path.starts_with(prefix)));
        let missing = |field: &&String| field.rsplit_once('/').is_none_or(|(parent, _)| !examples.iter().any(|path| path.strip_prefix(parent).is_some_and(|suffix| suffix.starts_with('/'))));
        assert_eq!(examples.iter().filter(unknown).collect::<Vec<_>>(), Vec::<&String>::new(), "unknown protocol paths");
        assert_eq!(declared.iter().filter(missing).collect::<Vec<_>>(), Vec::<&String>::new(), "fields missing from SDK examples");
    }
    Ok(())
}

#[rstest]
#[case::missing_protocol(json!({ "source": { "url": "postgres://db.invalid/media", "name": "uploads" } }))]
#[case::different_protocol(json!({ "protocol": "0f0f0f0f", "queue": "uploads" }))]
#[tokio::test]
async fn protocol_mismatch_identifies_the_client_and_engine_before_connecting(#[case] opening: Value) -> Result<(), Box<dyn Error>> {
    let mut written = Vec::new();
    let result = serve(format!("{opening}\n").as_bytes(), &mut written, pending(), Source::open).await;
    let executable = std::env::current_exe()?;
    assert_matches!(result, Err(ServeError::Protocol { client, engine }) if client.as_deref() == opening.get("protocol").and_then(Value::as_str) && engine == executable);
    assert_eq!(written, Vec::<u8>::new(), "lines before the refusal");
    Ok(())
}

// --- [CALLS]

#[rstest]
#[case::reservation(None, |key| Answer::Opened { key, unknown: true, receipt: None })]
#[case::receipt(Some(json!({ "record": { "receipt": "r-41" } })), |key| Answer::Opened { key, unknown: true, receipt: Some("r-41".to_owned()) })]
#[case::result(Some(json!({ "record": { "result": 41 } })), |_| Answer::Recorded(json!(41)))]
#[tokio::test(flavor = "local", start_paused = true)]
async fn the_next_attempt_learns_what_a_lost_client_saved_of_a_charge(#[case] saved: Option<Value>, #[case] known: fn(Uuid) -> Answer) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({}));
    let _id = uploads.queue.send(NewJob::new(&17)?);
    let open = json!({ "open": { "operation": { "effect": { "name": "charge" } } } });
    let (mut first, work) = uploads.connect().await?;
    let key = match first.call(&work, 1, &open).await? {
        Line::Answer { value: Answer::Opened { key, unknown: false, receipt: None }, .. } => Ok(key),
        other => Err(format!("expected a new reservation, got {other:?}")),
    }?;
    if let Some(record) = &saved {
        assert_eq!(first.call(&work, 1, record).await?, Line::Answer { delivery: work.delivery, request: 1, value: known(key) }, "the answer to {record}");
    }
    first.end(Ending::InputClosed).await?;
    assert_eq!(first.finish().await?, Vec::<Line>::new());
    let (mut second, retried) = uploads.connect().await?;
    assert_eq!(second.call(&retried, 1, &open).await?, Line::Answer { delivery: retried.delivery, request: 1, value: known(key) }, "attempt {}", retried.attempt);
    Ok(())
}

#[rstest]
#[case::a_sleep_in_a_step(json!({ "step": { "name": "order" } }), json!({ "within": 1, "operation": { "sleep": { "duration": "1000000us" } } }))]
#[case::a_wait_in_a_step(json!({ "step": { "name": "order" } }), json!({ "within": 1, "operation": { "wait": { "name": "paid", "timeout": "1000000us" } } }))]
#[case::a_completion_in_a_step(json!({ "step": { "name": "order" } }), json!({ "within": 1, "operation": "completion" }))]
#[case::a_completion_beside_an_open_step(json!({ "step": { "name": "order" } }), json!({ "operation": "completion" }))]
#[case::a_step_in_a_supplier_callback(json!({ "effect": { "name": "charge" } }), json!({ "within": 1, "operation": { "step": { "name": "order" } } }))]
#[case::a_step_in_a_step_that_never_opened(json!({ "step": { "name": "order" } }), json!({ "within": 7, "operation": { "step": { "name": "mail" } } }))]
#[tokio::test(flavor = "local", start_paused = true)]
async fn an_operation_in_the_wrong_place_is_refused_and_its_attempt_fails(#[case] first: Value, #[case] second: Value) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({ "retry": { "attempts": 1 } }));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": first } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    assert_eq!(client.call(&work, 2, &json!({ "open": second })).await?, Line::Refused { delivery: work.delivery, request: 2 }, "{second}");
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_eq!(uploads.cause(id), Some(DeadLetterCause::Attempts));
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_sleep_takes_the_delivery_back_and_the_next_one_reads_that_it_is_over() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({}));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let sleep = json!({ "open": { "operation": { "sleep": { "duration": "20000000us" } } } });
    let (mut client, first) = uploads.connect().await?;
    assert_eq!(client.call(&first, 1, &sleep).await?, Line::Revoke { delivery: first.delivery, reason: "suspended".to_owned() });
    let Line::Work(second) = client.read().await? else { return Err("expected the job again".into()) };
    assert_eq!((second.id, second.attempt), (id, 1), "the job after its sleep");
    assert_eq!(client.call(&second, 1, &sleep).await?, Line::Answer { delivery: second.delivery, request: 1, value: Answer::Recorded(json!(true)) });
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_statement_that_finds_another_workflow_ends_its_job_as_diverged() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({}));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": "completion" } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1, "failure": { "reason": "unread steps", "code": "JB004" } } })).await?;
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_eq!(uploads.cause(id), Some(DeadLetterCause::Diverged));
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_completion_that_never_committed_leaves_the_job_to_a_retry() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({ "retry": { "attempts": 1 } }));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": "completion" } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    assert_matches!(client.call(&work, 1, &json!("read")).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1, "failure": { "reason": "the commit was refused" } } })).await?;
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_eq!(uploads.cause(id), Some(DeadLetterCause::Attempts), "an attempt that failed, of a workflow that did not change");
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_malformed_line_fails_the_job_it_names_and_one_that_names_none_ends_the_worker() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({}));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, work) = uploads.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "opne": {} })).await?, Line::Revoke { delivery, .. } if delivery == work.delivery);
    let _next = uploads.queue.send(NewJob::new(&18)?);
    assert_matches!(client.read().await?, Line::Work(next) if next.payload == json!(18));
    assert_eq!(uploads.cause(id), Some(DeadLetterCause::Failed));
    client.send(&json!({ "finished": true })).await?;
    client.remaining().await?;
    assert_matches!(client.serving.await?, Err(ServeError::Worker(JobsError::Payload { .. })));
    Ok(())
}

// --- [CANCELLATION]

#[rstest]
#[case::timeout(json!({ "timeout": "1000000us", "grace_period": "600000000us" }), None, "timeout")]
#[case::deadline(json!({ "grace_period": "600000000us" }), Some(1), "expired")]
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_client_asked_to_end_records_and_completes_within_its_grace_period(#[case] worker: Value, #[case] deadline: Option<u64>, #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(worker);
    let id = uploads.queue.send(deadline.map(seconds).into_iter().fold(NewJob::new(&17)?, NewJob::with_deadline));
    let (mut client, work) = uploads.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: reason.to_owned() });
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": { "step": { "name": "charge" } } } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    assert_eq!(client.call(&work, 1, &json!({ "record": { "result": 41 } })).await?, Line::Answer { delivery: work.delivery, request: 1, value: Answer::Recorded(json!(41)) });
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1 } })).await?;
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_matches!(uploads.queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn a_call_after_the_timeout_ends_with_the_lease_when_another_took_the_job() -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({ "timeout": "1000000us", "grace_period": "600000000us" }));
    let id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, work) = uploads.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: "timeout".to_owned() });
    assert!(uploads.queue.cancel(id), "the job is open");
    let step = json!({ "open": { "operation": { "step": { "name": "charge" } } } });
    assert_eq!(client.call(&work, 1, &step).await?, Line::Revoke { delivery: work.delivery, reason: "lost".to_owned() });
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
    let uploads = Uploads::new(worker);
    let id = uploads.queue.send(deadline.map(seconds).into_iter().fold(NewJob::new(&17)?, NewJob::with_deadline));
    let (mut client, Work { delivery, .. }) = uploads.connect().await?;
    let told = [client.read().await?, client.read().await?];
    assert_eq!(told, [Line::Cancel { delivery, reason: reason.to_owned() }, Line::Revoke { delivery, reason: reason.to_owned() }]);
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_eq!(uploads.queue.dead_letters(NonZero::<u16>::MAX.into()).iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, cause)]);
    Ok(())
}

// --- [ENDINGS]

#[rstest]
#[case::client_gone(Ending::InputClosed, 2)]
#[case::shutdown_requested(Ending::ShutdownRequested, 1)]
#[case::stopped(Ending::Stopped, 1)]
#[tokio::test(flavor = "local", start_paused = true)]
async fn a_lost_client_spends_the_attempt_that_a_shutdown_gives_back(#[case] ending: Ending, #[case] next: u32) -> Result<(), Box<dyn Error>> {
    let uploads = Uploads::new(json!({}));
    let _id = uploads.queue.send(NewJob::new(&17)?);
    let (mut client, Work { delivery, .. }) = uploads.connect().await?;
    client.end(ending).await?;
    let told = match ending {
        Ending::InputClosed => Vec::new(),
        Ending::ShutdownRequested | Ending::Stopped => vec![Line::Revoke { delivery, reason: "shutdown".to_owned() }, Line::Shutdown],
    };
    assert_eq!(client.finish().await?, told, "{ending:?}");
    let (_client, work) = uploads.connect().await?;
    assert_eq!(work.attempt, next, "the attempt after {ending:?}");
    Ok(())
}
