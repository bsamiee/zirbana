use core::{assert_matches, error::Error, fmt::Debug, pin::pin, time::Duration};
use std::io::{self, ErrorKind};
use std::process::Stdio;

use futures::{StreamExt, TryStreamExt, stream};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities, ClientConfig, GetTaskParams, Implementation, ProtocolVersion, ReadResourceRequestParams,
    ResourceContents, TaskPayload, Tool,
};
use rmcp::service::{RoleClient, RunningService, serve_client};
use rmcp::task_manager::DEFAULT_POLL_INTERVAL_MS;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use url::Url;
use uuid::Uuid;
use zirbana::{literal, names::Name, project::Document, reference::LOCAL};
use zirbana_deployment::plan::drift;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::backups::{BackupCreate, BackupList, BackupRemove, BackupRestore, BackupTest};
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::releases::Plan;
use zirbana_deployment::requests::rotation::Rotate;
use zirbana_deployment::requests::telemetry::{Query, Serve};
use zirbana_deployment::requests::{CapturedStream, CapturedText, Declaration, Execution, Interruption, Operation, OperationResult};
use zirbana_deployment::{Failure, FailureClass};
use zirbana_state::Holder;

use super::{CommandOutput, ProcessFifo, ProcessTree, Project, Submission, WITHIN, parse_json};

// --- [FIXTURES] ------------------------------------------------------------------------

fn app() -> Value { json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } } }] }) }

fn production() -> Value { json!({ "environments": [{ "id": "environment:production" }] }) }

fn request(tool: &str, arguments: &Value) -> CallToolRequestParams { CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().unwrap_or_default()) }

fn answered<T: DeserializeOwned>(answer: CallToolResult) -> Result<(Option<bool>, OperationResult<T>), Box<dyn Error>> { Ok((answer.is_error, answer.into_typed()?)) }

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

    async fn call<T: DeserializeOwned>(&self, tool: &str, arguments: &Value) -> Result<(Option<bool>, OperationResult<T>), Box<dyn Error>> {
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

    let web = json!({ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } }, "connection": { "identity": { "sshAgent": {} } } });
    let project = Project::declaring(&json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } } }],
        "environments": [{ "id": "environment:production", "machines": [web] }]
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

#[tokio::test(flavor = "local")]
async fn a_client_can_apply_nothing_unseen_and_misname_nothing_unnoticed() -> Result<(), Box<dyn Error>> {
    fn known<O: Operation>(arguments: Value) -> Result<(String, Value), serde_json::Error> { O::deserialize(&arguments).map(|_| (O::ID.to_owned(), arguments)) }

    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let client = Client::start(&project).await?;
    let database = json!({ "instance": "main", "name": "shop" });
    let requests = [
        ("destroy".to_owned(), json!({ "environment": "production", "apply": true })),
        ("plan".to_owned(), json!({ "environment": "production", "directory": "site" })),
        ("plan".to_owned(), json!({ "environment": "production", "in": { "folder": "site" } })),
        ("apply".to_owned(), json!({ "environment": "production", "app": ["app:web"] })),
        known::<Plan>(json!({ "environment": "production", "out": "backend.ts" }))?,
        known::<Plan>(json!({ "environment": LOCAL, "out": "new.json" }))?,
        known::<BackupRestore>(json!({ "environment": "production", "archive": Uuid::nil() }))?,
        known::<BackupRestore>(json!({ "environment": "production", "resource": "machine:web/bucket:media" }))?,
        known::<BackupRestore>(json!({ "environment": "production", "resource": "bucket:product_images" }))?,
        known::<BackupRestore>(json!({ "environment": "production", "resource": "app:shop/bucket:product-images" }))?,
        known::<BackupRestore>(json!({ "environment": "production", "instance": "main", "database": "shop", "withdraw": true }))?,
        known::<BackupCreate>(json!({ "environment": "production", "resource": "volume:uploads", "database": database }))?,
        known::<BackupList>(json!({ "environment": "production", "sanitized": true, "database": database }))?,
        known::<BackupList>(json!({ "environment": "production", "resource": "volume:uploads", "database": database }))?,
        known::<BackupRemove>(json!({ "environment": "production", "resource": "volume:uploads", "archive": Uuid::nil(), "instance": "main" }))?,
        known::<BackupTest>(json!({ "environment": "production", "resource": "volume:uploads", "instance": "main" }))?,
        known::<BackupTest>(json!({ "live": "app:shop/database:db", "archive": Uuid::nil() }))?,
        known::<Rotate>(json!({ "environment": "production", "addresses": ["instance:main"], "withdraw": true }))?,
        known::<Query>(json!({ "shared": "production", "history": "observations.sqlite3" }))?,
        known::<Query>(json!({ "baseline": "1f0c" }))?,
        known::<Query>(json!({ "deployment": "2a1d", "baseline": "1f0c", "before": 7 }))?,
    ];
    let asking = stream::iter(requests).then(async |(tool, arguments)| {
        let answer = client.call::<Value>(&tool, &arguments).await?;
        let is_refused = matches!(&answer, (Some(true), OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) }));
        let has_effect = fs_err::exists(project.path("evaluated"))? || fs_err::exists(project.path("new.json"))?;
        Ok::<_, Box<dyn Error>>((!is_refused || has_effect).then(|| format!("{tool} {arguments}: {answer:?}")))
    });
    let accepted = asking.try_collect::<Vec<_>>().await?.into_iter().flatten().collect::<Vec<_>>();
    assert!(accepted.is_empty(), "{accepted:#?}");
    let sound = client.call::<Value>(Plan::ID, &json!({ "environment": "production" })).await?;
    assert!(fs_err::exists(project.path("evaluated"))?, "a sound request reaches the definition: {sound:?}");
    Ok(())
}

#[tokio::test(flavor = "local")]
async fn a_saved_plan_replaces_plans_alone_and_is_applied_as_it_was_reviewed() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&production())?;
    let client = Client::start(&project).await?;
    let saving = |out: &str| json!({ "environment": "production", "out": out });
    fs_err::write(project.path("settings.json"), "{}")?;
    for (tool, out, other) in [("plan", "release.json", json!({ "apps": ["app:web"] })), ("destroy", "removal.json", json!({ "parallel": 2 }))] {
        fs_err::File::create(project.path(out))?;
        let (_, overwriting) = client.call::<Value>(tool, &saving("settings.json")).await?;
        assert_matches!(overwriting, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, .. }) }, "{tool}");
        for replaced in ["an empty file", "an earlier plan"] {
            client.completed::<Value>(tool, &saving(out)).await?;
            assert!(parse_json(&fs_err::read_to_string(project.path(out))?)?.is_object(), "{tool} after {replaced}");
        }
        let changed = [json!({ "plan": out }), other].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
        let (_, applied) = client.call::<Value>("apply", &changed).await?;
        assert_matches!(applied, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) }, "{changed}");
    }
    assert_eq!(fs_err::read_to_string(project.path("settings.json"))?, "{}");
    client.completed::<Value>("apply", &json!({ "plan": "release.json" })).await.map(drop)
}

#[tokio::test(flavor = "local")]
async fn every_tool_says_in_the_same_words_where_a_call_works() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let tools = Client::start(&project).await?.connection.list_all_tools().await?;
    let arguments = |tool: &Tool| tool.input_schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
    let shared = tools.iter().find(|tool| tool.name == "down").map(arguments).ok_or("no tool ends what a client holds")?;
    let other = tools.iter().filter(|tool| {
        let own = arguments(tool);
        shared.iter().any(|(name, stated)| own.get(name) != Some(stated))
    });
    assert_eq!(other.map(|tool| &*tool.name).collect::<Vec<_>>(), [""; 0], "tools with an argument of their own in place of one in {shared:?}");
    Ok(())
}

// --- [DEFINITIONS]

#[tokio::test(flavor = "local")]
async fn a_call_brings_its_own_definition_to_a_folder_without_one() -> Result<(), Box<dyn Error>> {
    let definition = Document::new(literal!(Name, "tools"));
    let evaluated = Client::start(&Project::new(&[])?).await?.completed::<Document>(Config::ID, &json!({ "in": { "definition": definition } })).await?;
    assert_eq!(evaluated, definition);
    Ok(())
}

// --- [RUNS]

#[tokio::test(flavor = "local")]
async fn a_new_connection_can_use_the_recovery_call_of_a_detached_run() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize)]
    struct Inspection {
        environment: Name,
        holders: Vec<Holder>,
    }

    let project = Project::new(&[("site/backend.ts", r#"export default { schema: "<version>", backend: "tools", environments: [{ id: "environment:production" }] };"#)])?;
    let _claim = project.claim("production").await?;
    let Submission::Receipt(value) = Client::start(&project).await?.completed("apply", &json!({ "environment": "production", "in": { "directory": "site", "timeout": "5s" }, "detach": true })).await?;
    let observer = Client::start(&project).await?;
    let RunReport { run, status, .. } = observer.completed::<RunReport>("run-follow", &json!({ "environment": value.environment, "id": value.id, "in": { "directory": "site" } })).await?;
    let next = match status {
        RunState::Failed { failure: Failure { next: Some(next), .. } } => next,
        other => return Err(format!("expected a recovery call for {value}, received {other:?}").into()),
    };
    let (_, inspection) = answered::<Inspection>(observer.connection.call_tool(serde_path_to_error::deserialize(json!(next))?).await?)?;
    assert_eq!((run.id, &run.environment), (value.id, &value.environment), "following {value}");
    assert_matches!(&inspection, OperationResult::Completed { result: Inspection { environment, holders } }
        if environment == &value.environment && holders.len() == 1, "{next:?}");
    Ok(())
}

// --- [SESSIONS]

#[tokio::test(flavor = "local")]
async fn what_a_client_starts_in_a_folder_serves_until_the_next_start_or_its_end() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize)]
    struct Dashboard {
        url: Url,
    }

    #[derive(Deserialize)]
    struct Stopped {
        ended: bool,
    }

    let project = Project::new(&[("logs/.keep", "")])?;
    let folder = fs_err::canonicalize(project.path("logs"))?;
    let client = Client::start(&project).await?;
    let address = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
    let start = async || client.completed::<Dashboard>(Serve::ID, &json!({ "in": { "directory": "logs" }, "bind": address, "history": "observations.sqlite3" })).await;
    let end = async || client.completed::<Stopped>("down", &json!({ "in": { "directory": "logs" } })).await.map(|Stopped { ended }| ended);
    let is_reached = async || TcpStream::connect(address).await.is_ok();
    let sessions = async || -> Result<Value, Box<dyn Error>> {
        let read = client.connection.read_resource(ReadResourceRequestParams::new("zirbana://sessions")).await?;
        match read.contents.as_slice() {
            [ResourceContents::TextResourceContents { text, .. }] => Ok(parse_json(text)?),
            other => Err(format!("expected one text, received {other:?}").into()),
        }
    };

    let [first, Dashboard { url }] = [start().await?, start().await?];
    assert_eq!((url.authority(), is_reached().await), (address.to_string().as_str(), true), "{first:?}, then {url}");
    assert_eq!(sessions().await?, json!({ (folder.display().to_string()): { (Serve::ID): { "running": { "url": url } } } }));
    assert_eq!([end().await?, end().await?], [true, false]);
    assert_eq!((is_reached().await, sessions().await?), (false, json!({})), "{url}");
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
