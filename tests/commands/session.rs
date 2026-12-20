use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tiny_http::{Method, Request, Response, Server};
use zirbana_plan::folder::{EngineHome, Own, kept};

use super::{DEADLINE, Process, accepted, bounded, engine};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LABEL: &str = "workbench";

struct Docker {
    server: Arc<Server>,
    task: Option<JoinHandle<()>>,
}

impl Docker {
    fn start(home: &Path, mut gated: Option<mpsc::Sender<Request>>) -> io::Result<Self> {
        let server = Arc::new(Server::http_unix(&home.join("docker.sock")).map_err(io::Error::other)?);
        let peer = Arc::clone(&server);
        let task = thread::spawn(move || {
            peer.incoming_requests().for_each(|request| {
                let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
                let answer = match (request.method(), path) {
                    (Method::Get, path)
                        if path.ends_with("/networks")
                            && query.contains(LABEL)
                            && let Some(client) = gated.take() =>
                    {
                        if let Err(mpsc::SendError(request)) = client.send(request) {
                            drop(request.respond(Response::empty(503)));
                        }
                        return;
                    }
                    (Method::Get, path) if path.ends_with("/networks") || path.ends_with("/containers/json") => Response::from_string("[]"),
                    (Method::Get, path) if path.ends_with("/volumes") => Response::from_string(r#"{"Volumes":[],"Warnings":[]}"#),
                    _ => Response::from_string(r#"{"message":"unexpected fixture Docker operation"}"#).with_status_code(404),
                };
                drop(request.respond(answer));
            });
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

struct Session {
    daemon: Process,
    log: BufReader<UnixStream>,
}

impl Session {
    fn start(home: &Path, flags: &[&str], waits: &[&str]) -> io::Result<Self> {
        let ((stdout, output), (stderr, errors)) = (UnixStream::pair()?, UnixStream::pair()?);
        let log = BufReader::new(bounded(stderr)?);
        let daemon = Process::detached(engine(home).args(flags).args(["session", "serve"]).args(waits).stdout(OwnedFd::from(output)).stderr(OwnedFd::from(errors)))?;
        let started = receive(&mut BufReader::new(bounded(stdout)?))?;
        assert_eq!(started, json!({"jsonrpc":"2.0", "id":null, "result":"listening"}), "the session announces that it owns a listening socket");
        Ok(Self { daemon, log })
    }

    fn observed(&mut self, message: &str, label: &str) -> io::Result<()> {
        (&mut self.log)
            .lines()
            .find_map(|line| match line {
                Ok(line) if line.contains(message) && line.contains(label) => Some(Ok(())),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .transpose()?
            .ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, format!("waiting for {message} for {label}")))
    }
}

fn socket(home: &Path) -> PathBuf { kept(EngineHome::User(home), Own::Socket { version: VERSION }) }

fn connected(home: &Path) -> io::Result<BufReader<UnixStream>> { Ok(BufReader::new(bounded(UnixStream::connect(socket(home))?)?)) }

fn listener(home: &Path) -> io::Result<UnixListener> {
    let socket = socket(home);
    fs_err::create_dir_all(socket.parent().ok_or(ErrorKind::NotFound)?)?;
    let listener = UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn attach(home: &Path, folder: &Path) -> Command {
    let mut command = engine(home);
    command.args(["session", "attach"]).current_dir(folder).stdin(Stdio::piped());
    command
}

fn asked(connection: &mut BufReader<UnixStream>) -> io::Result<String> {
    let request = receive(connection)?;
    let label = request.pointer("/params/label").and_then(Value::as_str).filter(|label| !label.is_empty()).ok_or(ErrorKind::InvalidData)?;
    assert_eq!(request, json!({"jsonrpc":"2.0", "id":0, "method":"hold", "params":{"label":label}}), "attach requests a hold over the session socket");
    Ok(label.to_owned())
}

fn attached(home: &Path, folder: &Path) -> io::Result<(Process, BufReader<UnixStream>, Value)> {
    let listener = listener(home)?;
    let attach = Process::start(&mut attach(home, folder), Some(tempfile::tempfile()?))?;
    let mut connection = BufReader::new(accepted(&listener)?);
    let label = asked(&mut connection)?;
    let answer = held(json!(0), &label);
    writeln!(connection.get_mut(), "{answer}")?;
    Ok((attach, connection, answer))
}

fn receive(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut text = String::new();
    match reader.read_line(&mut text)? {
        0 => Err(ErrorKind::UnexpectedEof.into()),
        _ => serde_json::from_str(&text).map_err(io::Error::other),
    }
}

fn held(id: Value, label: &str) -> Value { json!({"jsonrpc":"2.0", "id":id, "result":label}) }

fn hold(connection: &mut BufReader<UnixStream>, id: Value, label: &str) -> io::Result<()> {
    let request = json!({"jsonrpc":"2.0", "id":id, "method":"hold", "params":{"label":label}});
    writeln!(connection.get_mut(), "{request}")
}

// --- [SERVE] ---------------------------------------------------------------------------

#[test]
fn one_session_connection_recovers_after_distinct_malformed_frames() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    drop(listener(home.path())?);
    let _session = Session::start(home.path(), &[], &[])?;
    let mut connection = connected(home.path())?;
    hold(&mut connection, json!(7), LABEL)?;
    let frames = [
        (b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"release\",\"params\":{\"label\":\"foreign\"}}".to_vec(), json!(8), -32601),
        (b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"hold\",\"params\":{}}".to_vec(), json!(10), -32602),
        (b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"hold\",\"params\":{\"label\":\"\",\"foreign\":true}}".to_vec(), json!(11), -32602),
        (b"{\"jsonrpc\":\"2.0\",\"id\":12}".to_vec(), Value::Null, -32600),
        (vec![b'{', 0xFF, b'}'], Value::Null, -32700),
        (vec![b'a'; 1 << 20], Value::Null, -32700),
        (vec![b'a'; (1 << 20) + 1], Value::Null, -32007),
    ];
    frames.iter().try_for_each(|(frame, _, _)| {
        connection.get_mut().write_all(frame)?;
        connection.get_mut().write_all(b"\n")
    })?;
    hold(&mut connection, json!("again"), "workbench-two")?;
    assert_eq!(receive(&mut connection)?, held(json!(7), LABEL), "numeric request ID and first hold");
    frames.into_iter().try_for_each(|(frame, id, code)| {
        let reply = receive(&mut connection)?;
        assert_eq!(
            (reply.get("jsonrpc"), reply.get("id"), reply.pointer("/error/code"), reply.get("result")),
            (Some(&json!("2.0")), Some(&id), Some(&json!(code)), None),
            "{} bytes starting {:?}: {reply}",
            frame.len(),
            frame.first()
        );
        Ok::<_, io::Error>(())
    })?;
    assert_eq!(receive(&mut connection)?, held(json!("again"), "workbench-two"), "text request ID and a different label after all refusals");
    Ok(())
}

#[test]
fn a_second_server_reports_ownership_and_leaves_the_first_reachable() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let _first = Session::start(home.path(), &[], &[])?;
    let second = Process::session(engine(home.path()).args(["session", "serve"]))?.output()?;
    let stderr = String::from_utf8_lossy(&second.stderr);
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    let response = receive(&mut second.stdout.as_slice())?;
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "{stderr}");
    assert!(stderr.contains("another session process holds") && stderr.contains(&lock.display().to_string()), "{stderr}");
    assert_eq!((response.get("id"), response.pointer("/error/code")), (Some(&Value::Null), Some(&json!(-32603))), "startup refusal: {response}");
    let mut connection = connected(home.path())?;
    hold(&mut connection, json!("after"), LABEL)?;
    assert_eq!(receive(&mut connection)?, held(json!("after"), LABEL), "the original owner still answers its socket");
    Ok(())
}

#[test]
fn idle_exit_waits_for_the_socket_lock_and_unlinks_its_listener() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let lock = kept(EngineHome::User(home.path()), Own::SocketLock { version: VERSION });
    fs_err::create_dir_all(lock.parent().ok_or(ErrorKind::NotFound)?)?;
    let held = fs_err::File::create(lock)?;
    held.lock_shared()?;
    let mut session = Session::start(home.path(), &[], &["--idle", "0s"])?;
    let mut connection = connected(home.path())?;
    writeln!(connection.get_mut(), "not JSON")?;
    let answer = receive(&mut connection)?;
    assert_eq!((answer.get("id"), answer.pointer("/error/code")), (Some(&Value::Null), Some(&json!(-32700))), "{answer}");
    drop((connection, held));
    assert_eq!((ExitCode::try_from(session.daemon.wait()?), fs_err::exists(socket(home.path()))?), (Ok(ExitCode::Ok), false), "releasing the socket lock permits idle shutdown");
    Ok(())
}

#[test]
fn the_last_holder_starts_cleanup_and_only_its_label_waits_for_reuse() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let (entered, removing) = mpsc::channel();
    let _docker = Docker::start(home.path(), Some(entered))?;
    let mut session = Session::start(home.path(), &["-vv"], &["--due", "0s"])?;
    let (mut first, mut last) = (connected(home.path())?, connected(home.path())?);
    hold(&mut first, json!(1), LABEL)?;
    hold(&mut last, json!(2), LABEL)?;
    assert_eq!((receive(&mut first)?, receive(&mut last)?), (held(json!(1), LABEL), held(json!(2), LABEL)), "two acknowledged holders");

    drop(first);
    session.observed("released a session hold", LABEL)?;
    hold(&mut last, json!(3), LABEL)?;
    assert_eq!(receive(&mut last)?, held(json!(3), LABEL), "no removal blocks a surviving holder");

    drop(last);
    let removal = removing.recv_timeout(DEADLINE).map_err(io::Error::other)?;
    let mut rejoin = connected(home.path())?;
    hold(&mut rejoin, json!(4), LABEL)?;
    session.observed("held pending cleanup", LABEL)?;
    let mut other = connected(home.path())?;
    hold(&mut other, json!(5), "second-workbench")?;
    assert_eq!(receive(&mut other)?, held(json!(5), "second-workbench"), "the blocked removal did not stall another label");

    rejoin.get_ref().set_nonblocking(true)?;
    let early = rejoin.fill_buf().map(<[u8]>::to_vec);
    rejoin.get_ref().set_nonblocking(false)?;
    assert_eq!(early.as_ref().err().map(io::Error::kind), Some(ErrorKind::WouldBlock), "the cleaned label must wait for Docker: {early:?}");
    removal.respond(Response::from_string("[]"))?;
    assert_eq!(receive(&mut rejoin)?, held(json!(4), LABEL), "cleanup completion admits the waiting holder");
    Ok(())
}

// --- [ATTACH] --------------------------------------------------------------------------

#[test]
fn attach_owns_each_process_groups_hold_until_its_input_closes() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let mut session = Session::start(home.path(), &["-v"], &["--due", "0s"])?;
    let start = || -> io::Result<_> {
        let (read, write) = UnixStream::pair()?;
        let mut output = BufReader::new(bounded(read)?);
        let child = Process::start(attach(home.path(), home.path()).stdout(OwnedFd::from(write)), None)?;
        let answer = receive(&mut output)?;
        let label = answer.get("result").and_then(Value::as_str).filter(|label| !label.is_empty()).ok_or(ErrorKind::InvalidData)?;
        assert_eq!(answer, held(json!(0), label), "attach acknowledges the hold on stdout");
        Ok((child, output, label.to_owned()))
    };
    let (mut first, _output, first_label) = start()?;
    let (mut second, mut output, second_label) = start()?;
    assert_ne!(first_label, second_label, "two process groups using the same test runner hold independent sessions");
    drop(first.child.stdin.take());
    assert_eq!(ExitCode::try_from(first.wait()?), Ok(ExitCode::Ok), "first attach exited on EOF");
    session.observed("removed its objects", &first_label)?;

    let input = second.child.stdin.as_mut().ok_or(ErrorKind::NotConnected)?;
    writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":"already attached", "method":"open"}))?;
    let response = receive(&mut output)?;
    assert_eq!((response.get("id"), response.pointer("/error/code")), (Some(&json!("already attached")), Some(&json!(-32601))), "{response}");
    drop(second.child.stdin.take());
    assert_eq!(ExitCode::try_from(second.wait()?), Ok(ExitCode::Ok), "the surviving attach still responds until its own EOF");
    session.observed("removed its objects", &second_label)?;
    Ok(())
}

#[rstest]
#[case::directory(true, "Is a directory")]
#[case::owned_by_another_process(false, "another session process holds")]
fn attach_reports_the_native_session_start_failure(#[case] directory: bool, #[case] refused: &str) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let lock = kept(EngineHome::User(home.path()), Own::SessionLock { version: VERSION });
    fs_err::create_dir_all(lock.parent().ok_or(ErrorKind::NotFound)?)?;
    let guard = match directory {
        true => {
            fs_err::create_dir(&lock)?;
            None
        }
        false => {
            let held = fs_err::File::create(&lock)?;
            held.try_lock()?;
            Some(held)
        }
    };
    let output = Process::captured(attach(home.path(), home.path()).stdin(Stdio::null()))?;
    drop(guard);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Protocol), b"".as_slice()), "{stderr}");
    assert!(stderr.contains("during start") && stderr.contains(refused) && stderr.contains(&lock.display().to_string()), "{stderr}");
    Ok(())
}

#[rstest]
#[case::refused(Some(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"label rejected"}}"#), true, "refused the request: label rejected")]
#[case::wrong_label(Some(r#"{"jsonrpc":"2.0","id":0,"result":"foreign"}"#), true, "answered for label `foreign`")]
#[case::wrong_id(Some(r#"{"jsonrpc":"2.0","id":1,"result":"<label>"}"#), true, "answered for Number(1), expected Number(0)")]
#[case::no_protocol_version(Some(r#"{"id":0,"result":"<label>"}"#), true, "omitted the response protocol version")]
#[case::trailing_data(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"} and more"#), true, "trailing characters")]
#[case::closed_after_acknowledging(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"}"#), false, "closed before answering")]
#[case::closed_before_acknowledging(None, false, "closed before answering")]
fn attach_reports_the_specific_protocol_failure(#[case] reply: Option<&str>, #[case] holding: bool, #[case] cause: &str) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let listener = listener(home.path())?;
    let mut attach = Process::start(&mut attach(home.path(), home.path()), Some(tempfile::tempfile()?))?;
    let mut connection = BufReader::new(accepted(&listener)?);
    let label = asked(&mut connection)?;
    reply.map(|answer| writeln!(connection.get_mut(), "{}", answer.replace("<label>", &label))).transpose()?;
    let open = holding.then_some(connection);
    let ended = attach.output()?;
    drop(open);
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ExitCode::try_from(ended.status), Ok(ExitCode::Protocol), "{reply:?}: {stderr}");
    assert!(stderr.contains("during hold of the session label") && stderr.contains(cause), "{reply:?}: {stderr}");
    Ok(())
}

#[test]
fn attach_drains_fixture_refusals_after_eof_and_preserves_each_request_id() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let (mut attach, _lease, acknowledgement) = attached(home.path(), home.path())?;
    let mut input = attach.child.stdin.take().ok_or(ErrorKind::NotConnected)?;
    [
        json!({"jsonrpc":"2.0", "id":2, "method":"fixture", "params":{"request":{"postgres":{"bogus":true}}, "instance":"shared"}}),
        json!({"jsonrpc":"2.0", "id":3, "method":"fixture", "params":{"request":"cache", "instance":"every"}}),
        json!({"jsonrpc":"2.0", "id":4, "method":"fixture", "params":{"request":{"stream":{}}, "instance":"shared"}}),
        json!({"jsonrpc":"2.0", "id":6, "method":"release", "params":{"handle":7}}),
    ]
    .into_iter()
    .try_for_each(|request| writeln!(input, "{request}"))?;
    drop(input);
    let ended = attach.output()?;
    let mut stdout = BufReader::new(ended.stdout.as_slice());
    assert_eq!(receive(&mut stdout)?, acknowledgement, "the hold precedes all fixture responses");
    let mut replies = stdout.lines().map(|line| serde_json::from_str::<Value>(&line?).map_err(io::Error::other)).collect::<io::Result<Vec<_>>>()?;
    replies.sort_by_key(|answer| answer.get("id").and_then(Value::as_u64));
    let expected = [
        (2, -32602, Some("request.postgres.bogus"), "Invalid params"),
        (3, -32602, Some("instance"), "Invalid params"),
        (4, -32603, None, "makes no fixture of a stream"),
        (6, -32602, Some("handle"), "Invalid params"),
    ];
    assert_eq!((ExitCode::try_from(ended.status), replies.len()), (Ok(ExitCode::Ok), expected.len()), "{}", String::from_utf8_lossy(&ended.stderr));
    replies.iter().zip(expected).for_each(|(answer, (id, code, path, cause))| {
        assert_eq!(
            (answer.get("jsonrpc"), answer.get("id"), answer.pointer("/error/code"), answer.pointer("/error/data").and_then(Value::as_str), answer.get("result")),
            (Some(&json!("2.0")), Some(&json!(id)), Some(&json!(code)), path, None),
            "{answer}"
        );
        assert!(answer.pointer("/error/message").and_then(Value::as_str).is_some_and(|message| message.contains(cause)), "{answer}");
    });
    Ok(())
}

#[rstest]
#[case::symlink(&["repo"], "link/apps/api.Tests/bin/Debug/net11.0", "repo")]
#[case::recorded_nested_worktree(&["repo", "repo/.worktrees/w"], "repo/.worktrees/w/apps/api", "repo/.worktrees/w")]
#[case::unrecorded_nested_worktree(&["repo"], "repo/.worktrees/v/apps/api", "repo")]
#[case::no_recorded_root(&[], "repo/apps/api", "repo/apps/api")]
fn fixture_structure_is_resolved_from_the_nearest_recorded_root(#[case] roots: &[&str], #[case] working: &str, #[case] read_from: &str) -> io::Result<()> {
    let (home, tree) = (TempDir::new_in("/tmp")?, TempDir::new_in("/tmp")?);
    let _docker = Docker::start(home.path(), None)?;
    let tree = fs_err::canonicalize(&tree)?;
    ["repo/apps/api.Tests/bin/Debug/net11.0", "repo/apps/api", "repo/.worktrees/w/apps/api", "repo/.worktrees/v/apps/api"]
        .into_iter()
        .try_for_each(|inside| fs_err::create_dir_all(tree.join(inside)))?;
    fs_err::os::unix::fs::symlink(tree.join("repo"), tree.join("link"))?;
    roots.iter().map(|root| tree.join(root)).try_for_each(|root| {
        let entry = kept(EngineHome::User(home.path()), Own::Root { root: &root });
        fs_err::create_dir_all(entry.parent().ok_or(ErrorKind::NotFound)?)?;
        fs_err::write(entry, root.as_os_str().as_encoded_bytes())
    })?;
    let (mut attach, _lease, acknowledgement) = attached(home.path(), &tree.join(working))?;
    let mut input = attach.child.stdin.take().ok_or(ErrorKind::NotConnected)?;
    writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":1, "method":"fixture", "params":{"request":{"postgres":{"structure":"db"}}}}))?;
    drop(input);
    let ended = attach.output()?;
    let mut stdout = BufReader::new(ended.stdout.as_slice());
    assert_eq!(receive(&mut stdout)?, acknowledgement, "fixture requests follow an acknowledged hold");
    let answer = receive(&mut stdout)?;
    let folder = tree.join(read_from).join("db");
    assert_eq!((ExitCode::try_from(ended.status), answer.get("id"), answer.pointer("/error/code")), (Ok(ExitCode::Ok), Some(&json!(1)), Some(&json!(-32603))), "{answer}");
    let path = format!("`{}`", folder.display());
    assert!(answer.pointer("/error/message").and_then(Value::as_str).is_some_and(|message| message.contains(&path) && message.contains("No such file or directory")), "{working}: {answer}");
    Ok(())
}
