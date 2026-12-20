use core::assert_matches;
use core::future::pending;
use std::io::{self, BufReader, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{ChildStdin, Stdio};

use jiff::Timestamp;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_deployment::host::Run;

use super::{Process, Project, bounded, receive, until};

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
            &json!({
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

    fn request(&mut self, id: &str, method: &str, params: &Value) -> io::Result<Value> {
        self.send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        let reply = receive(&mut self.output)?;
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
    let listing = client.request("catalog", "tools/list", &json!({}))?;
    let tools = listing.pointer("/result/tools").and_then(Value::as_array).ok_or(ErrorKind::InvalidData)?;
    let tool = |name: &str| tools.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(name));
    let exec = tool("exec").ok_or_else(|| io::Error::other(format!("exec missing from {listing}")))?;
    assert_eq!(
        ["/inputSchema/type", "/inputSchema/properties/app/type", "/inputSchema/properties/command/items/type", "/inputSchema/properties/stdin/type", "/inputSchema/additionalProperties"]
            .map(|path| exec.pointer(path)),
        [Some(&json!("object")), Some(&json!("string")), Some(&json!("string")), Some(&json!(["string", "null"])), Some(&json!(false))],
        "{exec}"
    );
    assert_eq!(
        ["state-inspect", "session-attach", "backup-list", "backup-verify", "retire-plan", "mcp", "session-serve", "work"].map(|name| tool(name).is_some()),
        [true, true, true, true, true, false, false, false],
        "{listing}"
    );
    assert!(listing.pointer("/result/nextCursor").is_none_or(Value::is_null), "{listing}");

    let script = "IFS= read -r line; printf 'ran\\n' > ran; printf '%s|%s|%s\\n' \"$1\" \"$line\" \"$ZIRBANA_GREETING\"; printf 'diagnostic\\n' >&2; exit 23";
    let command = ["/bin/sh", "-c", script, "worker", "--verbatim argument"];
    [("unknown argument", json!({"app":"web", "command":command, "stdni":"wrong"}), "stdni"), ("typed input", json!({"app":"web", "command":command, "stdin":3}), "stdin")].into_iter().try_for_each(
        |(id, arguments, field)| {
            let refused = client.request(id, "tools/call", &json!({"name":"exec", "arguments":arguments}))?;
            assert_eq!(
                (refused.pointer("/error/code"), refused.pointer("/error/data/argument"), refused.get("result"), fs_err::exists(root.path().join("ran"))?),
                (Some(&json!(-32602)), Some(&json!(field)), None, false),
                "{id}: {refused}"
            );
            Ok::<_, io::Error>(())
        },
    )?;

    let done = client.request("exec", "tools/call", &json!({"name":"exec", "arguments":{"app":"web", "command":command, "stdin":"piped line\n"}}))?;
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
    let emitted = client.request("emit", "tools/call", &json!({"name":"emit"}))?;
    let document = client.request("document", "resources/read", &json!({"uri":"zirbana://document"}))?;
    let content = document.pointer("/result/contents/0").ok_or(ErrorKind::InvalidData)?;
    let source: Value = zirbana_document::wire::read(content.get("text").and_then(Value::as_str).ok_or(ErrorKind::InvalidData)?.as_bytes()).map_err(io::Error::other)?;
    assert_eq!(
        (content.get("mimeType"), emitted.pointer("/result/isError"), emitted.pointer("/result/structuredContent"), source.get("backend"), source.pointer("/apps/0/id")),
        (Some(&json!("application/json")), Some(&json!(false)), Some(&source), Some(&json!("agent")), Some(&json!("app:web"))),
        "the same declared project is available through the tool result and document resource"
    );

    let command = ["/bin/sh", "-c", "printf 'begin\\n'; yes café€ | head -n 610007; printf 'end\\n'; printf 'separate\\n' >&2"];
    let done = client.request("long", "tools/call", &json!({"name":"exec","arguments":{"app":"web", "command":command}}))?;
    let stdout = done.pointer("/result/structuredContent/stdout").ok_or(ErrorKind::InvalidData)?;
    let first = stdout.pointer("/value/first").and_then(Value::as_str).ok_or(ErrorKind::InvalidData)?;
    let last = stdout.pointer("/value/last").and_then(Value::as_str).ok_or(ErrorKind::InvalidData)?;
    let omitted = stdout.get("omittedBytes").and_then(Value::as_u64).ok_or(ErrorKind::InvalidData)?;
    let expected = ["begin\n".to_owned(), "café€\n".repeat(610_007), "end\n".to_owned()].concat();
    let total = usize::try_from(omitted).map_err(io::Error::other)? + first.len() + last.len();
    assert_eq!(
        (done.pointer("/result/isError"), done.pointer("/result/structuredContent/stderr/value"), stdout.get("error"), total),
        (Some(&json!(false)), Some(&json!("separate\n")), Some(&Value::Null), expected.len())
    );
    assert!(first.starts_with("begin\ncafé€\n") && expected.starts_with(first), "stdout's prefix has {} UTF-8 bytes", first.len());
    assert!(last.ends_with("café€\nend\n") && expected.ends_with(last), "stdout's suffix has {} UTF-8 bytes", last.len());
    assert!(omitted > 0 && serde_json::to_vec(&done)?.len() < DEFAULT_MAX_LINE_LENGTH, "the captured result fits in a transport frame");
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
    let holding = root.path().join("keep-sibling");
    fs_err::write(&holding, b"hold")?;
    let sibling = ["/bin/sh", "-c", "touch sibling-started; while test -f keep-sibling; do sleep 1; done; printf 'survived\\n'"];
    client.send(&json!({"jsonrpc":"2.0", "id":"sibling", "method":"tools/call", "params":{"name":"exec", "arguments":{"app":"web", "command":sibling}}}))?;
    until(|| fs_err::exists(root.path().join("sibling-started")).map(|exists| exists.then_some(())), "the sibling exec to start")?;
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
    fs_err::remove_file(holding)?;
    client.send(&json!({"jsonrpc":"2.0", "id":"still here", "method":"ping"}))?;
    let mut replies = core::iter::from_fn(|| Some(receive(&mut client.output)))
        .take(3)
        .filter(|reply| reply.as_ref().ok().and_then(|frame| frame.get("id")).and_then(Value::as_str) != Some("running"))
        .take(2)
        .collect::<io::Result<Vec<_>>>()?;
    replies.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    let [done, ping] = replies.as_slice() else { return Err(ErrorKind::UnexpectedEof.into()) };
    assert_eq!(
        (done.get("id"), done.pointer("/result/isError"), done.pointer("/result/structuredContent/exitCode"), done.pointer("/result/structuredContent/stdout/value")),
        (Some(&json!("sibling")), Some(&json!(false)), Some(&json!(0)), Some(&json!("survived\n"))),
        "{done}"
    );
    assert_eq!(ping, &json!({"jsonrpc":"2.0", "id":"still here", "result":{}}));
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
        assert_eq!(started.send(()), Ok(()), "cancel task stopped before start");
        assert_matches!(completion.await, Ok(()), "operation ended before cancellation dropped it");
        Ok::<_, DeploymentError>(())
    });
    let cancel = async {
        assert_matches!(entered.await, Ok(()), "apply task stopped before signalling start");
        request.cancel();
        operation.closed().await;
    };
    let (cancelled, ()) = tokio::time::timeout(super::DEADLINE, async { tokio::join!(apply, cancel) })
        .await
        .map_err(|elapsed| io::Error::new(ErrorKind::TimedOut, format!("cancellation did not drop the operation: {elapsed}")))?;
    assert_matches!(cancelled, Err(DeploymentError::Ended { cancel: Cancel::Requested, .. }));
    let mut restarted = false;
    let retried = running
        .bounded(async || {
            restarted = true;
            pending::<Result<(), DeploymentError>>().await
        })
        .await;
    assert_matches!(retried, Err(DeploymentError::Ended { cancel: Cancel::Requested, .. }));
    assert!(!restarted);
    sibling.bounded(async || Ok(())).await
}
