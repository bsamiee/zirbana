use core::{assert_matches, fmt::Debug, pin::pin, time::Duration};
use std::process::Stdio;

use futures::{StreamExt, TryStreamExt, stream};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities, ClientConfig, GetTaskParams, Implementation, ProtocolVersion, ReadResourceRequestParams,
    ResourceContents, TaskPayload,
};
use rmcp::service::{RoleClient, RunningService, serve_client};
use rmcp::task_manager::DEFAULT_POLL_INTERVAL_MS;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use url::Url;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::LOCAL;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, app, backend, environment, node};
use zirbana_deployment::inspection::Inspection;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::backups::{BackupRemove, BackupRestore, BackupTest};
use zirbana_deployment::requests::environments::Rotate;
use zirbana_deployment::requests::releases::{Apply, Destroy, FollowRun, Plan};
use zirbana_deployment::requests::telemetry::{Dashboard, Query, Serve};
use zirbana_deployment::requests::{CapturedStream, CapturedText, Execution, Interruption, Operation, OperationResult};
use zirbana_deployment::{Failure, FailureClass, RunHandle};

use super::{Invocation, ProcessFifo, ProcessTree, Project, Variant, WITHIN, failure, module};

// --- [TYPES] ---------------------------------------------------------------------------

struct Client {
    server: Child,
    connection: RunningService<RoleClient, ClientConfig>,
}

impl Client {
    async fn start(command: &mut Command, capabilities: ClientCapabilities) -> Outcome<Self> {
        let mut server = command.stdin(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let pipes = server.stdout.take().zip(server.stdin.take()).ok_or("the server opened no streams")?;
        let config = ClientConfig::new(capabilities, Implementation::new("agent", "1")).with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
        Ok(Self { server, connection: serve_client(config, pipes).await? })
    }

    async fn of(project: &Project) -> Outcome<Self> { Self::start(&mut project.engine(&["mcp"]), ClientCapabilities::default()).await }

    async fn call<T: DeserializeOwned>(&self, tool: &str, arguments: &Value) -> Outcome<OperationResult<T>> { answered(self.connection.call_tool(request(tool, arguments)).await?) }

    async fn begin(&self, work: CallToolRequestParams) -> Outcome<String> {
        match self.connection.call_tool_once(work).await? {
            CallToolResponse::Task(created) => Ok(created.task.task_id),
            other => Err(format!("expected a task, received {other:?}").into()),
        }
    }

    async fn cancelled(&self, task: &str) -> Outcome<CallToolResult> {
        self.connection.cancel_task(CancelTaskParams::new(task)).await?;
        let polling = async {
            loop {
                let observed = self.connection.get_task(GetTaskParams::new(task)).await?.task;
                match observed.payload {
                    TaskPayload::Working => sleep(Duration::from_millis(observed.task.poll_interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS))).await,
                    TaskPayload::Completed { result } => break Ok(serde_path_to_error::deserialize(Value::Object(result))?),
                    outcome => break Outcome::Err(format!("{outcome:?}").into()),
                }
            }
        };
        timeout(WITHIN, polling).await?
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request(tool: &str, arguments: &Value) -> CallToolRequestParams { CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().unwrap_or_default()) }

fn answered<T: DeserializeOwned>(answer: CallToolResult) -> Outcome<OperationResult<T>> {
    let is_error = answer.is_error == Some(true);
    let result = answer.into_typed()?;
    (is_error || matches!(result, OperationResult::Completed { .. })).ok_or("the server names a failure no error")?;
    Ok(result)
}

async fn started(work: impl Future<Output: Debug>, fifo: &ProcessFifo) -> Outcome<ProcessTree> {
    let starting = async {
        tokio::select! {
            ended = work => Err(format!("ended before its processes started: {ended:?}").into()),
            processes = fifo.started() => Ok(processes?),
        }
    };
    timeout(WITHIN, starting).await?
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn web() -> Backend { backend("tools").apps(app("web", node("./web"))) }
fn production() -> Backend { backend("tools").environments(environment("production")) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PLANS]

#[tokio::test(flavor = "local")]
async fn a_client_can_apply_nothing_unseen_and_misname_nothing_unnoticed() -> Outcome {
    fn known<O: Operation>(arguments: Value) -> Result<(&'static str, Value), serde_json::Error> { O::deserialize(&arguments).map(|_| (O::ID, arguments)) }

    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let client = Client::of(&project).await?;
    let requests = [
        (Destroy::ID, json!({ "environment": "production", "apply": true })),
        (Plan::ID, json!({ "environment": "production", "directory": "site" })),
        (Plan::ID, json!({ "environment": "production", "in": { "folder": "site" } })),
        (Apply::ID, json!({ "environment": "production", "app": ["app:web"] })),
        known::<Plan>(json!({ "environment": "production", "apps": [], "out": "backend.ts" }))?,
        known::<Plan>(json!({ "environment": LOCAL, "apps": [], "out": "new.json" }))?,
        (BackupRestore::ID, json!({ "environment": "production", "archive": Uuid::nil() })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "machine:web/bucket:media" })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "bucket:product_images" })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "app:shop/bucket:product-images" })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "main/shop", "withdraw": true })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "volume:uploads", "at": "2026-12-24T03:00:00Z" })),
        (BackupRemove::ID, json!({ "environment": "production", "data": "volume:uploads" })),
        (BackupRestore::ID, json!({ "environment": "production", "data": "main", "timeline": 2 })),
        (BackupRestore::ID, json!({ "environment": "production", "withdraw": true, "unsent": ["mail"] })),
        (BackupTest::ID, json!({ "environment": "production" })),
        (BackupTest::ID, json!({ "environment": LOCAL, "source": { "live": "app:shop/database:db", "archived": { "data": "main/shop" } } })),
        (BackupTest::ID, json!({ "environment": "production", "source": { "instant": { "data": "main/shop", "timeline": 2 } } })),
        (Rotate::ID, json!({ "environment": "production", "course": { "renew": ["instance:main"], "withdraw": null } })),
        (Query::ID, json!({ "source": { "shared": "production", "history": "observations.sqlite3" } })),
        known::<Query>(json!({ "baseline": "1f0c", "attributes": [] }))?,
        known::<Query>(json!({ "deployment": "2a1d", "baseline": "1f0c", "before": 7, "attributes": [] }))?,
    ];
    let asking = stream::iter(requests).then(async |(tool, arguments)| {
        let answer = client.call::<Value>(tool, &arguments).await?;
        let is_refused = matches!(&answer, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) });
        let has_effect = fs_err::exists(project.path("evaluated"))? || fs_err::exists(project.path("new.json"))?;
        Outcome::Ok((!is_refused || has_effect).then(|| format!("{tool} {arguments}: {answer:?}")))
    });
    let accepted = asking.try_filter_map(async |request| Ok(request)).try_collect::<Vec<_>>().await?;
    assert_eq!(accepted, [""; 0]);
    let sound = client.call::<Value>(Plan::ID, &json!({ "environment": "production" })).await?;
    assert!(fs_err::exists(project.path("evaluated"))?, "a sound request reaches the definition: {sound:?}");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_saved_plan_replaces_plans_alone_and_is_applied_as_it_was_reviewed() -> Outcome {
    let project = Project::declaring(&production())?;
    let client = Client::of(&project).await?;
    let saving = async |tool: &str, out: &str| client.call::<Value>(tool, &json!({ "environment": "production", "out": out })).await;
    project.write("settings.json", "{}")?;
    let changing = [(Plan::ID, "release.json", json!({ "plan": "release.json", "apps": ["app:web"] })), (Destroy::ID, "removal.json", json!({ "plan": "removal.json", "environment": "production" }))];
    for (tool, out, changed) in changing {
        project.write(out, "")?;
        assert_eq!(failure(saving(tool, "settings.json").await?)?.class, FailureClass::Refused, "{tool}");
        for replaced in ["an empty file", "an earlier plan"] {
            saving(tool, out).await?.into_result()?;
            assert!(read::<Value>(&fs_err::read(project.path(out))?)?.is_object(), "{tool} after {replaced}");
        }
        let refused = failure(client.call::<Value>(Apply::ID, &changed).await?)?;
        assert_matches!((refused.class, &refused.run), (FailureClass::Refused, None), "{changed}");
    }
    assert_eq!(fs_err::read_to_string(project.path("settings.json"))?, "{}");
    client.call::<Value>(Apply::ID, &json!({ "plan": "release.json" })).await?.into_result()?;
    Ok(())
}

// --- [RUNS]

#[tokio::test(flavor = "local")]
async fn a_client_in_another_folder_can_use_the_recovery_call_of_a_detached_run() -> Outcome {
    let project = Project::new(&[("site/backend.ts", &module(&production())?)])?;
    let _claim = project.claim("production").await?;
    let detached = json!({ "environment": "production", "in": { "directory": "site", "timeout": "5s" }, "submission": "detach" });
    let Variant { value: run } = Client::of(&project).await?.call::<Variant<RunHandle>>(Apply::ID, &detached).await?.into_result()?;
    let observer = Client::start(&mut project.at_home(&["mcp"]), ClientCapabilities::default()).await?;
    let following = json!({ "environment": run.environment, "id": run.id, "in": { "directory": project.path("site") } });
    let followed = observer.call::<RunReport>(FollowRun::ID, &following).await?.into_result()?;
    let RunState::Failed { failure: Failure { next: Some(next), .. } } = followed.status else { return Err(format!("no recovery call for {run} in {followed:?}").into()) };
    let inspection = answered::<Inspection>(observer.connection.call_tool(serde_path_to_error::deserialize(json!(next))?).await?)?.into_result()?;
    assert_eq!((followed.run.id, &followed.run.environment, &inspection.environment, inspection.holders.len()), (run.id, &run.environment, &run.environment, 1), "{next}");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_release_ends_with_the_call_that_waits_for_it_and_a_detached_one_outlives_its_client() -> Outcome {
    let project = Project::declaring(&production())?;
    let claim = project.claim("production").await?;
    let follow = async |run: RunHandle| project.engine(&["run", "follow", &run.id.to_string(), "production"]).answer::<RunReport>().await;
    let client = Client::start(&mut project.engine(&["mcp"]), ClientCapabilities::builder().enable_tasks().build()).await?;
    let waiting = client.begin(request(Apply::ID, &json!({ "environment": "production" }))).await?;
    let cancelled = failure(answered::<Value>(client.cancelled(&waiting).await?)?)?;
    let ended = follow(cancelled.run.ok_or("the cancelled call names no run")?).await?;
    assert_matches!((cancelled.cancelled, &ended.status), (true, RunState::Cancelled { .. }), "{ended:?}");

    let mut client = Client::of(&project).await?;
    let Variant { value: run } = client.call::<Variant<RunHandle>>(Apply::ID, &json!({ "environment": "production", "submission": "detach" })).await?.into_result()?;
    client.connection.cancellation_token().cancel();
    timeout(WITHIN, client.server.wait()).await??.exit_ok()?;
    claim.release().await?;
    let released = follow(run).await?;
    assert_matches!(released.status, RunState::Succeeded { .. }, "{released:?}");
    Ok(())
}

// --- [SESSIONS]

#[tokio::test(flavor = "local")]
async fn what_a_client_starts_in_a_folder_serves_until_the_next_start_or_its_end() -> Outcome {
    let project = Project::new(&[("logs/.keep", "")])?;
    let folder = fs_err::canonicalize(project.path("logs"))?;
    let client = Client::of(&project).await?;
    let start = async || -> Outcome<Dashboard> {
        Ok(client.call::<Dashboard>(Serve::ID, &json!({ "in": { "directory": "logs" }, "bind": "127.0.0.1:0", "history": "observations.sqlite3" })).await?.into_result()?)
    };
    let end = async || -> Outcome<Value> { Ok(client.call::<Value>("down", &json!({ "in": { "directory": "logs" } })).await?.into_result()?) };
    let is_reached = async |url: &Url| Outcome::Ok(TcpStream::connect(url.socket_addrs(|| None)?.as_slice()).await.is_ok());
    let sessions = async || {
        let resource = client.connection.read_resource(ReadResourceRequestParams::new("zirbana://sessions")).await?;
        match resource.contents.as_slice() {
            [ResourceContents::TextResourceContents { text, .. }] => Ok(read::<Value>(text.as_bytes())?),
            other => Outcome::Err(format!("expected one text, received {other:?}").into()),
        }
    };

    let [Dashboard { url: former }, Dashboard { url }] = [start().await?, start().await?];
    assert_eq!((is_reached(&former).await?, is_reached(&url).await?), (false, true), "{former}, then {url}");
    assert_eq!(sessions().await?, json!({ (folder.display().to_string()): { (Serve::ID): { "running": { "url": url } } } }));
    assert_eq!([end().await?, end().await?], [true, false].map(|ended| json!({ "ended": ended })));
    assert_eq!((is_reached(&url).await?, sessions().await?), (false, json!({})), "{url}");
    Ok(())
}

// --- [COMMANDS]

#[tokio::test(flavor = "local")]
async fn both_streams_and_the_status_of_a_large_command_fit_the_frame_a_client_reads() -> Outcome {
    let project = Project::declaring(&web())?;
    let [start, end, warning, detail] = core::array::from_fn(|_| Uuid::new_v4());
    let (bytes, status) = (DEFAULT_MAX_LINE_LENGTH / 4, u8::from(ExitCode::TempFail));
    let emit = |first, count, last| format!("printf {first} && head -c {count} /dev/zero && printf {last}");
    let script = format!("({}) >&2 & pid=$!; {} && wait \"$pid\"; exit {status}", emit(warning, bytes + 1, detail), emit(start, bytes, end));
    let answer = Client::of(&project).await?.call("exec", &json!({ "program": "app:web", "command": ["sh", "-c", script] })).await?;
    let Execution { exit_code, signal, interruption, stdout, stderr } = answer.into_result()?;
    let ends = |CapturedStream { value, omitted_bytes }: CapturedStream| match value {
        CapturedText::Whole(_) => None,
        CapturedText::Ends { first, last } => {
            let [begun, ended] = [first.trim_end_matches('\0'), last.trim_start_matches('\0')].map(|text| Uuid::parse_str(text).ok());
            Some((begun?, first.len() + omitted_bytes + last.len(), ended?))
        }
    };
    let whole = bytes + 2 * uuid::fmt::Hyphenated::LENGTH;
    assert_matches!((exit_code, signal, interruption), (Some(code), None, None) if code == u32::from(status), "{script}");
    assert_eq!([stdout, stderr].map(ends), [Some((start, whole, end)), Some((warning, whole + 1, detail))], "{script}");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_client_can_start_work_after_cancellation_and_disconnect_stops_it() -> Outcome {
    let project = Project::declaring(&web())?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::of(&project).await?;
    let work = request("exec", &json!({ "program": "app:web", "command": ["sh", "-c", ProcessFifo::HOLDING] }));
    started(client.connection.call_tool(work.clone()), &fifo).await?.ended().await?;

    let mut call = pin!(client.connection.call_tool(work));
    let abandoned = started(call.as_mut(), &fifo).await?;
    client.connection.cancellation_token().cancel();
    abandoned.ended().await?;
    Ok(timeout(WITHIN, client.server.wait()).await??.exit_ok()?)
}

#[tokio::test(flavor = "local")]
async fn a_cancelled_task_stops_its_work_and_keeps_what_it_printed() -> Outcome {
    let project = Project::declaring(&web())?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let client = Client::start(&mut project.engine(&["mcp"]), ClientCapabilities::builder().enable_tasks().build()).await?;
    let input = Uuid::new_v4().to_string();
    let work = request("exec", &json!({ "program": "app:web", "command": ["sh", "-c", format!("cat; {}", ProcessFifo::HOLDING)], "stdin": input }));
    let task = client.begin(work).await?;
    let processes = timeout(WITHIN, fifo.started()).await??;
    let ended = client.cancelled(&task).await?;
    processes.ended().await?;
    assert_eq!(ended.is_error, Some(true), "{ended:?}");
    let Execution { interruption, stdout, .. } = answered(ended)?.into_result()?;
    assert_matches!((interruption, &stdout.value), (Some(Interruption::Cancelled), CapturedText::Whole(text)) if *text == input, "{stdout:?}");
    Ok(())
}
