//! `zirbana session serve` and `zirbana session attach`, run as the built binary under a home of their own: the lock and the socket of
//! `session/<engine version>` in the engine's folder, each answer of JSON-RPC 2.0 one line per message, and the label `attach` holds for its
//! caller's test runner (decisions 242, 245, and 246).
//!
//! No case reaches Docker: a label's removal falls due 10 seconds after its last close, and each case ends its `serve` before that. Removal by
//! label and the exit of an idle process are the live case `session_outlives_its_caller`.

use core::time::Duration;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tempfile::TempDir;
use zirbana_planner::session::label;

/// A label as decision 246 hashes one, for `4242:1764000000`.
const LABEL: &str = "8368f8b86037745d32d78f86ec1cc98e008cbf6f03f2e6dcac3e8ce20df3b01c";

/// What one answer of the session process says: its id, and its result or the code of its error (JSON-RPC 2.0 section 5).
#[derive(Debug, PartialEq, Deserialize)]
struct Answer {
    id: Value,
    result: Option<String>,
    error: Option<Fault>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Fault {
    code: i64,
}

/// The socket or lock of the session process under a home (decision 242), each case's home a folder of its own in the system's temporary
/// folder, where a socket path stays under the 104 bytes macOS allows.
fn session(home: &Path, extension: &str) -> PathBuf { home.join(format!(".zirbana/session/{}.{extension}", env!("CARGO_PKG_VERSION"))) }

/// `zirbana session <role>` under a home, its standard streams null but stderr.
fn engine(home: &Path, role: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command.args(["session", role]).env("HOME", home).stdin(Stdio::null()).stdout(Stdio::null());
    command
}

/// `serve` started under a home, once its socket takes a connection, which its caller ends.
fn served(home: &Path) -> io::Result<(Child, UnixStream)> {
    let serve = engine(home, "serve").stderr(Stdio::null()).spawn()?;
    // Tried every 50 ms for 5 seconds while no process listens there, as `attach` tries (decision 245).
    let socket = session(home, "sock");
    let mut tries = 1..100;
    let connected = loop {
        match UnixStream::connect(&socket) {
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) && tries.next().is_some() => thread::sleep(Duration::from_millis(50)),
            connected => break connected,
        }
    };
    Ok((serve, connected?))
}

/// The answer to one line written to a connection.
fn answered(connection: &UnixStream, line: &str) -> io::Result<Answer> {
    let mut writer = connection;
    writer.write_all(format!("{line}\n").as_bytes())?;
    let mut answer = String::new();
    BufReader::new(connection).read_line(&mut answer)?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&answer)).map_err(io::Error::other)
}

#[rstest]
// JSON-RPC 2.0 section 4: one `hold` with its label (`phase-05-plan.md` 04.8[01]), answered with the label it holds.
#[case::hold(&format!(r#"{{"jsonrpc":"2.0","id":7,"method":"hold","params":{{"label":"{LABEL}"}}}}"#), json!(7), Some(LABEL), None)]
#[case::hold_by_text_id(&format!(r#"{{"jsonrpc":"2.0","id":"a","method":"hold","params":{{"label":"{LABEL}"}}}}"#), json!("a"), Some(LABEL), None)]
// Section 5.1: each error code, with the id of a request, and `null` for a line that is no request.
#[case::unknown_method(r#"{"jsonrpc":"2.0","id":8,"method":"release","params":{"label":"a"}}"#, json!(8), None, Some(-32601))]
#[case::hold_without_a_label(r#"{"jsonrpc":"2.0","id":10,"method":"hold","params":{}}"#, json!(10), None, Some(-32602))]
#[case::hold_without_params(r#"{"jsonrpc":"2.0","id":11,"method":"hold"}"#, json!(11), None, Some(-32602))]
#[case::object_with_no_method(r#"{"jsonrpc":"2.0","id":9}"#, Value::Null, None, Some(-32600))]
#[case::no_json("hold me", Value::Null, None, Some(-32700))]
// Decision 242: a line of 1 MiB is read whole, and a longer one is refused by its size.
#[case::line_of_a_mebibyte(&"a".repeat(1 << 20), Value::Null, None, Some(-32700))]
#[case::line_past_a_mebibyte(&"a".repeat((1 << 20) + 1), Value::Null, None, Some(-32007))]
fn serve_answers_each_line_as_json_rpc_two(#[case] line: &str, #[case] id: Value, #[case] result: Option<&str>, #[case] code: Option<i64>) -> io::Result<()> {
    let home = TempDir::new()?;
    let (mut serve, connection) = served(home.path())?;
    let answer = answered(&connection, line);
    serve.kill()?;
    serve.wait()?;
    assert_eq!(answer?, Answer { id, result: result.map(str::to_owned), error: code.map(|code| Fault { code }) }, "JSON-RPC 2.0 answer to {line:.80}");
    Ok(())
}

#[test]
fn second_serve_exits_while_the_first_holds_the_lock() -> io::Result<()> {
    let home = TempDir::new()?;
    let (mut first, _connection) = served(home.path())?;
    let second = engine(home.path(), "serve").output();
    first.kill()?;
    first.wait()?;
    let second = second?;
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "decision 245: a second `serve` exits: {stderr}");
    assert!(stderr.contains(&session(home.path(), "lock").display().to_string()), "stderr names the lock the first holds: {stderr}");
    Ok(())
}

#[test]
fn serve_binds_where_a_killed_process_left_its_socket() -> io::Result<()> {
    let home = TempDir::new()?;
    let socket = session(home.path(), "sock");
    fs_err::create_dir_all(home.path().join(".zirbana/session"))?;
    drop(UnixListener::bind(&socket)?);
    assert!(fs_err::exists(&socket)?, "dropping a listener leaves its socket file (decision 245)");
    let (mut serve, connection) = served(home.path())?;
    let answer = answered(&connection, &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"hold","params":{{"label":"{LABEL}"}}}}"#));
    serve.kill()?;
    serve.wait()?;
    assert_eq!(answer?, Answer { id: json!(1), result: Some(LABEL.to_owned()), error: None }, "decision 245: `serve` removes a stale socket and binds");
    Ok(())
}

#[test]
fn attach_holds_its_runners_label_until_its_input_closes() -> io::Result<()> {
    // The label of the process that started this one, the test runner of a process this one starts (decision 246).
    let runner = || {
        let parent = Pid::from_u32(parent_id());
        let mut system = System::new().map_err(io::Error::other)?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), false, ProcessRefreshKind::nothing());
        let start = system.process(parent).map(sysinfo::Process::start_time).ok_or_else(|| io::Error::other(format!("no process {parent}")))?;
        Ok::<_, io::Error>(label(parent_id(), start))
    };
    let home = TempDir::new()?;
    let (mut serve, _connection) = served(home.path())?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut line = String::new();
    let read = attach.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose();
    drop(attach.stdin.take());
    let ended = attach.wait_with_output();
    serve.kill()?;
    serve.wait()?;
    let (ended, answer) = (ended?, read.map(|_| serde_path_to_error::deserialize::<_, Answer>(&mut serde_json::Deserializer::from_str(&line))));
    assert_eq!(
        (answer?.map_err(io::Error::other)?, ExitCode::try_from(ended.status)),
        (Answer { id: json!(0), result: Some(runner()?), error: None }, Ok(ExitCode::Ok)),
        "decision 246: the answer `attach` prints holds the label of this test's runner, and `attach` ends once its input closes: {}",
        String::from_utf8_lossy(&ended.stderr)
    );
    Ok(())
}
