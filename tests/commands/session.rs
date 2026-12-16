use core::iter;
use core::time::Duration;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "macos")]
use std::thread;

use jsonrpsee_types::TwoPointZero;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use sysinfo::{Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tempfile::TempDir;
use zirbana_docker::endpoint;
use zirbana_document::{Os, SYSTEM, read};
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_session::label;

// --- [CONSTANTS] -----------------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

const LABEL: &str = "d6e7e4ce723c596ff700fed073c2f5c3d97030316279b62f2fde2de8eb7ded7c";

// --- [MODELS] --------------------------------------------------------------------------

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

#[derive(Debug, Deserialize)]
struct Refused {
    id: Option<u64>,
    error: Stated,
}

#[derive(Debug, Deserialize)]
struct Stated {
    code: i64,
    message: String,
    data: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Asked {
    params: Held,
}

#[derive(Debug, Deserialize)]
struct Held {
    label: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn daemon(home: &Path) -> io::Result<Option<UnixListener>> {
    match SYSTEM {
        Os::Macos => {
            let socket = endpoint(SYSTEM, EngineHome::User(home));
            fs_err::create_dir_all(socket.parent().ok_or(io::ErrorKind::NotFound)?)?;
            UnixListener::bind(socket).map(Some)
        }
        Os::Linux => Ok(None),
    }
}

fn socket(home: &Path) -> PathBuf { kept(EngineHome::User(home), Own::Socket { version: VERSION }) }

fn engine(home: &Path, role: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"));
    command.args(["session", role]).env("HOME", home).env_remove("ZIRBANA_LOG").stdin(Stdio::null()).stdout(Stdio::null());
    command
}

fn served(home: &Path, waits: &[&str]) -> io::Result<(Child, UnixStream)> {
    let mut serve = engine(home, "serve").args(waits).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut line = String::new();
    serve.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose()?;
    Ok((serve, UnixStream::connect(socket(home))?))
}

fn attached(home: &Path, folder: &Path) -> io::Result<(Child, UnixStream)> {
    fs_err::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Session)))?;
    let listener = UnixListener::bind(socket(home))?;
    let attach = engine(home, "attach").current_dir(folder).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (connection, _) = listener.accept()?;
    let mut request = String::new();
    BufReader::new(&connection).read_line(&mut request)?;
    let Asked { params: Held { label: asked } } = decoded(&request)?;
    (&connection).write_all(&line(json!({ "jsonrpc": "2.0", "id": 0, "result": asked }).to_string()))?;
    Ok((attach, connection))
}

fn decoded<T>(line: &str) -> io::Result<T>
where T: DeserializeOwned {
    read(line.as_bytes()).map_err(io::Error::other)
}

fn answered(connection: &UnixStream, line: &[u8]) -> io::Result<Answer> {
    let mut writer = connection;
    writer.write_all(line)?;
    let mut answer = String::new();
    BufReader::new(connection).read_line(&mut answer)?;
    decoded(&answer)
}

fn line(text: impl AsRef<[u8]>) -> Vec<u8> { [text.as_ref(), b"\n"].concat() }

fn hold(id: impl Into<Value>) -> Vec<u8> { line(json!({ "jsonrpc": "2.0", "id": id.into(), "method": "hold", "params": { "label": LABEL } }).to_string()) }

fn held(id: impl Into<Value>) -> Answer { Answer { jsonrpc: TwoPointZero, id: id.into(), result: Some(LABEL.to_owned()), error: None } }

fn refused(id: impl Into<Value>, code: i64) -> Answer { Answer { jsonrpc: TwoPointZero, id: id.into(), result: None, error: Some(Fault { code }) } }

// --- [SERVE]

#[test]
fn serve_answers_each_line_of_one_connection_as_json_rpc_two() -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let socket = socket(home.path());
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    drop(UnixListener::bind(&socket)?);
    assert!(fs_err::exists(&socket)?, "dropping a listener leaves its socket file");
    let (mut serve, connection) = served(home.path(), &[])?;
    connection.set_read_timeout(Some(Duration::from_secs(5)))?;
    let (written, want): (Vec<_>, Vec<_>) = [
        (hold(7), vec![held(7)]),
        (hold("a"), vec![held("a")]),
        (line(r#"{"jsonrpc":"2.0","id":8,"method":"release","params":{"label":"a"}}"#), vec![refused(8, -32601)]),
        (line(r#"{"jsonrpc":"2.0","id":10,"method":"hold","params":{}}"#), vec![refused(10, -32602)]),
        (line(r#"{"jsonrpc":"2.0","id":11,"method":"hold"}"#), vec![refused(11, -32602)]),
        (line(r#"{"jsonrpc":"2.0","id":12,"method":"hold","params":{"label":""}}"#), vec![refused(12, -32602)]),
        (line(r#"{"jsonrpc":"2.0","id":13,"method":"hold","params":{"label":"a","by":"b"}}"#), vec![refused(13, -32602)]),
        (line(r#"{"jsonrpc":"2.0","id":16,"method":"hold","params":["a"]}"#), vec![refused(16, -32602)]),
        (line(r#"{"jsonrpc":"2.0","id":9}"#), vec![refused(Value::Null, -32600)]),
        (line(format!(r#"["2.0",15,"hold",{{"label":"{LABEL}"}}]"#)), vec![refused(Value::Null, -32600)]),
        (line(format!(r#"{{"jsonrpc":"2.0","id":14,"method":"hold","params":{{"label":"{LABEL}"}}}} and more"#)), vec![refused(Value::Null, -32700)]),
        (line("hold me"), vec![refused(Value::Null, -32700)]),
        (line("a".repeat(1 << 20)), vec![refused(Value::Null, -32700)]),
        (line("a".repeat((1 << 20) + 1)), vec![refused(Value::Null, -32007)]),
        (hold(1), vec![held(1)]),
        (line([b'{', 0xFF, 0xFE, b'}']), vec![refused(Value::Null, -32700)]),
        (hold(2), vec![held(2)]),
        ([line("hold me"), hold(3)].concat(), vec![refused(Value::Null, -32700), held(3)]),
    ]
    .into_iter()
    .unzip();
    let mut reader = BufReader::new(&connection);
    let got = iter::zip(&written, &want)
        .map(|(bytes, answers)| {
            (&connection).write_all(bytes)?;
            let mut answer = String::new();
            answers.iter().map(|_| reader.read_line(&mut answer).and_then(|_| decoded(&answer.split_off(0)))).collect::<io::Result<Vec<Answer>>>()
        })
        .collect::<io::Result<Vec<_>>>();
    serve.kill()?;
    serve.wait()?;
    let lines = written.iter().map(|bytes| String::from_utf8_lossy(bytes.get(..80).unwrap_or(bytes)).into_owned()).collect::<Vec<_>>();
    assert_eq!(got?, want, "JSON-RPC 2.0 answers to each write in turn: {lines:#?}");
    Ok(())
}

#[test]
fn second_serve_exits_while_the_first_holds_the_lock() -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let (mut first, _connection) = served(home.path(), &[])?;
    let second = engine(home.path(), "serve").output();
    first.kill()?;
    first.wait()?;
    let second = second?;
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "a second `serve` exits: {stderr}");
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    assert!(lock.to_str().is_some_and(|named| stderr.contains(named)), "stderr names the lock the first holds: {stderr}");
    Ok(())
}

#[test]
fn serve_exits_idle_only_once_no_caller_holds_its_socket_lock() -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let holding = fs_err::File::create(kept(EngineHome::User(home.path()), Own::SocketLock { version: VERSION }))?;
    holding.lock_shared()?;
    let (mut serve, connection) = served(home.path(), &["--idle", "0s"])?;
    let answer = answered(&connection, &line("hold me"));
    drop((connection, holding));
    let ended = serve.wait()?;
    assert_eq!(
        (answer?, ExitCode::try_from(ended), fs_err::exists(socket(home.path()))?),
        (refused(Value::Null, -32700), Ok(ExitCode::Ok), false),
        "`serve --idle 0s` answers while a caller holds its socket's lock, then exits and removes its socket once it is released"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn hold_of_a_label_whose_removal_runs_is_answered_once_it_ends() -> io::Result<()> {
    let home = TempDir::new()?;
    let docker = daemon(home.path())?.ok_or(io::ErrorKind::NotFound)?;
    let (mut serve, first) = served(home.path(), &["--due", "0s"])?;
    drop(docker.accept()?);
    let holding = answered(&first, &hold(1))?;
    drop(first);
    let (listing, _) = docker.accept()?;
    let second = UnixStream::connect(socket(home.path()))?;
    (&second).write_all(&hold(2))?;
    let third = UnixStream::connect(socket(home.path()))?;
    let other = answered(&third, &line(json!({ "jsonrpc": "2.0", "id": 3, "method": "hold", "params": { "label": "another" } }).to_string()))?;
    second.set_nonblocking(true)?;
    let mut early = String::new();
    let waited = BufReader::new(&second).read_line(&mut early).map_err(|error| error.kind());
    second.set_nonblocking(false)?;
    let answering = thread::spawn(move || {
        iter::chain([Ok(listing)], docker.incoming()).take(3).try_for_each(|connection| {
            let connection = connection?;
            let mut asked = String::new();
            let mut reader = BufReader::new(&connection);
            iter::from_fn(|| {
                let read = reader.read_line(&mut asked);
                (!matches!(read, Ok(size) if size <= 2 || asked.ends_with("\r\n\r\n"))).then_some(read.map(drop))
            })
            .collect::<io::Result<()>>()?;
            let body = if asked.contains("/volumes") { r#"{"Volumes":[],"Warnings":[]}"# } else { "[]" };
            (&connection).write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
        })
    });
    second.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut late = String::new();
    let answer = BufReader::new(&second).read_line(&mut late).and_then(|_| decoded::<Answer>(&late));
    serve.kill()?;
    serve.wait()?;
    answering.join().map_err(|_| io::Error::other("the answering thread panicked"))??;
    assert_eq!(
        (holding, other, waited, answer.map_err(|error| error.kind())),
        (held(1), Answer { result: Some("another".to_owned()), ..held(3) }, Err(io::ErrorKind::WouldBlock), Ok(held(2))),
        "a hold, a later hold of another label answered while the removal runs and the first label's waits, and its answer once the removal ends"
    );
    Ok(())
}

#[rstest]
#[case::warnings_alone(&[], &[], false)]
#[case::information_under_v(&["-v"], &[], true)]
#[case::zirbana_log_in_place_of_the_default(&[], &[("ZIRBANA_LOG", "info")], true)]
#[case::zirbana_log_in_place_of_v(&["-v"], &[("ZIRBANA_LOG", "warn")], false)]
fn serve_logs_each_label_it_holds_at_information(#[case] flags: &[&str], #[case] variables: &[(&str, &str)], #[case] logged: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let mut serve = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"))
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
    let answer = UnixStream::connect(socket(home.path())).and_then(|connection| answered(&connection, &hold(1)));
    serve.kill()?;
    let ended = serve.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!((answer?, stderr.contains(LABEL)), (held(1), logged), "{flags:?} {variables:?}: {stderr}");
    Ok(())
}

// --- [ATTACH]

#[test]
fn attach_holds_its_runners_label_and_serves_until_its_input_closes() -> io::Result<()> {
    let runner = || {
        let parent = sysinfo::Pid::from_u32(parent_id());
        let mut system = System::new().map_err(io::Error::other)?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), false, ProcessRefreshKind::nothing());
        let start = system.process(parent).map(Process::start_time).ok_or_else(|| io::Error::other(format!("no process {parent}")))?;
        let namespace = cfg_select! {
            target_os = "linux" => Some(std::os::unix::fs::MetadataExt::ino(&fs_err::metadata("/proc/self/ns/pid")?)),
            _ => None,
        };
        Ok::<_, io::Error>(label(parent_id(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned(), namespace))
    };
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let (mut serve, _connection) = served(home.path(), &[])?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut output = attach.stdout.take().map(BufReader::new).ok_or_else(|| io::Error::other("no output"))?;
    let (mut first, mut second) = (String::new(), String::new());
    output.read_line(&mut first)?;
    attach.stdin.as_mut().ok_or_else(|| io::Error::other("no input"))?.write_all(&line(r#"{"jsonrpc":"2.0","id":1,"method":"open"}"#))?;
    output.read_line(&mut second)?;
    drop(attach.stdin.take());
    let ended = attach.wait_with_output();
    serve.kill()?;
    serve.wait()?;
    let ended = ended?;
    assert_eq!(
        (decoded::<Answer>(&first)?, decoded::<Answer>(&second)?, ExitCode::try_from(ended.status)),
        (Answer { result: Some(runner()?.into_inner()), ..held(0) }, refused(1, -32601), Ok(ExitCode::Ok)),
        "`attach` prints the hold of this test's runner, answers a line while it holds, and ends once its input closes: {}",
        String::from_utf8_lossy(&ended.stderr)
    );
    Ok(())
}

#[rstest]
#[case::started(|_: &Path| Ok(None), false)]
#[case::failed_at_its_lock(|lock: &Path| fs_err::create_dir_all(lock).map(|()| None), true)]
#[case::refused_the_lock_another_serve_holds(
    |lock: &Path| {
        let held = fs_err::File::create(lock)?;
        held.try_lock()?;
        Ok(Some(held))
    },
    true
)]
fn attach_starts_serve_and_reads_its_one_line(#[case] arranged: fn(&Path) -> io::Result<Option<fs_err::File>>, #[case] refused: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let holding = arranged(&lock)?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut line = String::new();
    let read = attach.stdout.take().map(|stdout| BufReader::new(stdout).read_line(&mut line)).transpose();
    drop(attach.stdin.take());
    let ended = attach.wait_with_output()?;
    drop(holding);
    let listening = match UnixStream::connect(socket(home.path())) {
        Ok(peer) => {
            let pid = peer.peer_cred()?.pid.and_then(Pid::from_raw).ok_or(io::ErrorKind::NotFound)?;
            kill_process(pid, Signal::KILL)?;
            fs_err::File::open(&lock)?.lock()?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }?;
    let stderr = String::from_utf8_lossy(&ended.stderr).into_owned();
    read?;
    let outcome = (ExitCode::try_from(ended.status), line.contains(r#""result":""#), lock.to_str().is_some_and(|named| stderr.contains(named)), listening);
    let want = if refused { (Ok(ExitCode::Protocol), false, true, false) } else { (Ok(ExitCode::Ok), true, false, true) };
    assert_eq!(outcome, want, "the exit, a printed hold, the lock its start names, and the `serve` it left: {line}{stderr}");
    Ok(())
}

#[rstest]
#[case::refused(Some(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"no"}}"#), true)]
#[case::another_label(Some(r#"{"jsonrpc":"2.0","id":0,"result":"another"}"#), true)]
#[case::another_id(Some(r#"{"jsonrpc":"2.0","id":1,"result":"<label>"}"#), true)]
#[case::no_version(Some(r#"{"id":0,"result":"<label>"}"#), true)]
#[case::text_after_its_answer(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"} and more"#), true)]
#[case::closed_after_its_answer(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"}"#), false)]
#[case::closed_before_its_answer(None, false)]
fn attach_refuses_an_answer_that_holds_nothing_and_a_close_while_it_holds(#[case] answer: Option<&str>, #[case] holding: bool) -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let listener = UnixListener::bind(socket(home.path()))?;
    let mut attach = engine(home.path(), "attach").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let (connection, _) = listener.accept()?;
    let mut request = String::new();
    BufReader::new(&connection).read_line(&mut request)?;
    let Asked { params: Held { label: asked } } = decoded(&request)?;
    answer.map(|answered| (&connection).write_all(&line(answered.replace("<label>", &asked)))).transpose()?;
    let open = holding.then_some(connection);
    let input = attach.stdin.take();
    let ended = attach.wait_with_output()?;
    drop((input, open));
    assert_eq!(ExitCode::try_from(ended.status), Ok(ExitCode::Protocol), "{answer:?}: {}", String::from_utf8_lossy(&ended.stderr));
    Ok(())
}

#[test]
fn attach_answers_each_line_of_its_input_and_refuses_what_no_fixture_serves() -> io::Result<()> {
    let home = TempDir::new()?;
    let _docker = daemon(home.path())?;
    let (mut attach, connection) = attached(home.path(), home.path())?;
    let lines = [
        line("not json"),
        line([b'{', 0xFF, 0xFE, b'}']),
        line("a".repeat((1 << 20) + 1)),
        line(json!({ "jsonrpc": "2.0", "id": 1, "method": "open" }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 2, "method": "fixture", "params": { "request": { "postgres": { "bogus": true } }, "instance": "shared" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 3, "method": "fixture", "params": { "request": "cache", "instance": "every" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 4, "method": "fixture", "params": { "request": { "stream": {} }, "instance": "shared" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 5, "method": "fixture", "params": { "request": "queue", "instance": "own" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 6, "method": "release", "params": { "handle": 7 } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 7, "method": "hold", "params": { "label": LABEL } }).to_string()),
    ];
    let mut input = attach.stdin.take().ok_or_else(|| io::Error::other("no input"))?;
    lines.iter().try_for_each(|line| input.write_all(line))?;
    drop(input);
    let ended = attach.wait_with_output()?;
    drop(connection);
    let refusals = ended.stdout.lines().skip(1).map(|answer| decoded::<Refused>(&answer?)).collect::<io::Result<Vec<_>>>()?;
    let mut answers = refusals.into_iter().map(|Refused { id, error: Stated { code, message: _, data } }| (id, code, data)).collect::<Vec<_>>();
    answers.sort_unstable();
    let at = |path: &str| Some(path.to_owned());
    let expected = vec![
        (None, -32700, None),
        (None, -32700, None),
        (None, -32007, None),
        (Some(1), -32601, None),
        (Some(2), -32602, at("request.postgres.bogus")),
        (Some(3), -32602, at("instance")),
        (Some(4), -32603, None),
        (Some(5), -32603, None),
        (Some(6), -32602, at("handle")),
        (Some(7), -32601, None),
    ];
    assert_eq!((answers, ExitCode::try_from(ended.status)), (expected, Ok(ExitCode::Ok)), "{}", String::from_utf8_lossy(&ended.stderr));
    Ok(())
}

#[rstest]
#[case::under_a_root_through_a_link(&["repo"], "link/apps/api.Tests/bin/Debug/net11.0", "repo")]
#[case::in_a_recorded_worktree_nested_in_its_checkout(&["repo", "repo/.worktrees/w"], "repo/.worktrees/w/apps/api", "repo/.worktrees/w")]
#[case::in_an_unrecorded_worktree_nested_in_its_checkout(&["repo"], "repo/.worktrees/v/apps/api", "repo")]
#[case::under_no_root(&[], "repo/apps/api", "repo/apps/api")]
fn attach_reads_a_structure_folder_from_the_deepest_recorded_root_above_its_folder(#[case] roots: &[&str], #[case] working: &str, #[case] read_from: &str) -> io::Result<()> {
    let (home, made) = (TempDir::new()?, TempDir::new()?);
    let _docker = daemon(home.path())?;
    let tree = fs_err::canonicalize(&made)?;
    let folders = ["repo/apps/api.Tests/bin/Debug/net11.0", "repo/apps/api", "repo/.worktrees/w/apps/api", "repo/.worktrees/v/apps/api"];
    folders.iter().try_for_each(|within| fs_err::create_dir_all(tree.join(within)))?;
    fs_err::os::unix::fs::symlink(tree.join("repo"), tree.join("link"))?;
    roots.iter().map(|root| tree.join(root)).try_for_each(|root| {
        let entry = kept(EngineHome::User(home.path()), Own::Root { root: &root });
        fs_err::create_dir_all(entry.parent().ok_or(io::ErrorKind::NotFound)?)?;
        fs_err::write(entry, root.as_os_str().as_encoded_bytes())
    })?;
    let (mut attach, connection) = attached(home.path(), &tree.join(working))?;
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "fixture", "params": { "request": { "postgres": { "structure": "db" } }, "instance": "shared" } });
    let mut input = attach.stdin.take().ok_or_else(|| io::Error::other("no input"))?;
    input.write_all(&line(request.to_string()))?;
    drop(input);
    let ended = attach.wait_with_output()?;
    drop(connection);
    let answer = ended.stdout.lines().nth(1).ok_or(io::ErrorKind::UnexpectedEof)??;
    let Refused { id, error: Stated { code, message, data: _ } } = decoded(&answer)?;
    let folder = tree.join(read_from).join("db");
    let named = folder.to_str().is_some_and(|spelled| message.contains(&format!("`{spelled}`")));
    assert_eq!((id, code, named), (Some(1), -32603, true), "from `{working}`, the walk reads `{}`: {message}", folder.display());
    Ok(())
}
