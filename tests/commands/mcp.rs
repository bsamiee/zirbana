use core::{assert_matches, error::Error, fmt::Debug, pin::pin, time::Duration};
use std::io::{self, ErrorKind};
use std::process::Stdio;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities, ClientConfig, GetTaskParams, Implementation, ProtocolVersion, TaskPayload};
use rmcp::service::{RoleClient, RunningService, serve_client};
use rmcp::task_manager::DEFAULT_POLL_INTERVAL_MS;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use rstest::rstest;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::{literal, names::Name, project::Document};
use zirbana_deployment::FailureClass;
use zirbana_deployment::plan::drift;
use zirbana_deployment::releases::runs::{RunHandle, RunReport, RunState};
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::{CapturedStream, CapturedText, Execution, Failure, Interruption, Operation, OperationResult};
use zirbana_state::Holder;

use super::{CommandOutput, ProcessFifo, ProcessTree, Project, WITHIN, parse_json};

// --- [FIXTURES] ------------------------------------------------------------------------

fn app() -> Value { json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } } }] }) }

fn production() -> Value { json!({ "environments": [{ "id": "environment:production" }] }) }

fn request(tool: &str, arguments: &Value) -> CallToolRequestParams { CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().unwrap_or_default()) }

fn answered<T: DeserializeOwned>(answer: CallToolResult) -> Result<(Option<bool>, OperationResult<T, CallToolRequestParams>), Box<dyn Error>> { Ok((answer.is_error, answer.into_typed()?)) }

struct Client {
    server: Child,
    connection: RunningService<RoleClient, ClientConfig>,
}

impl Client {
    async fn start(project: &Project) -> io::Result<Self> { Self::with_capabilities(project, ClientCapabilities::default()).await }

    async fn with_capabilities(project: &Project, capabilities: ClientCapabilities) -> io::Result<Self> {
        let mut server = Command::from(project.engine(&["mcp"])).kill_on_drop(true).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let pipes = server.stdout.take().zip(server.stdin.take()).ok_or(ErrorKind::NotConnected)?;
        let config = ClientConfig::new(capabilities, Implementation::new("agent", "1")).with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
        Ok(Self { server, connection: serve_client(config, pipes).await.map_err(io::Error::other)? })
    }

    async fn call<T: DeserializeOwned>(&self, tool: &str, arguments: &Value) -> Result<(Option<bool>, OperationResult<T, CallToolRequestParams>), Box<dyn Error>> {
        answered(self.connection.call_tool(request(tool, arguments)).await?)
    }

    async fn completed<T: DeserializeOwned>(&self, tool: &str, arguments: &Value) -> Result<T, Box<dyn Error>> {
        match self.call(tool, arguments).await? {
            (_, OperationResult::Completed { result }) => Ok(result),
            (_, OperationResult::Failed { failure }) => Err(failure.message.into()),
        }
    }
}

async fn started(work: impl Future<Output: Debug>, fifo: &ProcessFifo) -> io::Result<ProcessTree> {
    let starting = async {
        tokio::select! {
            ended = work => Err(io::Error::other(format!("ended before its processes started: {ended:?}"))),
            processes = fifo.started() => processes,
        }
    };
    timeout(WITHIN, starting).await?
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PLANS]

#[tokio::test(flavor = "local")]
async fn an_unreachable_machine_leaves_the_same_partial_plan_as_the_command() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize)]
    struct PartialPlan {
        drift: drift::Report,
        #[serde(flatten)]
        plan: Map<String, Value>,
    }

    let project = Project::declaring(&json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } } }],
        "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }] }]
    }))?;
    let printed: PartialPlan = CommandOutput::capture(&mut project.engine(&["plan", "production", "--json"]))?.report(ExitCode::Unavailable)?;
    let answer = Client::start(&project).await?.call::<PartialPlan>("plan", &json!({ "environment": "production" })).await?;
    assert_matches!(
        &answer,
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
#[tokio::test(flavor = "local")]
async fn an_invalid_plan_request_is_refused_before_the_definition_runs(#[case] tool: &str, #[case] arguments: Value) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let answer = Client::start(&project).await?.call::<Value>(tool, &arguments).await?;
    assert_matches!(
        (&answer, fs_err::exists(project.path("evaluated"))?, fs_err::exists(project.path("new.json"))?),
        ((Some(true), OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, .. }) }), false, false)
    );
    Ok(())
}

#[rstest]
#[case::plan("plan")]
#[case::destroy("destroy")]
#[tokio::test(flavor = "local")]
async fn a_plan_can_replace_an_earlier_plan_but_preserves_other_documents(#[case] tool: &str) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&production())?;
    let (settings, out) = (project.path("settings.json"), project.path("release.json"));
    fs_err::write(&settings, "{}")?;
    fs_err::File::create(&out)?;
    let client = Client::start(&project).await?;
    let (_, refused) = client.call::<Value>(tool, &json!({ "environment": "production", "out": "settings.json" })).await?;
    assert_matches!(refused, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, .. }) });
    assert_eq!(fs_err::read_to_string(settings)?, "{}");
    for replaced in ["an empty file", "an earlier plan"] {
        client.completed::<Value>(tool, &json!({ "environment": "production", "out": out })).await?;
        assert!(parse_json(&fs_err::read_to_string(&out)?)?.is_object(), "after {replaced}");
    }
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_saved_plan_takes_no_other_choice_of_apps() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&production())?;
    let client = Client::start(&project).await?;
    client.completed::<Value>("plan", &json!({ "environment": "production", "out": "release.json" })).await?;
    let (_, chosen) = client.call::<Value>("apply", &json!({ "plan": "release.json", "apps": ["app:web"] })).await?;
    assert_matches!(chosen, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) });
    client.completed::<Value>("apply", &json!({ "plan": "release.json" })).await?;
    Ok(())
}

// --- [DEFINITIONS]

#[tokio::test(flavor = "local")]
async fn a_call_brings_its_own_definition_to_a_folder_without_one() -> Result<(), Box<dyn Error>> {
    let definition = Document::new(literal!(Name, "tools"));
    let evaluated = Client::start(&Project::new(&[])?).await?.completed::<Document>(Config::NAME, &json!({ "definition": definition })).await?;
    assert_eq!(evaluated, definition);
    Ok(())
}

// --- [RUNS]

#[tokio::test(flavor = "local")]
async fn a_new_connection_can_use_the_recovery_call_of_a_detached_run() -> Result<(), Box<dyn Error>> {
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

    let project = Project::new(&[("site/backend.ts", r#"export default { schema: "<version>", backend: "tools", environments: [{ id: "environment:production" }] };"#)])?;
    let _claim = project.claim("production").await?;
    let Submission::Receipt(value) = Client::start(&project).await?.completed("apply", &json!({ "environment": "production", "directory": "site", "detach": true })).await?;
    let observer = Client::start(&project).await?;
    let RunReport { run, status, .. } = observer.completed::<RunReport<CallToolRequestParams>>("run-follow", &json!({ "environment": value.environment, "id": value.id, "directory": "site" })).await?;
    let next = match status {
        RunState::Failed { failure: Failure { next: Some(next), .. } } => next,
        other => return Err(format!("expected a recovery call for {value}, received {other:?}").into()),
    };
    let (_, inspection) = answered::<Inspection>(observer.connection.call_tool(next.clone()).await?)?;
    assert_eq!((run.id, &run.environment), (value.id, &value.environment), "following {value}");
    assert_matches!(&inspection, OperationResult::Completed { result: Inspection { environment, holders } }
        if environment == &value.environment && holders.len() == 1, "{next:?}");
    Ok(())
}

// --- [COMMANDS]

#[tokio::test(flavor = "local")]
async fn both_streams_of_a_large_command_fit_the_frame_a_client_reads() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&app())?;
    let [start, end, warning, detail] = core::array::from_fn(|_| Uuid::new_v4());
    let bytes = DEFAULT_MAX_LINE_LENGTH / 4;
    let emit = |first, count, last| format!("printf {first} && head -c {count} /dev/zero && printf {last}");
    let script = format!("({}) >&2 & pid=$!; {} && wait \"$pid\"", emit(warning, bytes + 1, detail), emit(start, bytes, end));
    let Execution { exit_code, signal, interruption, stdout, stderr } = Client::start(&project).await?.completed("exec", &json!({ "program": "app:web", "command": ["sh", "-c", script] })).await?;
    let ends = |CapturedStream { value, omitted_bytes }: CapturedStream| match value {
        CapturedText::Whole(_) => None,
        CapturedText::Ends { first, last } => {
            let [begun, ended] = [first.trim_end_matches('\0'), last.trim_start_matches('\0')].map(|text| Uuid::parse_str(text).ok());
            Some((begun?, first.len() + omitted_bytes + last.len(), ended?))
        }
    };
    let whole = bytes + 2 * uuid::fmt::Hyphenated::LENGTH;
    assert_matches!((exit_code, signal, interruption), (Some(0), None, None), "{script}");
    assert_eq!([stdout, stderr].map(ends), [Some((start, whole, end)), Some((warning, whole + 1, detail))], "{script}");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_client_can_start_work_after_cancellation_and_disconnect_stops_it() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&app())?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::start(&project).await?;
    let work = request("exec", &json!({ "program": "app:web", "command": ["sh", "-c", ProcessFifo::HOLDING] }));
    let cancelled = started(client.connection.call_tool(work.clone()), &fifo).await?;
    timeout(WITHIN, cancelled.ended()).await??;

    let mut call = pin!(client.connection.call_tool(work));
    let abandoned = started(call.as_mut(), &fifo).await?;
    client.connection.cancellation_token().cancel();
    timeout(WITHIN, abandoned.ended()).await??;
    assert!(timeout(WITHIN, client.server.wait()).await??.success());
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_cancelled_task_stops_its_work_and_keeps_what_it_printed() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&app())?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let Client { connection, .. } = &Client::with_capabilities(&project, ClientCapabilities::builder().enable_tasks().build()).await?;
    let input = Uuid::new_v4().to_string();
    let work = request("exec", &json!({ "program": "app:web", "command": ["sh", "-c", format!("cat; {}", ProcessFifo::HOLDING)], "stdin": input }));
    let task = match connection.call_tool_once(work).await? {
        CallToolResponse::Task(created) => created.task,
        other => return Err(format!("expected a task, received {other:?}").into()),
    };
    let processes = timeout(WITHIN, fifo.started()).await??;
    connection.cancel_task(CancelTaskParams::new(&task.task_id)).await?;
    timeout(WITHIN, processes.ended()).await??;
    let polling = async {
        loop {
            let observed = connection.get_task(GetTaskParams::new(&task.task_id)).await?.task;
            match observed.payload {
                TaskPayload::Working => sleep(Duration::from_millis(observed.task.poll_interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS))).await,
                TaskPayload::Completed { result } => break answered::<Execution>(serde_path_to_error::deserialize(Value::Object(result))?),
                outcome => break Err(format!("{outcome:?}").into()),
            }
        }
    };
    assert_matches!(
        &timeout(WITHIN, polling).await??,
        (Some(true), OperationResult::Completed { result: Execution { interruption: Some(Interruption::Cancelled), stdout, .. } })
            if matches!(&stdout.value, CapturedText::Whole(text) if text == &input)
    );
    Ok(())
}
