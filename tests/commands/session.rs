use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use jsonrpsee_types::TwoPointZero;
use rstest::rstest;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tempfile::TempDir;
use tiny_http::{Method, Request, Response, Server};
use zirbana_document::read;
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_session::label;

use super::{DEADLINE, Process, accepted, bounded, until};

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

struct Docker {
    server: Arc<Server>,
    task: Option<JoinHandle<()>>,
}

struct Served {
    child: Child,
    log: BufReader<UnixStream>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

impl Docker {
    fn start(home: &Path, mut removal: Option<mpsc::Sender<Request>>) -> io::Result<Self> {
        let server = Arc::new(Server::http_unix(&home.join("docker.sock")).map_err(io::Error::other)?);
        let peer = Arc::clone(&server);
        let task = thread::spawn(move || {
            peer.incoming_requests().for_each(|request| {
                let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
                let answer = match (request.method(), path) {
                    (Method::Get, path)
                        if path.ends_with("/networks")
                            && query.contains(LABEL)
                            && let Some(entered) = removal.take() =>
                    {
                        if let Err(mpsc::SendError(request)) = entered.send(request) {
                            drop(request.respond(Response::empty(503)));
                        }
                        return;
                    }
                    (Method::Get, path) if path.ends_with("/networks") || path.ends_with("/containers/json") => Response::from_string("[]"),
                    (Method::Get, path) if path.ends_with("/volumes") => Response::from_string(r#"{"Volumes":[],"Warnings":[]}"#),
                    _ => Response::from_string(r#"{"message":"unexpected Docker request"}"#).with_status_code(404),
                };
                drop(request.respond(answer));
            })
        });
        Ok(Self { server, task: Some(task) })
    }
}

impl Drop for Docker {
    fn drop(&mut self) {
        self.server.unblock();
        drop(self.task.take().map(JoinHandle::join));
    }
}

impl Served {
    fn wait(&mut self) -> io::Result<ExitStatus> { until(|| self.child.try_wait(), "the session process to exit") }

    fn held(&mut self, label: &str) -> io::Result<()> {
        (&mut self.log)
            .lines()
            .find_map(|line| match line {
                Ok(line) if line.contains("held") && line.contains(label) => Some(Ok(())),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .transpose()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, format!("waiting for the hold of {label}")))
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

fn socket(home: &Path) -> PathBuf { kept(EngineHome::User(home), Own::Socket { version: VERSION }) }

fn session(home: &Path, flags: &[&str], role: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command
        .args(flags)
        .args(["session", role])
        .env("HOME", home)
        .env("DOCKER_HOST", format!("unix://{}", home.join("docker.sock").display()))
        .env_remove("DOCKER_CONTEXT")
        .env_remove("ZIRBANA_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

fn connected(home: &Path) -> io::Result<UnixStream> { bounded(UnixStream::connect(socket(home))?) }

fn served(home: &Path, flags: &[&str], waits: &[&str]) -> io::Result<(Served, UnixStream)> {
    let ((stdout, output), (stderr, errors)) = (UnixStream::pair()?, UnixStream::pair()?);
    let log = BufReader::new(bounded(stderr)?);
    let child = session(home, flags, "serve").args(waits).stdout(OwnedFd::from(output)).stderr(OwnedFd::from(errors)).spawn()?;
    let serve = Served { child, log };
    let mut started = String::new();
    BufReader::new(bounded(stdout)?).read_line(&mut started)?;
    let answer: Answer = decoded(&started)?;
    assert_eq!(answer, Answer { jsonrpc: TwoPointZero, id: Value::Null, result: Some("listening".to_owned()), error: None }, "{started}");
    Ok((serve, connected(home)?))
}

fn attached(home: &Path, folder: &Path) -> io::Result<(Process, UnixStream)> {
    fs_err::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Session)))?;
    let listener = UnixListener::bind(socket(home))?;
    listener.set_nonblocking(true)?;
    let attach = Process::start(session(home, &[], "attach").current_dir(folder).stdin(Stdio::piped()), Some(tempfile::tempfile()?))?;
    let connection = accepted(&listener)?;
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
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let socket = socket(home.path());
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    drop(UnixListener::bind(&socket)?);
    let (_serve, connection) = served(home.path(), &[], &[])?;
    let requests = [
        hold(7),
        line(r#"{"jsonrpc":"2.0","id":8,"method":"release","params":{"label":"a"}}"#),
        line(r#"{"jsonrpc":"2.0","id":10,"method":"hold","params":{}}"#),
        line("not json"),
        line("a".repeat((1 << 20) + 1)),
        hold("again"),
    ];
    let expected = [held(7), refused(8, -32601), refused(10, -32602), refused(Value::Null, -32700), refused(Value::Null, -32007), held("again")];
    requests.iter().try_for_each(|request| (&connection).write_all(request))?;
    let received = BufReader::new(&connection).lines().take(expected.len()).map(|line| decoded::<Answer>(&line?)).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(received, expected, "the same connection handles each line and recovers after a refused one");
    Ok(())
}

#[test]
fn second_serve_exits_while_the_first_holds_the_lock() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let (_first, _connection) = served(home.path(), &[], &[])?;
    let second = Process::session(&mut session(home.path(), &[], "serve"))?.output()?;
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "a second `serve` exits: {stderr}");
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    assert!(lock.to_str().is_some_and(|named| stderr.contains(named)), "stderr names the lock the first holds: {stderr}");
    Ok(())
}

#[test]
fn serve_exits_idle_only_once_no_caller_holds_its_socket_lock() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let holding = fs_err::File::create(kept(EngineHome::User(home.path()), Own::SocketLock { version: VERSION }))?;
    holding.lock_shared()?;
    let (mut serve, connection) = served(home.path(), &[], &["--idle", "0s"])?;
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

#[test]
fn hold_of_a_label_whose_removal_runs_is_answered_once_it_ends() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let (entered, removing) = mpsc::channel();
    let _docker = Docker::start(home.path(), Some(entered))?;
    let (mut serve, first) = served(home.path(), &["-v"], &["--due", "0s"])?;
    assert_eq!(answered(&first, &hold(1))?, held(1));
    serve.held(LABEL)?;
    drop(first);
    let removal = removing.recv_timeout(DEADLINE).map_err(io::Error::other)?;

    let mut second = BufReader::new(connected(home.path())?);
    second.get_mut().write_all(&hold(2))?;
    serve.held(LABEL)?;
    let other = connected(home.path())?;
    let request = line(json!({ "jsonrpc": "2.0", "id": 3, "method": "hold", "params": { "label": "another" } }).to_string());
    assert_eq!(answered(&other, &request)?, Answer { result: Some("another".to_owned()), ..held(3) });

    second.get_ref().set_nonblocking(true)?;
    let early = second.fill_buf().map(|bytes| String::from_utf8_lossy(bytes).into_owned());
    second.get_ref().set_nonblocking(false)?;
    assert!(matches!(&early, Err(error) if error.kind() == io::ErrorKind::WouldBlock), "the held label answered during removal: {early:?}");
    removal.respond(Response::from_string("[]"))?;
    let mut late = String::new();
    second.read_line(&mut late)?;
    assert_eq!(decoded::<Answer>(&late)?, held(2));
    Ok(())
}

// --- [ATTACH]

#[test]
fn attach_holds_its_runners_label_and_serves_until_its_input_closes() -> io::Result<()> {
    let runner = |group| {
        let parent = sysinfo::Pid::from_u32(parent_id());
        let mut system = System::new().map_err(io::Error::other)?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), false, ProcessRefreshKind::nothing());
        let start = system.process(parent).map(sysinfo::Process::start_time).ok_or_else(|| io::Error::other(format!("no process {parent}")))?;
        let namespace = cfg_select! {
            target_os = "linux" => Some(std::os::unix::fs::MetadataExt::ino(&fs_err::metadata("/proc/self/ns/pid")?)),
            _ => None,
        };
        Ok::<_, io::Error>(label(parent_id(), start, group, namespace))
    };
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let (_serve, _connection) = served(home.path(), &[], &[])?;
    let (output, stream) = UnixStream::pair()?;
    let mut output = BufReader::new(bounded(output)?);
    let mut attach = Process::start(session(home.path(), &[], "attach").stdin(Stdio::piped()).stdout(OwnedFd::from(stream)), None)?;
    let group = attach.child.id();
    let (mut first, mut second) = (String::new(), String::new());
    output.read_line(&mut first)?;
    attach.child.stdin.as_mut().ok_or_else(|| io::Error::other("no input"))?.write_all(&line(r#"{"jsonrpc":"2.0","id":1,"method":"open"}"#))?;
    output.read_line(&mut second)?;
    drop(attach.child.stdin.take());
    let ended = attach.output()?;
    assert_eq!(
        (decoded::<Answer>(&first)?, decoded::<Answer>(&second)?, ExitCode::try_from(ended.status)),
        (Answer { result: Some(runner(group)?.into_inner()), ..held(0) }, refused(1, -32601), Ok(ExitCode::Ok)),
        "`attach` prints the hold of this test's runner, answers a line while it holds, and ends once its input closes: {}",
        String::from_utf8_lossy(&ended.stderr)
    );
    Ok(())
}

#[rstest]
#[case::lock_path_is_a_directory(true, "Is a directory")]
#[case::another_process_holds_the_lock(false, "another session process holds")]
fn attach_reports_why_the_session_process_could_not_start(#[case] directory: bool, #[case] refused: &str) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let held = if directory {
        fs_err::create_dir(&lock)?;
        None
    } else {
        let held = fs_err::File::create(&lock)?;
        held.try_lock()?;
        Some(held)
    };
    let output = Process::start(&mut session(home.path(), &[], "attach"), Some(tempfile::tempfile()?))?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Protocol), b"".as_slice()), "{stderr}");
    assert!(stderr.contains("refused its start") && stderr.contains(refused) && stderr.contains(&lock.display().to_string()), "{stderr}");
    drop(held);
    Ok(())
}

#[rstest]
#[case::refused(Some(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"label rejected"}}"#), true, "refused its hold of the session label: label rejected")]
#[case::another_label(Some(r#"{"jsonrpc":"2.0","id":0,"result":"another"}"#), true, "answered with no hold")]
#[case::another_id(Some(r#"{"jsonrpc":"2.0","id":1,"result":"<label>"}"#), true, "answered with no hold")]
#[case::text_after_its_answer(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"} and more"#), true, "could not read the session process's answer")]
#[case::closed_after_its_answer(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"}"#), false, "closed its hold of the session label")]
#[case::closed_before_its_answer(None, false, "closed its hold of the session label")]
fn attach_reports_the_protocol_failure_that_ended_its_hold(#[case] answer: Option<&str>, #[case] holding: bool, #[case] want: &str) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Session)))?;
    let listener = UnixListener::bind(socket(home.path()))?;
    listener.set_nonblocking(true)?;
    let mut attach = Process::start(session(home.path(), &[], "attach").stdin(Stdio::piped()), None)?;
    let connection = accepted(&listener)?;
    let mut request = String::new();
    BufReader::new(&connection).read_line(&mut request)?;
    let Asked { params: Held { label: asked } } = decoded(&request)?;
    answer.map(|answered| (&connection).write_all(&line(answered.replace("<label>", &asked)))).transpose()?;
    let open = holding.then_some(connection);
    let input = attach.child.stdin.take();
    let ended = attach.output()?;
    drop((input, open));
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ExitCode::try_from(ended.status), Ok(ExitCode::Protocol), "{answer:?}: {stderr}");
    assert!(stderr.contains(want), "{answer:?}: {stderr}");
    Ok(())
}

#[test]
fn attach_answers_each_line_of_its_input_and_refuses_what_no_fixture_serves() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let (mut attach, connection) = attached(home.path(), home.path())?;
    let lines = [
        line(json!({ "jsonrpc": "2.0", "id": 2, "method": "fixture", "params": { "request": { "postgres": { "bogus": true } }, "instance": "shared" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 3, "method": "fixture", "params": { "request": "cache", "instance": "every" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 4, "method": "fixture", "params": { "request": { "stream": {} }, "instance": "shared" } }).to_string()),
        line(json!({ "jsonrpc": "2.0", "id": 6, "method": "release", "params": { "handle": 7 } }).to_string()),
    ];
    let mut input = attach.child.stdin.take().ok_or_else(|| io::Error::other("no input"))?;
    lines.iter().try_for_each(|line| input.write_all(line))?;
    drop(input);
    let ended = attach.output()?;
    drop(connection);
    let refusals = ended.stdout.lines().skip(1).map(|answer| decoded::<Refused>(&answer?)).collect::<io::Result<Vec<_>>>()?;
    let stream = refusals.iter().find(|answer| answer.id == Some(4)).ok_or(io::ErrorKind::UnexpectedEof)?;
    assert!(stream.error.message.contains("makes no fixture of a stream"), "{stream:?}");
    let mut answers = refusals.into_iter().map(|Refused { id, error: Stated { code, message: _, data } }| (id, code, data)).collect::<Vec<_>>();
    answers.sort_unstable();
    let at = |path: &str| Some(path.to_owned());
    let expected = vec![(Some(2), -32602, at("request.postgres.bogus")), (Some(3), -32602, at("instance")), (Some(4), -32603, None), (Some(6), -32602, at("handle"))];
    assert_eq!((answers, ExitCode::try_from(ended.status)), (expected, Ok(ExitCode::Ok)), "{}", String::from_utf8_lossy(&ended.stderr));
    Ok(())
}

#[rstest]
#[case::under_a_root_through_a_link(&["repo"], "link/apps/api.Tests/bin/Debug/net11.0", "repo")]
#[case::in_a_recorded_worktree_nested_in_its_checkout(&["repo", "repo/.worktrees/w"], "repo/.worktrees/w/apps/api", "repo/.worktrees/w")]
#[case::in_an_unrecorded_worktree_nested_in_its_checkout(&["repo"], "repo/.worktrees/v/apps/api", "repo")]
#[case::under_no_root(&[], "repo/apps/api", "repo/apps/api")]
fn attach_reads_a_structure_folder_from_the_deepest_recorded_root_above_its_folder(#[case] roots: &[&str], #[case] working: &str, #[case] read_from: &str) -> io::Result<()> {
    let (home, made) = (TempDir::new_in("/tmp")?, TempDir::new_in("/tmp")?);
    let _docker = Docker::start(home.path(), None)?;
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
    let mut input = attach.child.stdin.take().ok_or_else(|| io::Error::other("no input"))?;
    input.write_all(&line(request.to_string()))?;
    drop(input);
    let ended = attach.output()?;
    drop(connection);
    let answer = ended.stdout.lines().nth(1).ok_or(io::ErrorKind::UnexpectedEof)??;
    let Refused { id, error: Stated { code, message, data: _ } } = decoded(&answer)?;
    let folder = tree.join(read_from).join("db");
    let named = folder.to_str().is_some_and(|spelled| message.contains(&format!("`{spelled}`")));
    assert_eq!((id, code, named), (Some(1), -32603, true), "from `{working}`, the walk reads `{}`: {message}", folder.display());
    Ok(())
}
