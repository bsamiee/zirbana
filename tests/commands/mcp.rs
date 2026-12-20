use core::assert_matches;
use core::future::pending;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{ChildStdin, Stdio};

use jiff::Timestamp;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::error::{Cancel, DeploymentError};
use zirbana_deployment::host::Run;

use super::{Process, Project, bounded, until};

const DEFINITION: &str = r#"export default {
    schema: "<version>", backend: "agent",
    apps: [{ id: "app:web", source: { node: { folder: "./web" } }, settings: { greeting: { setting: "from declaration" } } }]
};"#;

struct Client {
    input: ChildStdin,
    output: BufReader<UnixStream>,
    process: Process,
}

impl Client {
    fn start(root: &Project) -> io::Result<Self> {
        let (read, write) = UnixStream::pair()?;
        let output = BufReader::new(bounded(read)?);
        let mut process = Process::start(root.command().arg("mcp").stdin(Stdio::piped()).stdout(OwnedFd::from(write)), None)?;
        let input = process.child.stdin.take().ok_or(ErrorKind::NotConnected)?;
        let mut client = Self { input, output, process };
        let hello = client.request(
            "hello",
            "initialize",
            json!({
                "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "stdio-consumer", "version": "1"}
            }),
        )?;
        assert_eq!(hello.pointer("/result/protocolVersion"), Some(&json!("2025-11-25")), "{hello}");
        assert_eq!(hello.pointer("/result/serverInfo/name"), Some(&json!("zirbana")), "{hello}");
        assert!(hello.pointer("/result/capabilities/tools").is_some_and(Value::is_object), "{hello}");
        client.send(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?;
        Ok(client)
    }

    fn send(&mut self, frame: &Value) -> io::Result<()> { writeln!(self.input, "{frame}") }

    fn receive(&mut self) -> io::Result<Value> {
        let mut frame = String::new();
        match self.output.read_line(&mut frame)? {
            0 => Err(ErrorKind::UnexpectedEof.into()),
            _ => Ok(serde_json::from_str(&frame)?),
        }
    }

    fn request(&mut self, id: &str, method: &str, params: Value) -> io::Result<Value> {
        self.send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        let reply = self.receive()?;
        assert_eq!((reply.get("jsonrpc"), reply.get("id")), (Some(&json!("2.0")), Some(&json!(id))), "{reply}");
        Ok(reply)
    }

    fn close(self) -> io::Result<()> {
        let Self { input, output: _, mut process } = self;
        drop(input);
        let ended = process.output()?;
        assert_eq!(ExitCode::try_from(ended.status), Ok(ExitCode::Ok), "{}", String::from_utf8_lossy(&ended.stderr));
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[test]
fn tools_advertise_cli_arguments_and_preserve_argv_input_and_exit_status() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let mut client = Client::start(&root)?;
    let listing = client.request("catalog", "tools/list", json!({}))?;
    let tools = listing.pointer("/result/tools").and_then(Value::as_array).ok_or(ErrorKind::InvalidData)?;
    let tool = |name: &str| tools.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(name));
    let exec = tool("exec").ok_or_else(|| io::Error::other(format!("exec missing from {listing}")))?;
    assert_eq!(
        ["/inputSchema/type", "/inputSchema/properties/app/type", "/inputSchema/properties/command/items/type", "/inputSchema/properties/stdin/type", "/inputSchema/additionalProperties"]
            .map(|path| exec.pointer(path)),
        [Some(&json!("object")), Some(&json!("string")), Some(&json!("string")), Some(&json!("string")), Some(&json!(false))],
        "{exec}"
    );
    assert!(tool("state-inspect").is_some() && tool("session-attach").is_some() && tool("mcp").is_none() && tool("session-serve").is_none() && tool("work").is_none(), "{listing}");
    assert!(listing.pointer("/result/nextCursor").is_none_or(Value::is_null), "{listing}");

    let script = "IFS= read -r line; printf 'ran\\n' > ran; printf '%s|%s|%s\\n' \"$1\" \"$line\" \"$ZIRBANA_GREETING\"; printf 'diagnostic\\n' >&2; exit 23";
    let command = ["/bin/sh", "-c", script, "worker", "--verbatim argument"];
    let rejected = client.request("typo", "tools/call", json!({"name":"exec", "arguments":{"app":"web", "command":command, "stdni":"wrong"}}))?;
    assert_eq!(
        (rejected.pointer("/error/code"), rejected.pointer("/error/data/argument"), fs_err::exists(root.path().join("ran"))?),
        (Some(&json!(-32602)), Some(&json!("stdni")), false),
        "{rejected}"
    );

    let done = client.request("exec", "tools/call", json!({"name":"exec", "arguments":{"app":"web", "command":command, "stdin":"piped line\n"}}))?;
    let execution = done.pointer("/result/structuredContent").ok_or_else(|| io::Error::other(format!("no execution in {done}")))?;
    assert_eq!(
        (done.pointer("/result/isError"), execution),
        (
            Some(&json!(true)),
            &json!({
                "exitCode":23, "signal":null, "inputError":null, "waitError":null, "interruption":null,
                "stdout":{"value":"--verbatim argument|piped line|from declaration\n","omittedBytes":0,"error":null},
                "stderr":{"value":"diagnostic\n","omittedBytes":0,"error":null}
            })
        ),
        "{done}"
    );
    assert_eq!(fs_err::read(root.path().join("ran"))?, b"ran\n", "the valid request ran the local command");
    client.close()
}

#[test]
fn structured_tools_return_json_and_large_streams_keep_both_ends() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let mut client = Client::start(&root)?;
    let emitted = client.request("emit", "tools/call", json!({"name":"emit"}))?;
    assert_eq!(
        (emitted.pointer("/result/isError"), emitted.pointer("/result/structuredContent/stdout/value/backend"), emitted.pointer("/result/structuredContent/stdout/value/apps/0/id")),
        (Some(&json!(false)), Some(&json!("agent")), Some(&json!("app:web"))),
        "{emitted}"
    );

    let command = ["/bin/sh", "-c", "printf 'begin\\n'; yes middle | head -n 610007; printf 'end\\n'; printf 'separate\\n' >&2"];
    let done = client.request("long", "tools/call", json!({"name":"exec","arguments":{"app":"web", "command":command}}))?;
    let stdout = done.pointer("/result/structuredContent/stdout").ok_or(ErrorKind::InvalidData)?;
    let first = stdout.pointer("/value/first").and_then(Value::as_str).ok_or(ErrorKind::InvalidData)?;
    let last = stdout.pointer("/value/last").and_then(Value::as_str).ok_or(ErrorKind::InvalidData)?;
    let omitted = stdout.get("omittedBytes").and_then(Value::as_u64).ok_or(ErrorKind::InvalidData)?;
    let total = u64::try_from(first.len() + last.len()).map_err(io::Error::other)? + omitted;
    assert_eq!(
        (done.pointer("/result/isError"), done.pointer("/result/structuredContent/stderr/value"), omitted > 0, first.starts_with("begin\nmiddle\n"), last.ends_with("middle\nend\n"), total),
        (Some(&json!(false)), Some(&json!("separate\n")), true, true, true, 7 * 610_007 + 10),
        "the tool kept both ends of stdout, accounted for each byte, and kept stderr separate"
    );
    client.close()
}

#[test]
fn cancellation_reaches_the_running_command_and_leaves_the_server_available() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let mut client = Client::start(&root)?;
    let command = [
        "/bin/sh",
        "-c",
        concat!("trap 'printf \"terminated\\n\" > stopped; exit 19' TERM; ", "printf 'ready\\n' > starting; mv starting running; ", "flag=$PWD/running; while test -f \"$flag\"; do sleep 1; done"),
    ];
    client.send(&json!({"jsonrpc":"2.0", "id":"running", "method":"tools/call", "params":{"name":"exec", "arguments":{"app":"web", "command":command}}}))?;
    let running = root.path().join("running");
    until(|| fs_err::exists(&running).map(|exists| exists.then_some(())), "the exec child to install its TERM handler")?;
    client.send(&json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":"running", "reason":"consumer finished"}}))?;
    let stopped = root.path().join("stopped");
    let mark = until(
        || match fs_err::read(&stopped) {
            Ok(mark) if mark.ends_with(b"\n") => Ok(Some(mark)),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        },
        "the exec child to handle TERM",
    )?;
    assert_eq!(mark, b"terminated\n", "the cancelled child ran its native shutdown handler");
    client.send(&json!({"jsonrpc":"2.0", "id":"still here", "method":"ping"}))?;
    let reply = client.receive()?;
    let ping = match reply.get("id").and_then(Value::as_str) {
        Some("running") => client.receive()?,
        _ => reply,
    };
    assert_eq!(ping, json!({"jsonrpc":"2.0", "id":"still here", "result":{}}), "a different request still succeeds");
    client.close()
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_request_drops_its_inflight_operation_and_leaves_its_sibling_runnable() -> Result<(), DeploymentError> {
    let server = CancellationToken::new();
    let request = server.child_token();
    let mut running = Run::new("apply", Timestamp::now()).with_cancellation(request.clone());
    let mut sibling = Run::new("plan", Timestamp::now()).with_cancellation(server.child_token());
    let (started, entered) = oneshot::channel();
    let (mut operation, completion) = oneshot::channel::<()>();
    let apply = running.bounded(async move || {
        started.send(()).unwrap();
        let _ = completion.await;
        Ok::<_, DeploymentError>(())
    });
    let cancel = async {
        entered.await.unwrap();
        request.cancel();
        operation.closed().await;
    };
    let (result, ()) = tokio::time::timeout(super::DEADLINE, async { tokio::join!(apply, cancel) }).await.expect("cancellation drops the operation");
    assert_matches!(result, Err(DeploymentError::Ended { cancel: Cancel::Requested, .. }));
    let mut restarted = false;
    let result = running.bounded(async || {
        restarted = true;
        pending::<Result<(), DeploymentError>>().await
    }).await;
    assert_matches!(result, Err(DeploymentError::Ended { cancel: Cancel::Requested, .. }));
    assert!(!restarted);
    sibling.bounded(async || Ok(())).await
}
