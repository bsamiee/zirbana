use core::{assert_matches, error::Error, time::Duration};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::fd::AsFd;
use std::process::{Child, ChildStdout, Stdio};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, CreateTaskResult, GetTaskResult, JsonRpcMessage, JsonRpcResponse, ProtocolVersion, RequestId, TASKS_EXTENSION_ID, TaskAckResult, TaskPayload,
};
use rmcp::task_manager::DEFAULT_POLL_INTERVAL_MS;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use rstest::rstest;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use tokio::io::AsyncBufReadExt;
use tokio::net::unix::pipe::Receiver;
use tokio::time::{interval, timeout};
use zirbana::names::Name;
use zirbana_deployment::requests::{CapturedStream, CapturedText, Execution, Failure, Interruption, OperationResult};
use zirbana_deployment::runs::{RunHandle, RunReport, RunState};
use zirbana_deployment::{FailureClass, drift};
use zirbana_state::Holder;

use super::{CommandOutput, ProcessFifo, Project, wait_for_eof};

// --- [FIXTURES] ------------------------------------------------------------------------

const APP: &str = r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }]"#;

const PRODUCTION: &str = r#"environments: [{ id: "environment:production" }]"#;

struct Client {
    server: Child,
    output: BufReader<ChildStdout>,
}

impl Drop for Client {
    fn drop(&mut self) { drop(self.server.wait()); }
}

impl Client {
    fn start(project: &Project) -> io::Result<Self> { Self::with_capabilities(project, &json!({})) }

    fn with_capabilities(project: &Project, capabilities: &Value) -> io::Result<Self> {
        let mut server = project.engine(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let output = BufReader::new(server.stdout.take().ok_or(ErrorKind::NotConnected)?);
        let mut client = Self { server, output };
        let params = json!({ "protocolVersion": ProtocolVersion::LATEST_WITH_INITIALIZE, "capabilities": capabilities, "clientInfo": { "name": "agent", "version": "1" } });
        client.request::<Value>("initialize", &params)?;
        client.send(None, "notifications/initialized", &json!({}))?;
        Ok(client)
    }

    fn send(&mut self, id: Option<&str>, method: &str, params: &Value) -> io::Result<()> {
        let body = json!({ "method": method, "params": params });
        let message: JsonRpcMessage<Value, (), Value> = match id {
            Some(id) => JsonRpcMessage::request(body, RequestId::String(id.into())),
            None => JsonRpcMessage::notification(body),
        };
        let input = self.server.stdin.as_mut().ok_or(ErrorKind::NotConnected)?;
        serde_json::to_writer(&mut *input, &message)?;
        writeln!(input)
    }

    fn request<T: DeserializeOwned>(&mut self, method: &str, params: &Value) -> io::Result<T> {
        self.send(Some(method), method, params)?;
        let mut frame = String::new();
        self.output.read_line(&mut frame)?;
        Self::response(method, &frame)
    }

    fn response<T: DeserializeOwned>(method: &str, frame: &str) -> io::Result<T> {
        assert!(frame.len() <= DEFAULT_MAX_LINE_LENGTH, "{method} used {} bytes", frame.len());
        let mut frame = serde_json::Deserializer::from_str(frame);
        let response: JsonRpcResponse<T> = serde_path_to_error::deserialize(&mut frame).map_err(io::Error::other)?;
        frame.end()?;
        assert_eq!(response.id, RequestId::String(method.into()), "unexpected response to {method}");
        Ok(response.result)
    }

    fn call(&mut self, tool: &str, arguments: &Value) -> io::Result<CallToolResult> { self.request("tools/call", &json!({ "name": tool, "arguments": arguments })) }

    fn completed<T: DeserializeOwned>(&mut self, tool: &str, arguments: &Value) -> Result<T, Box<dyn Error>> {
        match self.call(tool, arguments)?.into_typed::<OperationResult<T, CallToolRequestParams>>()? {
            OperationResult::Completed { result } => Ok(result),
            OperationResult::Failed { failure } => Err(failure.message.into()),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PLANS]

#[test]
fn an_unreachable_machine_leaves_the_same_partial_plan_as_the_command() -> io::Result<()> {
    #[derive(Debug, Deserialize)]
    struct PartialPlan {
        drift: drift::Report,
        #[serde(flatten)]
        plan: Map<String, Value>,
    }

    let project = Project::declaring(
        r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }],
        environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }]"#,
    )?;
    let printed: PartialPlan = CommandOutput::capture(&mut project.engine(&["plan", "production", "--json"]))?.report(ExitCode::Unavailable)?;
    let answer = Client::start(&project)?.call("plan", &json!({ "environment": "production" }))?;
    assert_matches!(
        &(answer.is_error, answer.into_typed::<OperationResult<PartialPlan, CallToolRequestParams>>()?),
        (Some(true), OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Unavailable, partial: Some(partial), .. }) })
            if partial.plan == printed.plan && partial.drift.unread == printed.drift.unread && partial.drift.differences == printed.drift.differences
    );
    Ok(())
}

#[rstest]
#[case::rollback("rollback", json!({ "environment": "production", "apply": true }))]
#[case::repeat("repeat", json!({ "task": "app:web/process:migrate", "environment": "production", "apply": true }))]
#[case::destroy("destroy", json!({ "environment": "production", "apply": true }))]
#[case::archive("backup-remove", json!({ "environment": "production", "instance": "main", "database": "shop_db", "archive": "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55", "apply": true }))]
#[case::overwrite("plan", json!({ "environment": "production", "out": "backend.ts" }))]
#[case::local("plan", json!({ "environment": "local", "out": "new.json" }))]
fn an_invalid_plan_request_is_refused_before_the_definition_runs(#[case] tool: &str, #[case] arguments: Value) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let answer = Client::start(&project)?.call(tool, &arguments)?;
    assert_matches!(
        (answer.is_error, answer.into_typed::<OperationResult<Value, CallToolRequestParams>>()?, fs_err::exists(project.path("evaluated"))?, fs_err::exists(project.path("new.json"))?),
        (Some(true), OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, .. }) }, false, false)
    );
    Ok(())
}

#[rstest]
#[case::plan("plan")]
#[case::destroy("destroy")]
fn a_plan_can_replace_an_earlier_plan_but_preserves_other_documents(#[case] tool: &str) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(PRODUCTION)?;
    let settings = project.path("settings.json");
    fs_err::write(&settings, "{}")?;
    let original = fs_err::read(&settings)?;
    let mut client = Client::start(&project)?;
    let answer = client.call(tool, &json!({ "environment": "production", "out": "settings.json" }))?;
    assert_matches!(answer.into_typed::<OperationResult<Value, CallToolRequestParams>>()?, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, .. }) });
    let out = project.path("release.json");
    fs_err::File::create(&out)?;
    let arguments = json!({ "environment": "production", "out": out });
    client.completed::<Value>(tool, &arguments)?;
    assert!(fs_err::metadata(&out)?.len() > 0);
    client.completed::<Value>(tool, &arguments)?;
    assert_eq!(fs_err::read(settings)?, original);
    Ok(())
}

#[test]
fn a_saved_plan_takes_no_other_choice_of_apps() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(PRODUCTION)?;
    let mut client = Client::start(&project)?;
    client.completed::<Value>("plan", &json!({ "environment": "production", "out": "release.json" }))?;
    let override_apps = client.call("apply", &json!({ "plan": "release.json", "apps": ["app:web"] }))?;
    assert_matches!(override_apps.into_typed::<OperationResult<Value, CallToolRequestParams>>()?, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) });
    client.completed::<Value>("apply", &json!({ "plan": "release.json" }))?;
    Ok(())
}

// --- [RUNS]

#[test]
fn a_new_connection_can_use_the_recovery_call_of_a_detached_run() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    #[serde(tag = "kind", content = "value", rename_all = "camelCase")]
    enum Submission {
        Receipt(RunHandle),
    }

    #[derive(Debug, Deserialize)]
    struct Inspection {
        environment: Name,
        holders: Vec<Holder>,
    }

    let project = Project::declaring(PRODUCTION)?;
    fs_err::rename(project.path("backend.ts"), project.path("site/backend.ts"))?;
    let _claim = project.claim("production")?;
    let Submission::Receipt(value) = Client::start(&project)?.completed("apply", &json!({ "environment": "production", "directory": "site", "detach": true }))?;
    let mut observer = Client::start(&project)?;
    let RunReport { run, status, .. } = observer.completed::<RunReport<CallToolRequestParams>>("run-follow", &json!({ "environment": value.environment, "id": value.id, "directory": "site" }))?;
    let next = match status {
        RunState::Failed { failure: Failure { next: Some(next), .. } } => next,
        other => return Err(format!("expected a recovery call for {value}, received {other:?}").into()),
    };
    let inspection = observer.request::<CallToolResult>("tools/call", &json!(next))?.into_typed::<OperationResult<Inspection, CallToolRequestParams>>()?;
    assert_eq!((run.id, &run.environment), (value.id, &value.environment), "following {value}");
    assert_matches!(&inspection, OperationResult::Completed { result: Inspection { environment, holders } }
        if environment == &value.environment && holders.len() == 1, "{next:?}");
    Ok(())
}

// --- [COMMANDS]

#[test]
fn both_streams_of_a_large_command_fit_the_frame_a_client_reads() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(APP)?;
    let [start, end, warning, detail] = core::array::from_fn(|_| uuid::Uuid::new_v4());
    let bytes = DEFAULT_MAX_LINE_LENGTH / 4;
    let emit = |first, count, last| format!("printf {first} && head -c {count} /dev/zero && printf {last}");
    let script = format!("({}) >&2 & pid=$!; {} && wait \"$pid\"", emit(warning, bytes + 1, detail), emit(start, bytes, end));
    let Execution { exit_code, signal, interruption, stdout, stderr } = Client::start(&project)?.completed("exec", &json!({ "app": "app:web", "command": ["sh", "-c", script] }))?;
    let retained = |stream: CapturedStream| match stream.value {
        CapturedText::Whole(_) => None,
        CapturedText::Ends { first, last } => {
            let begin = uuid::Uuid::parse_str(first.trim_end_matches('\0')).ok()?;
            let tail = uuid::Uuid::parse_str(last.trim_start_matches('\0')).ok()?;
            Some((begin, first.len(), stream.omitted_bytes, last.len(), tail))
        }
    };
    let limit = 256 * 1024;
    let omitted = bytes + 2 * uuid::fmt::Hyphenated::LENGTH - 2 * limit;
    assert_matches!((exit_code, signal, interruption), (Some(0), None, None), "{script}");
    assert_eq!([stdout, stderr].map(retained), [Some((start, limit, omitted, limit, end)), Some((warning, limit, omitted + 1, limit, detail))], "{script}");
    Ok(())
}

#[test]
fn a_client_can_start_work_after_cancellation_and_disconnect_stops_it() -> io::Result<()> {
    let project = Project::declaring(APP)?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::start(&project)?;
    let work = json!({ "name": "exec", "arguments": { "app": "app:web", "command": ["sh", "-c", ProcessFifo::HOLDING] } });
    client.send(Some("first"), "tools/call", &work)?;
    let first = fifo.wait_for_writer()?;
    client.send(None, "notifications/cancelled", &json!({ "requestId": "first" }))?;
    wait_for_eof(first)?;
    client.request::<Value>("ping", &json!({}))?;
    client.send(Some("second"), "tools/call", &work)?;
    let second = fifo.wait_for_writer()?;
    drop(client.server.stdin.take());
    wait_for_eof(second)?;
    assert!(client.server.wait()?.success());
    Ok(())
}

#[tokio::test]
async fn a_cancelled_task_stops_its_work_and_keeps_what_it_printed() -> io::Result<()> {
    let project = Project::declaring(APP)?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::with_capabilities(&project, &json!({ "extensions": { TASKS_EXTENSION_ID: {} } }))?;
    let input = uuid::Uuid::new_v4().to_string();
    let arguments = json!({ "app": "app:web", "command": ["sh", "-c", format!("cat; {}", ProcessFifo::HOLDING)], "stdin": input });
    let started = client.request::<CreateTaskResult>("tools/call", &json!({ "name": "exec", "arguments": arguments }))?;
    let task = json!({ "taskId": started.task.task_id });
    let holders = fifo.wait_for_writer()?;
    client.request::<TaskAckResult>("tasks/cancel", &task)?;
    wait_for_eof(holders)?;
    let mut output = tokio::io::BufReader::new(Receiver::from_owned_fd(client.output.get_ref().as_fd().try_clone_to_owned()?)?);
    let cadence = |milliseconds: Option<u64>| Duration::from_millis(milliseconds.unwrap_or(DEFAULT_POLL_INTERVAL_MS));
    let mut polls = interval(cadence(started.task.poll_interval_ms));
    let answer: CallToolResult = timeout(ProcessFifo::TIMEOUT, async {
        let mut frame = String::new();
        let method = "tasks/get";
        loop {
            polls.tick().await;
            client.send(Some(method), method, &task)?;
            frame.clear();
            output.read_line(&mut frame).await?;
            let observed = Client::response::<GetTaskResult>(method, &frame)?.task;
            match observed.payload {
                TaskPayload::Working => polls.reset_after(cadence(observed.task.poll_interval_ms)),
                TaskPayload::Completed { result } => return serde_path_to_error::deserialize(Value::Object(result)).map_err(io::Error::other),
                outcome => return Err(io::Error::other(format!("{outcome:?}"))),
            }
        }
    })
    .await
    .inspect_err(|_| drop(client.server.kill()))??;
    assert_matches!(
        &(answer.is_error, answer.into_typed::<OperationResult<Execution, CallToolRequestParams>>()?),
        (Some(true), OperationResult::Completed { result: Execution { interruption: Some(Interruption::Cancelled), stdout, .. } })
            if matches!(&stdout.value, CapturedText::Whole(text) if text == &input)
    );
    Ok(())
}
