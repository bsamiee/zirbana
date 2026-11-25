//! `zirbana session serve` and `zirbana session attach`, run as the built binary under a home of their own: the lock and the socket of
//! `session/<engine version>` in the engine's folder, each answer of JSON-RPC 2.0 one line per message, a refused line that leaves its connection
//! open, the label `attach` holds for its caller's test runner, the one line `serve` writes `attach` once it listens or fails, a second try of a
//! connection closed before its answer, and a hold that waits on a running removal (decisions 242 to 246, 437, and open row 159).
//!
//! No case reaches Docker: a label's removal falls due 10 seconds after its last close, and each case ends its `serve` before that, but the case of
//! a hold that waits, whose Docker is a socket of the case's own on a Mac. Removal by label and the exit of an idle process are the live case
//! `session_outlives_its_caller`.

use core::iter;
use core::time::Duration;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use jsonrpsee_types::TwoPointZero;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tempfile::TempDir;
use zirbana_planner::session::label;

/// A label as decisions 246 and 534 hash one, for `4242:1764000000:4242`.
const LABEL: &str = "d6e7e4ce723c596ff700fed073c2f5c3d97030316279b62f2fde2de8eb7ded7c";

/// What one answer of the session process says: its id, and its result or the code of its error (JSON-RPC 2.0 section 5).
#[derive(Debug, PartialEq, Deserialize)]
struct Answer {
    jsonrpc: TwoPointZero,
    id: Value,
    result: Option<String>,
    error: Option<Fault>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Fault {
    code: i64,
}

/// What a request `attach` sends asks: the label of its hold.
#[derive(Debug, Deserialize)]
struct Asked {
    params: Held,
}

#[derive(Debug, Deserialize)]
struct Held {
    label: String,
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

/// `serve` started under a home, once the one line it writes on stdout says it listens, and a connection to its socket, which its caller ends
/// (finding D4 of `behind/supervisors.md`).
fn served(home: &Path) -> io::Result<(Child, UnixStream)> {
    let mut serve = engine(home, "serve").stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut line = String::new();
    serve.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose()?;
    Ok((serve, UnixStream::connect(session(home, "sock"))?))
}

/// The answer to one line written to a connection.
fn answered(connection: &UnixStream, line: &[u8]) -> io::Result<Answer> {
    let mut writer = connection;
    writer.write_all(&[line, b"\n"].concat())?;
    let mut answer = String::new();
    BufReader::new(connection).read_line(&mut answer)?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&answer)).map_err(io::Error::other)
}

/// The line of a `hold` of this label with this id.
fn hold(id: u32, label: &str) -> Vec<u8> { format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"hold","params":{{"label":"{label}"}}}}"#).into_bytes() }

#[rstest]
// JSON-RPC 2.0 section 4: one `hold` with its label (`phase-05-plan.md` 04.8[01]), answered with the label it holds.
#[case::hold(&format!(r#"{{"jsonrpc":"2.0","id":7,"method":"hold","params":{{"label":"{LABEL}"}}}}"#), json!(7), Some(LABEL), None)]
#[case::hold_by_text_id(&format!(r#"{{"jsonrpc":"2.0","id":"a","method":"hold","params":{{"label":"{LABEL}"}}}}"#), json!("a"), Some(LABEL), None)]
// Section 5.1: each error code, with the id of a request, and `null` for a line that is no request.
#[case::unknown_method(r#"{"jsonrpc":"2.0","id":8,"method":"release","params":{"label":"a"}}"#, json!(8), None, Some(-32601))]
#[case::hold_without_a_label(r#"{"jsonrpc":"2.0","id":10,"method":"hold","params":{}}"#, json!(10), None, Some(-32602))]
#[case::hold_without_params(r#"{"jsonrpc":"2.0","id":11,"method":"hold"}"#, json!(11), None, Some(-32602))]
#[case::hold_of_an_empty_label(r#"{"jsonrpc":"2.0","id":12,"method":"hold","params":{"label":""}}"#, json!(12), None, Some(-32602))]
#[case::hold_with_a_field_past_its_label(r#"{"jsonrpc":"2.0","id":13,"method":"hold","params":{"label":"a","by":"b"}}"#, json!(13), None, Some(-32602))]
// Decision 423: `hold` takes `{ "label": <text> }`, so its label as a list in place of the object is refused.
#[case::hold_of_a_label_in_a_list(r#"{"jsonrpc":"2.0","id":16,"method":"hold","params":["a"]}"#, json!(16), None, Some(-32602))]
#[case::object_with_no_method(r#"{"jsonrpc":"2.0","id":9}"#, Value::Null, None, Some(-32600))]
// Section 4: a request is an object, so its fields as a list in their order are no request.
#[case::request_as_a_list(&format!(r#"["2.0",15,"hold",{{"label":"{LABEL}"}}]"#), Value::Null, None, Some(-32600))]
#[case::text_after_a_request(&format!(r#"{{"jsonrpc":"2.0","id":14,"method":"hold","params":{{"label":"{LABEL}"}}}} and more"#), Value::Null, None, Some(-32700))]
#[case::no_json("hold me", Value::Null, None, Some(-32700))]
// Decision 242: a line of 1 MiB is read whole, and a longer one is refused by its size.
#[case::line_of_a_mebibyte(&"a".repeat(1 << 20), Value::Null, None, Some(-32700))]
#[case::line_past_a_mebibyte(&"a".repeat((1 << 20) + 1), Value::Null, None, Some(-32007))]
fn serve_answers_each_line_as_json_rpc_two(#[case] line: &str, #[case] id: Value, #[case] result: Option<&str>, #[case] code: Option<i64>) -> io::Result<()> {
    let home = TempDir::new()?;
    let (mut serve, connection) = served(home.path())?;
    let answer = answered(&connection, line.as_bytes());
    serve.kill()?;
    serve.wait()?;
    assert_eq!(answer?, Answer { jsonrpc: TwoPointZero, id, result: result.map(str::to_owned), error: code.map(|code| Fault { code }) }, "JSON-RPC 2.0 answer to {line:.80}");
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
    let answer = answered(&connection, &hold(1, LABEL));
    serve.kill()?;
    serve.wait()?;
    assert_eq!(answer?, Answer { jsonrpc: TwoPointZero, id: json!(1), result: Some(LABEL.to_owned()), error: None }, "decision 245: `serve` removes a stale socket and binds");
    Ok(())
}

#[test]
fn attach_holds_its_runners_label_until_its_input_closes() -> io::Result<()> {
    // The label of the process that started this one, the test runner of a process this one starts, and of this one's group, which a process it
    // starts joins (decisions 246 and 534).
    let runner = || {
        let parent = Pid::from_u32(parent_id());
        let mut system = System::new().map_err(io::Error::other)?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), false, ProcessRefreshKind::nothing());
        let start = system.process(parent).map(Process::start_time).ok_or_else(|| io::Error::other(format!("no process {parent}")))?;
        Ok::<_, io::Error>(label(parent_id(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned()))
    };
    let home = TempDir::new()?;
    let (mut serve, _connection) = served(home.path())?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut line = String::new();
    let read = attach.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose();
    // Its input still open, `attach` holds its connection.
    thread::sleep(Duration::from_millis(200));
    let holding = attach.try_wait().map(|ended| ended.is_none());
    drop(attach.stdin.take());
    let ended = attach.wait_with_output();
    serve.kill()?;
    serve.wait()?;
    let (ended, answer) = (ended?, read.map(|_| serde_path_to_error::deserialize::<_, Answer>(&mut serde_json::Deserializer::from_str(&line))));
    assert_eq!(
        (answer?.map_err(io::Error::other)?, holding?, ExitCode::try_from(ended.status)),
        (Answer { jsonrpc: TwoPointZero, id: json!(0), result: Some(runner()?), error: None }, true, Ok(ExitCode::Ok)),
        "decision 246: the answer `attach` prints holds the label of this test's runner, and `attach` ends once its input closes: {}",
        String::from_utf8_lossy(&ended.stderr)
    );
    Ok(())
}

/// Decision 242 and row 2.01 of `behind/dangling.md`: a line past the limit or no UTF-8 is answered with its error, and the connection reads on,
/// answering the `hold` after it, so a label it held stays held.
#[rstest]
#[case::past_the_limit("a".repeat((1 << 20) + 1).into_bytes(), -32007)]
#[case::no_utf8(vec![b'{', 0xFF, 0xFE, b'}'], -32700)]
fn refused_line_leaves_its_connection_answering(#[case] line: Vec<u8>, #[case] code: i64) -> io::Result<()> {
    let home = TempDir::new()?;
    let (mut serve, connection) = served(home.path())?;
    let answers = [answered(&connection, &hold(1, LABEL)), answered(&connection, &line), answered(&connection, &hold(2, LABEL))];
    serve.kill()?;
    serve.wait()?;
    let [first, refused, after] = answers;
    assert_eq!(
        [first?, refused?, after?],
        [
            Answer { jsonrpc: TwoPointZero, id: json!(1), result: Some(LABEL.to_owned()), error: None },
            Answer { jsonrpc: TwoPointZero, id: Value::Null, result: None, error: Some(Fault { code }) },
            Answer { jsonrpc: TwoPointZero, id: json!(2), result: Some(LABEL.to_owned()), error: None },
        ],
        "the hold before, the refusal, and the hold after, on one connection"
    );
    Ok(())
}

/// Row 2.01 of `behind/dangling.md`: a `hold` sent in one write after a refused line is answered with no more input, from the lines the
/// connection already read.
#[test]
fn hold_written_beside_a_refused_line_is_answered() -> io::Result<()> {
    let home = TempDir::new()?;
    let (mut serve, connection) = served(home.path())?;
    connection.set_read_timeout(Some(Duration::from_secs(5)))?;
    (&connection).write_all(&[b"hold me\n".as_slice(), &hold(3, LABEL), b"\n"].concat())?;
    let mut reader = BufReader::new(&connection);
    let answers = [(); 2].map(|()| {
        let mut answer = String::new();
        reader.read_line(&mut answer).and_then(|_| serde_path_to_error::deserialize::<_, Answer>(&mut serde_json::Deserializer::from_str(&answer)).map_err(io::Error::other))
    });
    serve.kill()?;
    serve.wait()?;
    let [refused, held] = answers;
    assert_eq!(
        [refused?, held?],
        [
            Answer { jsonrpc: TwoPointZero, id: Value::Null, result: None, error: Some(Fault { code: -32700 }) },
            Answer { jsonrpc: TwoPointZero, id: json!(3), result: Some(LABEL.to_owned()), error: None },
        ],
        "the refusal and the hold of one write"
    );
    Ok(())
}

/// Decisions 245 and 246 and finding D4 of `behind/supervisors.md`: `attach` with no session process starts one, which writes it its one line once
/// it listens, and holds its runner's label; and one whose start fails names that failure, here a lock that is a folder.
#[rstest]
#[case::started(false)]
#[case::failed_at_its_lock(true)]
fn attach_starts_serve_and_reads_its_one_line(#[case] locked: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    if locked {
        fs_err::create_dir_all(session(home.path(), "lock"))?;
    }
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut line = String::new();
    let read = attach.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose();
    drop(attach.stdin.take());
    let ended = attach.wait_with_output()?;
    // The session process it started holds its lock past the case, so the case ends each that names its home.
    let mut system = System::new().map_err(io::Error::other)?;
    system.refresh_processes_specifics(ProcessesToUpdate::All, false, ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always));
    let ended_serve = system.processes().values().filter(|process| process.cmd().iter().any(|word| *word == home.path().as_os_str())).map(Process::kill).collect::<Vec<_>>();
    let stderr = String::from_utf8_lossy(&ended.stderr).into_owned();
    read?;
    let outcome = (
        ExitCode::try_from(ended.status),
        line.contains(r#""result":""#),
        stderr.contains("the session process could not start its listener"),
        stderr.contains(concat!("session/", env!("CARGO_PKG_VERSION"), ".lock")),
        ended_serve,
    );
    let want = if locked { (Ok(ExitCode::Protocol), false, true, true, Vec::new()) } else { (Ok(ExitCode::Ok), true, false, false, vec![true]) };
    assert_eq!(outcome, want, "the exit, a printed hold, and the failure its start named: {line}{stderr}");
    Ok(())
}

/// Finding F9 of `behind/supervisors.md` and open row 159: a session process that closes a connection before its answer, as one ending idle does,
/// takes one more try of `attach`, which the next connection answers.
#[test]
fn attach_tries_again_once_a_connection_closes_unanswered() -> io::Result<()> {
    let home = TempDir::new()?;
    fs_err::create_dir_all(home.path().join(".zirbana/session"))?;
    let listener = UnixListener::bind(session(home.path(), "sock"))?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // The first connection closes unread, and the second answers the hold it reads with its label, off the case's thread, so an `attach` that
    // tries once ends the case with its failure.
    let answering = thread::spawn(move || {
        drop(listener.accept()?);
        let (second, _) = listener.accept()?;
        let mut request = String::new();
        BufReader::new(&second).read_line(&mut request)?;
        let Asked { params: Held { label } } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&request)).map_err(io::Error::other)?;
        (&second).write_all(format!("{}\n", json!({ "jsonrpc": "2.0", "id": 0, "result": label })).as_bytes())?;
        io::Result::Ok((second, label))
    });
    let mut line = String::new();
    let read = attach.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose();
    drop(attach.stdin.take());
    let ended = attach.wait_with_output()?;
    read?;
    let stderr = String::from_utf8_lossy(&ended.stderr);
    let answer = serde_path_to_error::deserialize::<_, Answer>(&mut serde_json::Deserializer::from_str(&line)).map(|answer| answer.result).map_err(|error| error.into_inner().classify());
    let (_, label) = answering.join().map_err(|_| io::Error::other("the answering thread panicked"))??;
    assert_eq!((ExitCode::try_from(ended.status), answer), (Ok(ExitCode::Ok), Ok(Some(label))), "the second try holds the label: {stderr}");
    Ok(())
}

/// Decision 437 and open row 159: a hold of a label whose removal runs is answered only once that removal ends, the removal here held by a Docker
/// of the case's own at the engine's endpoint until the case answers its listings with nothing.
#[cfg(target_os = "macos")]
#[test]
fn hold_of_a_label_whose_removal_runs_is_answered_once_it_ends() -> io::Result<()> {
    let home = TempDir::new()?;
    let docker = home.path().join(".zirbana/lima/zirbana/sock/docker.sock");
    fs_err::create_dir_all(docker.parent().ok_or(io::ErrorKind::NotFound)?)?;
    let docker = UnixListener::bind(docker)?;
    let (mut serve, first) = served(home.path())?;
    let held = answered(&first, &hold(1, LABEL))?;
    drop(first);
    // The removal falls due 10 seconds after the close, and its first listing waits here unanswered.
    let (listing, _) = docker.accept()?;
    let second = UnixStream::connect(session(home.path(), "sock"))?;
    (&second).write_all(&[hold(2, LABEL).as_slice(), b"\n"].concat())?;
    second.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut early = String::new();
    let waited = BufReader::new(&second).read_line(&mut early).map_err(|error| error.kind());
    // Docker lists nothing of the label, and each of the removal's three listings, of containers, networks, and volumes, is answered so.
    let answering = thread::spawn(move || {
        iter::once(Ok(listing)).chain(docker.incoming()).take(3).try_for_each(|connection| {
            let connection = connection?;
            let mut asked = String::new();
            let mut reader = BufReader::new(&connection);
            while reader.read_line(&mut asked)? > 2 && !asked.ends_with("\r\n\r\n") {}
            let body = if asked.contains("/volumes") { r#"{"Volumes":[],"Warnings":[]}"# } else { "[]" };
            (&connection).write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
        })
    });
    second.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut late = String::new();
    let answer = BufReader::new(&second).read_line(&mut late).and_then(|_| serde_path_to_error::deserialize::<_, Answer>(&mut serde_json::Deserializer::from_str(&late)).map_err(io::Error::other));
    serve.kill()?;
    serve.wait()?;
    answering.join().map_err(|_| io::Error::other("the answering thread panicked"))??;
    assert_eq!(
        (held, waited, answer.map(|answer| answer.result).map_err(|error| error.kind())),
        (Answer { jsonrpc: TwoPointZero, id: json!(1), result: Some(LABEL.to_owned()), error: None }, Err(io::ErrorKind::WouldBlock), Ok(Some(LABEL.to_owned()))),
        "a hold, none answered while the removal runs, and its answer once the removal ends"
    );
    Ok(())
}

/// Decision 491: each command writes its events to stderr, warnings alone by default, information under `-v`, nothing under `-q`, and the
/// directives of `ZIRBANA_LOG` in place of either, here the event at information of each label `serve` holds.
#[rstest]
#[case::warnings_alone(&[], &[], false)]
#[case::information_under_v(&["-v"], &[], true)]
#[case::nothing_under_q(&["-q"], &[], false)]
#[case::zirbana_log_in_place_of_the_default(&[], &[("ZIRBANA_LOG", "info")], true)]
#[case::zirbana_log_in_place_of_v(&["-v"], &[("ZIRBANA_LOG", "warn")], false)]
fn serve_logs_each_label_it_holds_at_information(#[case] flags: &[&str], #[case] variables: &[(&str, &str)], #[case] logged: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    let mut serve = Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .args(flags)
        .args(["session", "serve"])
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .envs(variables.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut line = String::new();
    serve.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose()?;
    let answer = UnixStream::connect(session(home.path(), "sock")).and_then(|connection| answered(&connection, &hold(1, LABEL)));
    serve.kill()?;
    let ended = serve.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!((answer?.result, stderr.contains(LABEL)), (Some(LABEL.to_owned()), logged), "{flags:?} {variables:?}: {stderr}");
    Ok(())
}

/// Decisions 242 and 423: `attach` takes as its hold only a JSON-RPC 2.0 answer of id 0 holding the label it sent and nothing after it, and ends
/// when the session process closes its connection while its own input stays open, each with the status of a protocol fault.
#[rstest]
#[case::refused(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"no"}}"#, true)]
#[case::another_label(r#"{"jsonrpc":"2.0","id":0,"result":"another"}"#, true)]
#[case::another_id(r#"{"jsonrpc":"2.0","id":1,"result":"<label>"}"#, true)]
#[case::no_version(r#"{"id":0,"result":"<label>"}"#, true)]
#[case::text_after_its_answer(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"} and more"#, true)]
#[case::closed_after_its_answer(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"}"#, false)]
fn attach_refuses_an_answer_that_holds_nothing_and_a_close_while_it_holds(#[case] answer: &str, #[case] kept: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    fs_err::create_dir_all(home.path().join(".zirbana/session"))?;
    let listener = UnixListener::bind(session(home.path(), "sock"))?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let (connection, _) = listener.accept()?;
    let mut request = String::new();
    BufReader::new(&connection).read_line(&mut request)?;
    let Asked { params: Held { label } } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&request)).map_err(io::Error::other)?;
    (&connection).write_all(format!("{}\n", answer.replace("<label>", &label)).as_bytes())?;
    let kept = kept.then_some(connection);
    // Its input stays open until it ends, which it does within 10 seconds, read each 50 ms, or it is ended here as one that took the answer.
    let input = attach.stdin.take();
    let mut ended = None;
    for _ in 0..200 {
        ended = attach.try_wait()?;
        if ended.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if ended.is_none() {
        attach.kill()?;
        attach.wait()?;
    }
    drop((input, kept));
    let mut stderr = String::new();
    attach.stderr.take().map(|mut output| io::Read::read_to_string(&mut output, &mut stderr)).transpose()?;
    assert_eq!(ended.map(ExitCode::try_from), Some(Ok(ExitCode::Protocol)), "{answer}: {stderr}");
    Ok(())
}
