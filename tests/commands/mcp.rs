use core::time::Duration;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::thread;

use jiff::Timestamp;
use rmcp::{model::TASKS_EXTENSION_ID, transport::async_rw::DEFAULT_MAX_LINE_LENGTH};
use rstest::rstest;
use serde_json::{Value, json};

use super::{CommandOutput, ProcessFifo, Project, parse_json, wait_for_eof};

// --- [FIXTURES] ------------------------------------------------------------------------

const APP: &str = r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }]"#;

const PRODUCTION: &str = r#"environments: [{ id: "environment:production" }]"#;

pub(super) struct Client {
    server: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Client {
    pub(super) fn start(project: &Project) -> io::Result<Self> { Self::with_capabilities(project, &json!({})) }

    fn with_capabilities(project: &Project, capabilities: &Value) -> io::Result<Self> {
        let mut server = project.engine(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let (input, output) = (server.stdin.take().ok_or(ErrorKind::NotConnected)?, server.stdout.take().ok_or(ErrorKind::NotConnected)?);
        let mut client = Self { server, input, output: BufReader::new(output) };
        client.request("initialize", &json!({ "protocolVersion": "2025-11-25", "capabilities": capabilities, "clientInfo": { "name": "agent", "version": "1" } }))?;
        client.notify("notifications/initialized", &json!({}))?;
        Ok(client)
    }

    fn notify(&mut self, method: &str, params: &Value) -> io::Result<()> { writeln!(self.input, "{}", json!({ "jsonrpc": "2.0", "method": method, "params": params })) }

    fn send(&mut self, id: &str, method: &str, params: &Value) -> io::Result<()> { writeln!(self.input, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) }

    fn receive(&mut self) -> io::Result<Value> {
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        parse_json(&line)
    }

    pub(super) fn request(&mut self, method: &str, params: &Value) -> io::Result<Value> {
        self.send(method, method, params)?;
        self.receive()
    }

    fn call(&mut self, tool: &str, arguments: &Value) -> io::Result<Value> { self.request("tools/call", &json!({ "name": tool, "arguments": arguments })) }
}

fn failure(answer: &Value) -> Option<(&str, &str)> {
    let failure = answer.pointer("/result/structuredContent/failure")?;
    Some((failure.get("class")?.as_str()?, failure.get("message")?.as_str()?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::evaluation(&["config", "--json"], "config", json!({ "directory": "web" }))]
#[case::local_plan(&["plan", "--json"], "plan", json!({}))]
#[case::partial_plan(&["plan", "production", "--json"], "plan", json!({ "environment": "production" }))]
#[case::former_engine(&["rebind", "former"], "rebind", json!({ "engine": "former" }))]
#[case::retention(&["telemetry", "retention", "--json"], "telemetry-retention", json!({}))]
#[case::released_claim(&["state", "unlock", "production", "--json"], "state-unlock", json!({ "environment": "production" }))]
#[case::undeclared_environment(&["plan", "staging", "--json"], "plan", json!({ "environment": "staging" }))]
#[case::undeclared_app(&["exec", "app:ghost", "--", "true"], "exec", json!({ "app": "app:ghost", "command": ["true"] }))]
fn a_tool_answers_what_the_command_prints(#[case] arguments: &[&str], #[case] tool: &str, #[case] input: Value) -> io::Result<()> {
    let project = Project::declaring(
        r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }],
        environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }]"#,
    )?;
    let printed = CommandOutput::capture(&mut project.engine(arguments))?;
    let mut client = Client::start(&project)?;
    let answer = client.call(tool, &input)?;
    let status = failure(&answer).map_or(0, |(class, _)| match class {
        "refused" => 65,
        "unavailable" => 69,
        "defect" => 70,
        "retry" => 75,
        "forbidden" => 77,
        _ => -1,
    });
    let told = failure(&answer).map_or_else(String::new, |(_, message)| format!("error: {message}\n"));
    assert_eq!((printed.status, printed.stderr), (Some(status), told), "{answer}");
    let (outcome, path) = if status == 0 { ("completed", "result") } else { ("failed", "failure/partial") };
    assert_eq!(answer.pointer("/result/structuredContent/status").and_then(Value::as_str), Some(outcome));
    let mut value = answer.pointer(&format!("/result/structuredContent/{path}")).cloned().unwrap_or_default();
    let mut stdout = if printed.stdout.is_empty() { Value::Null } else { parse_json(&printed.stdout)? };
    if tool == "plan" && status == 69 {
        for plan in [&mut value, &mut stdout] {
            let observed = plan.pointer_mut("/drift/observedAt").ok_or_else(|| io::Error::other("expected the drift observation time"))?;
            serde_path_to_error::deserialize::<_, Timestamp>(observed.take()).map_err(io::Error::other)?;
        }
    }
    assert_eq!(value, stdout);
    Ok(())
}

#[rstest]
#[case::reads("backup-list", [true, false])]
#[case::saves_a_plan("plan", [false, false])]
#[case::saves_a_way_back("rollback", [false, false])]
#[case::saves_another_run_of_a_task("repeat", [false, false])]
#[case::saves_a_removal("destroy", [false, false])]
#[case::saves_the_removal_of_an_archive("backup-remove", [false, false])]
#[case::adds_an_archive("backup-create", [false, false])]
#[case::ends_the_claim_of_another("state-unlock", [false, true])]
#[case::gives_up_an_engine_with_its_data("rebind", [false, true])]
fn a_tool_says_whether_it_writes_and_whether_it_destroys(#[case] tool: &str, #[case] hints: [bool; 2]) -> io::Result<()> {
    let listed = Client::start(&Project::declaring("")?)?.request("tools/list", &json!({}))?;
    let named = listed.pointer("/result/tools").and_then(Value::as_array).into_iter().flatten().find(|held| held.get("name").and_then(Value::as_str) == Some(tool));
    let stated = ["readOnlyHint", "destructiveHint"].map(|hint| named.and_then(|held| held.get("annotations")?.get(hint)?.as_bool()));
    assert_eq!(stated, hints.map(Some));
    Ok(())
}

#[rstest]
#[case::rollback("rollback", json!({ "environment": "production" }))]
#[case::repeat("repeat", json!({ "task": "app:web/process:migrate", "environment": "production" }))]
#[case::destroy("destroy", json!({ "environment": "production" }))]
#[case::archive("backup-remove", json!({ "environment": "production", "instance": "main", "database": "shop_db", "archive": "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55" }))]
fn a_tool_that_only_plans_cannot_be_told_to_apply(#[case] tool: &str, #[case] mut arguments: Value) -> io::Result<()> {
    let project = Project::declaring(PRODUCTION)?;
    let mut client = Client::start(&project)?;
    let planned = client.call(tool, &arguments)?;
    arguments.as_object_mut().into_iter().for_each(|fields| drop(fields.insert("apply".to_owned(), json!(true))));
    let answer = client.call(tool, &arguments)?;
    let refused = failure(&answer).is_some_and(|(class, message)| class == "refused" && message.contains("apply"));
    assert_eq!((planned.pointer("/result/structuredContent").is_some(), refused, answer.pointer("/result/isError")), (true, true, Some(&json!(true))), "{planned}\n{answer}");
    Ok(())
}

#[rstest]
#[case::plan("plan")]
#[case::destroy("destroy")]
fn a_plan_is_saved_over_nothing_but_a_plan(#[case] tool: &str) -> io::Result<()> {
    let project = Project::declaring(PRODUCTION)?;
    let definition = fs_err::read(project.path("backend.ts"))?;
    [("empty.json", ""), ("settings.json", "{}")].into_iter().try_for_each(|(name, text)| fs_err::write(project.path(name), text))?;
    let mut client = Client::start(&project)?;
    let mut saved = |out: &str| client.call(tool, &json!({ "environment": "production", "out": out })).map(|answer| failure(&answer).map(|(class, _)| class.to_owned()));
    let outcomes = ["backend.ts", "settings.json", "empty.json", "new.json", "new.json"].into_iter().map(&mut saved).collect::<io::Result<Vec<_>>>()?;
    assert_eq!((outcomes, fs_err::read(project.path("backend.ts"))?), (vec![Some("refused".to_owned()), Some("refused".to_owned()), None, None, None], definition));
    Ok(())
}

#[rstest]
#[case::plan("plan", "production", "backend.ts")]
#[case::rollback("rollback", "production", "backend.ts")]
#[case::destroy("destroy", "production", "backend.ts")]
#[case::plan_of_this_checkout("plan", "local", "new.json")]
fn a_file_no_plan_can_be_saved_to_is_refused_before_the_definition_runs(#[case] tool: &str, #[case] environment: &str, #[case] out: &str) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let answer = Client::start(&project)?.call(tool, &json!({ "environment": environment, "out": out }))?;
    let found = ["evaluated", "new.json"].into_iter().map(|name| fs_err::exists(project.path(name))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!((failure(&answer).map(|(class, _)| class), found), (Some("refused"), vec![false; 2]), "{answer}");
    Ok(())
}

#[test]
fn a_saved_plan_takes_no_other_choice_of_apps() -> io::Result<()> {
    let project = Project::declaring(PRODUCTION)?;
    let mut client = Client::start(&project)?;
    client.call("plan", &json!({ "environment": "production", "out": "release.json" }))?;
    let answers = [json!({ "plan": "release.json", "apps": ["app:web"] }), json!({ "plan": "release.json" })].map(|arguments| client.call("apply", &arguments));
    let classes = answers.into_iter().map(|answer| answer.map(|answer| failure(&answer).map(|(class, _)| class.to_owned()))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(classes, [Some("refused".to_owned()), None]);
    Ok(())
}

#[test]
fn output_of_any_bytes_and_length_fits_the_frame_a_client_reads() -> io::Result<()> {
    let project = Project::declaring(APP)?;
    let mut client = Client::start(&project)?;
    let script = "cat; head -c 4000000 /dev/zero & head -c 4000000 /dev/zero >&2; wait; echo end";
    client.send("long", "tools/call", &json!({ "name": "exec", "arguments": { "app": "app:web", "command": ["sh", "-c", script], "stdin": "begin\n" } }))?;
    let mut line = String::new();
    client.output.read_line(&mut line)?;
    let answer = parse_json(&line)?;
    let part = |name: &str| answer.pointer(&format!("/result/structuredContent/result/{name}"));
    let (first, last) = (part("stdout/value/first").and_then(Value::as_str).unwrap_or_default(), part("stdout/value/last").and_then(Value::as_str).unwrap_or_default());
    let omitted = part("stdout/omittedBytes").and_then(Value::as_u64).and_then(|omitted| usize::try_from(omitted).ok()).unwrap_or_default();
    assert_eq!(
        (part("exitCode"), first.starts_with("begin\n"), last.ends_with("end\n"), first.len() + last.len() + omitted, line.len() < DEFAULT_MAX_LINE_LENGTH),
        (Some(&json!(0)), true, true, 4_000_010, true),
        "{} bytes in the frame",
        line.len()
    );
    Ok(())
}

#[rstest]
#[case::by_its_client(true)]
#[case::by_the_end_of_input(false)]
fn a_call_that_ends_stops_its_work(#[case] is_cancelled: bool) -> io::Result<()> {
    let project = Project::declaring(APP)?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::start(&project)?;
    client.send("work", "tools/call", &json!({ "name": "exec", "arguments": { "app": "app:web", "command": ["sh", "-c", ProcessFifo::HOLDING] } }))?;
    let holders = fifo.wait_for_writer()?;
    if is_cancelled {
        client.notify("notifications/cancelled", &json!({ "requestId": "work" }))?;
        wait_for_eof(holders)?;
        client.send("next", "ping", &json!({}))?;
        assert_eq!(client.receive()?.get("id"), Some(&json!("next")), "a cancelled call has no answer, and the server goes on");
    } else {
        drop(client.input);
        wait_for_eof(holders)?;
        assert_eq!(client.server.wait()?.code(), Some(0));
    }
    Ok(())
}

#[test]
fn a_cancelled_task_stops_its_work_and_keeps_what_it_printed() -> io::Result<()> {
    let project = Project::declaring(APP)?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut client = Client::with_capabilities(&project, &json!({ "extensions": { TASKS_EXTENSION_ID: {} } }))?;
    let started = client.call("exec", &json!({ "app": "app:web", "command": ["sh", "-c", format!("echo begun; {}", ProcessFifo::HOLDING)] }))?;
    let task = json!({ "taskId": started.pointer("/result/taskId").or_else(|| started.pointer("/result/task/taskId")).ok_or_else(|| io::Error::other(started.to_string()))? });
    let holders = fifo.wait_for_writer()?;
    client.request("tasks/cancel", &task)?;
    wait_for_eof(holders)?;
    let ended = until_ended(&mut client, &task)?;
    let part = |name: &str| ended.pointer(&format!("/result/result/structuredContent/result/{name}"));
    assert_eq!((part("interruption"), part("stdout/value")), (Some(&json!("cancelled")), Some(&json!("begun\n"))), "{ended}");
    Ok(())
}

fn until_ended(client: &mut Client, task: &Value) -> io::Result<Value> {
    loop {
        let seen = client.request("tasks/get", task)?;
        if seen.pointer("/result/status") != Some(&json!("working")) {
            break Ok(seen);
        }
        thread::sleep(Duration::from_millis(seen.pointer("/result/pollIntervalMs").and_then(Value::as_u64).unwrap_or(1_000)));
    }
}
