use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::net::Shutdown;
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
use zirbana_document::host::paths::{EngineHome, Location};

use super::{DEADLINE, Process, accepted, bounded, engine, receive};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LABEL: &str = "workbench";

struct Docker {
    server: Arc<Server>,
    task: Option<JoinHandle<()>>,
}

impl Docker {
    fn start(home: &Path, gated: Option<mpsc::Sender<Request>>) -> io::Result<Self> {
        let server = Arc::new(Server::http_unix(&home.join("docker.sock")).map_err(io::Error::other)?);
        let peer = Arc::clone(&server);
        let task = thread::spawn(move || {
            peer.incoming_requests().for_each(|request| {
                let path = request.url().split_once('?').map_or(request.url(), |(path, _)| path);
                let answer = match (request.method(), path) {
                    (Method::Get, path)
                        if path.ends_with("/networks")
                            && let Some(client) = &gated
                            && labels(request.url()).is_some_and(|labels| labels.iter().any(|label| label.starts_with("zirbana.session="))) =>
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

fn labels(url: &str) -> Option<BTreeSet<String>> {
    let (_, query) = url.split_once('?')?;
    let (_, filters) = url::form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "filters")?;
    let mut filters = zirbana_document::wire::read::<BTreeMap<String, BTreeSet<String>>>(filters.as_bytes()).ok()?;
    filters.remove("label")
}

impl Drop for Docker {
    fn drop(&mut self) {
        self.server.unblock();
        drop(self.task.take().map(JoinHandle::join));
    }
}

fn serving(home: &Path, waits: &[&str]) -> io::Result<Process> {
    let (read, write) = UnixStream::pair()?;
    let daemon = Process::session(engine(home).args(["session", "serve"]).args(waits).stdout(OwnedFd::from(write)).stderr(Stdio::null()), None)?;
    let started = receive(&mut BufReader::new(bounded(read)?))?;
    assert_eq!(started, json!({"jsonrpc":"2.0", "id":null, "result":"listening"}), "the session announces that it owns a listening socket");
    Ok(daemon)
}

fn socket(home: &Path) -> PathBuf { EngineHome::User(home).path(Location::Socket { version: VERSION }) }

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
    let answer = held(&json!(0), &label);
    writeln!(connection.get_mut(), "{answer}")?;
    Ok((attach, connection, answer))
}

fn held(id: &Value, label: &str) -> Value { json!({"jsonrpc":"2.0", "id":id, "result":label}) }

fn hold(connection: &mut BufReader<UnixStream>, id: &Value, label: &str) -> io::Result<()> {
    let request = json!({"jsonrpc":"2.0", "id":id, "method":"hold", "params":{"label":label}});
    writeln!(connection.get_mut(), "{request}")
}

// --- [SERVE] ---------------------------------------------------------------------------

#[test]
fn one_session_connection_recovers_after_distinct_malformed_frames() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    drop(listener(home.path())?);
    let _session = serving(home.path(), &[])?;
    let mut connection = connected(home.path())?;
    connection.get_mut().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"hold\",\"params\":")?;
    writeln!(connection.get_mut(), "{{\"label\":\"{LABEL}\"}}}}")?;
    assert_eq!(receive(&mut connection)?, held(&json!(7), LABEL), "a request can span writes");
    let frames = [
        (b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"unknown\",\"params\":{\"label\":\"foreign\"}}".to_vec(), json!(8), -32601),
        (b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"hold\",\"params\":{}}".to_vec(), json!(10), -32602),
        (b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"hold\",\"params\":{\"label\":\"\"}}".to_vec(), json!(11), -32602),
        (b"{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"hold\",\"params\":{\"label\":\"workbench\",\"foreign\":true}}".to_vec(), json!(12), -32602),
        (b"{\"jsonrpc\":\"2.0\",\"id\":13}".to_vec(), json!(13), -32600),
        (vec![b'{', 0xFF, b'}'], Value::Null, -32700),
    ];
    connection.get_mut().write_all(&frames.iter().flat_map(|(frame, _, _)| frame.iter().copied().chain(*b"\n")).collect::<Vec<_>>())?;
    let replies = core::iter::repeat_with(|| {
        let reply = receive(&mut connection)?;
        let id = reply.get("id").ok_or(ErrorKind::InvalidData)?.to_string();
        Ok((id, reply))
    }).take(frames.len()).collect::<io::Result<BTreeMap<_, _>>>()?;
    assert_eq!(replies.len(), frames.len(), "each malformed request has exactly one reply");
    frames.into_iter().for_each(|(frame, id, code)| {
        let reply = replies.get(&id.to_string());
        assert_eq!(
            reply.map(|reply| (reply.get("jsonrpc"), reply.get("id"), reply.pointer("/error/code"), reply.get("result"))),
            Some((Some(&json!("2.0")), Some(&id), Some(&json!(code)), None)),
            "{} bytes starting {:?}: {reply:?}",
            frame.len(),
            frame.first()
        );
    });
    let mut boundary = br#"{"jsonrpc":"2.0","id":"boundary","method":"hold","params":{"label":"limits"}}"#.to_vec();
    boundary.resize(1 << 20, b' ');
    connection.get_mut().write_all(&boundary)?;
    connection.get_mut().write_all(b"\n")?;
    assert_eq!(receive(&mut connection)?, held(&json!("boundary"), "limits"), "a valid one-MiB frame is admitted");
    boundary.push(b' ');
    connection.get_mut().write_all(&boundary)?;
    connection.get_mut().write_all(b"\n")?;
    let oversized = receive(&mut connection)?;
    assert_eq!(
        (oversized.get("jsonrpc"), oversized.get("id"), oversized.pointer("/error/code"), oversized.get("result")),
        (Some(&json!("2.0")), Some(&Value::Null), Some(&json!(-32007)), None),
        "one byte over the frame limit is refused before decoding: {oversized}"
    );
    hold(&mut connection, &json!("again"), "workbench-two")?;
    assert_eq!(receive(&mut connection)?, held(&json!("again"), "workbench-two"), "text request ID and a different label after all refusals");
    Ok(())
}

#[test]
fn a_second_server_reports_ownership_and_leaves_the_first_reachable() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let _first = serving(home.path(), &[])?;
    let second = Process::session(engine(home.path()).args(["session", "serve"]), Some(tempfile::tempfile()?))?.output()?;
    let stderr = String::from_utf8_lossy(&second.stderr);
    let lock = EngineHome::User(home.path()).path(Location::SessionLock { version: VERSION });
    let response = receive(&mut second.stdout.as_slice())?;
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "{stderr}");
    assert!(stderr.contains("another session process holds") && stderr.contains(&lock.display().to_string()), "{stderr}");
    let cause = format!("another session process holds `{}`", lock.display());
    assert_eq!(response, json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32603, "message":cause}}), "startup refusal");
    let mut connection = connected(home.path())?;
    hold(&mut connection, &json!("after"), LABEL)?;
    assert_eq!(receive(&mut connection)?, held(&json!("after"), LABEL), "the original owner still answers its socket");
    Ok(())
}

#[test]
fn idle_exit_waits_for_the_socket_lock_and_unlinks_its_listener() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let _docker = Docker::start(home.path(), None)?;
    let lock = EngineHome::User(home.path()).path(Location::SocketLock { version: VERSION });
    fs_err::create_dir_all(lock.parent().ok_or(ErrorKind::NotFound)?)?;
    let held = fs_err::File::create(lock)?;
    held.lock_shared()?;
    let mut session = serving(home.path(), &["--idle", "0s"])?;
    let mut connection = connected(home.path())?;
    writeln!(connection.get_mut(), "not JSON")?;
    let answer = receive(&mut connection)?;
    assert_eq!((answer.get("id"), answer.pointer("/error/code")), (Some(&Value::Null), Some(&json!(-32700))), "{answer}");
    drop((connection, held));
    assert_eq!((ExitCode::try_from(session.wait()?), fs_err::exists(socket(home.path()))?), (Ok(ExitCode::Ok), false), "releasing the socket lock permits idle shutdown");
    Ok(())
}

#[test]
fn the_last_holder_starts_cleanup_and_only_its_label_waits_for_reuse() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let (entered, removing) = mpsc::channel();
    let _docker = Docker::start(home.path(), Some(entered))?;
    let _session = serving(home.path(), &["--due", "0s"])?;
    let (mut first, mut last) = (connected(home.path())?, connected(home.path())?);
    hold(&mut first, &json!(1), LABEL)?;
    hold(&mut last, &json!(2), LABEL)?;
    assert_eq!((receive(&mut first)?, receive(&mut last)?), (held(&json!(1), LABEL), held(&json!(2), LABEL)), "two acknowledged holders");

    first.get_ref().shutdown(Shutdown::Write)?;
    assert!(first.fill_buf()?.is_empty(), "the server closed the first holder's stream");
    drop(first);
    hold(&mut last, &json!(3), LABEL)?;
    assert_eq!(receive(&mut last)?, held(&json!(3), LABEL), "no removal blocks a surviving holder");

    drop(last);
    let removal = removing.recv_timeout(DEADLINE).map_err(io::Error::other)?;
    let scope = labels(removal.url()).ok_or(ErrorKind::InvalidData)?;
    let owned = scope.iter().filter_map(|label| label.split_once('=')).map(|(name, _)| name).collect::<BTreeSet<_>>();
    assert_eq!(owned, BTreeSet::from(["zirbana.engine", "zirbana.home", "zirbana.session"]), "Docker cleanup uses the session, engine, and owner together: {scope:?}");
    assert_eq!(scope.len(), 3, "one value per ownership label: {scope:?}");
    assert!(scope.contains(&format!("zirbana.engine={VERSION}")), "{scope:?}");
    assert!(scope.contains(&format!("zirbana.session={LABEL}")), "{scope:?}");
    let mut rejoin = connected(home.path())?;
    hold(&mut rejoin, &json!(4), LABEL)?;
    let mut other = connected(home.path())?;
    hold(&mut other, &json!(5), "second-workbench")?;
    assert_eq!(receive(&mut other)?, held(&json!(5), "second-workbench"), "the blocked removal did not stall another label");

    rejoin.get_ref().set_nonblocking(true)?;
    let early = rejoin.fill_buf().map(<[u8]>::to_vec);
    rejoin.get_ref().set_nonblocking(false)?;
    assert_eq!(early.as_ref().err().map(io::Error::kind), Some(ErrorKind::WouldBlock), "the cleaned label must wait for Docker: {early:?}");
    removal.respond(Response::from_string("[]"))?;
    assert_eq!(receive(&mut rejoin)?, held(&json!(4), LABEL), "cleanup completion admits the waiting holder");
    Ok(())
}

// --- [ATTACH] --------------------------------------------------------------------------

#[test]
fn attach_owns_each_process_groups_hold_until_its_input_closes() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let (entered, removing) = mpsc::channel();
    let _docker = Docker::start(home.path(), Some(entered))?;
    let _session = serving(home.path(), &["--due", "0s"])?;
    let start = || -> io::Result<_> {
        let (read, write) = UnixStream::pair()?;
        let mut output = BufReader::new(bounded(read)?);
        let child = Process::start(attach(home.path(), home.path()).stdout(OwnedFd::from(write)), None)?;
        let answer = receive(&mut output)?;
        let label = answer.get("result").and_then(Value::as_str).filter(|label| !label.is_empty()).ok_or(ErrorKind::InvalidData)?;
        assert_eq!(answer, held(&json!(0), label), "attach acknowledges the hold on stdout");
        Ok((child, output, label.to_owned()))
    };
    let released = |label: &str| -> io::Result<()> {
        let request = removing.recv_timeout(DEADLINE).map_err(io::Error::other)?;
        let scope = labels(request.url()).ok_or(ErrorKind::InvalidData)?;
        assert!(scope.contains(&format!("zirbana.session={label}")), "closing input releases {label}: {scope:?}");
        request.respond(Response::from_string("[]"))
    };
    let (mut first, _output, first_label) = start()?;
    let (mut second, mut output, second_label) = start()?;
    assert_ne!(first_label, second_label, "two process groups using the same test runner hold independent sessions");
    drop(first.child.stdin.take());
    assert_eq!(ExitCode::try_from(first.wait()?), Ok(ExitCode::Ok), "first attach exited on EOF");
    released(&first_label)?;

    let input = second.child.stdin.as_mut().ok_or(ErrorKind::NotConnected)?;
    writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":"already attached", "method":"open"}))?;
    let response = receive(&mut output)?;
    assert_eq!((response.get("id"), response.pointer("/error/code")), (Some(&json!("already attached")), Some(&json!(-32601))), "{response}");
    drop(second.child.stdin.take());
    assert_eq!(ExitCode::try_from(second.wait()?), Ok(ExitCode::Ok), "the surviving attach still responds until its own EOF");
    released(&second_label)?;
    Ok(())
}

#[rstest]
#[case::directory(true, "Is a directory")]
#[case::owned_by_another_process(false, "another session process holds")]
fn attach_reports_the_native_session_start_failure(#[case] directory: bool, #[case] refused: &str) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let lock = EngineHome::User(home.path()).path(Location::SessionLock { version: VERSION });
    fs_err::create_dir_all(lock.parent().ok_or(ErrorKind::NotFound)?)?;
    let guard = if directory {
        fs_err::create_dir(&lock)?;
        None
    } else {
        let held = fs_err::File::create(&lock)?;
        held.try_lock()?;
        Some(held)
    };
    let output = Process::captured(attach(home.path(), home.path()).stdin(Stdio::null()))?;
    drop(guard);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Protocol), b"".as_slice()), "{stderr}");
    assert!(stderr.contains("during start") && stderr.contains(refused) && stderr.contains(&lock.display().to_string()), "{stderr}");
    Ok(())
}

#[rstest]
#[case::refused(Some(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"label rejected"}}"#), true, "refused the request: -32603: label rejected")]
#[case::wrong_label(Some(r#"{"jsonrpc":"2.0","id":0,"result":"foreign"}"#), true, "admitted label `foreign`, expected")]
#[case::wrong_id(Some(r#"{"jsonrpc":"2.0","id":1,"result":"<label>"}"#), true, "answered for 1, expected 0")]
#[case::no_protocol_version(Some(r#"{"id":0,"result":"<label>"}"#), true, "omitted the response protocol version")]
#[case::trailing_data(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"} and more"#), true, "trailing characters")]
#[case::closed_after_acknowledging(Some(r#"{"jsonrpc":"2.0","id":0,"result":"<label>"}"#), false, "lost its lease: the session stream closed before completing the exchange")]
#[case::closed_before_acknowledging(None, false, "the session stream closed before completing the exchange")]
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
    let stdout = ended.stdout.split_inclusive(|&byte| byte == b'\n').map(zirbana_document::wire::read::<Value>).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    let expected = (reply.is_some() && !holding).then(|| held(&json!(0), &label)).into_iter().collect::<Vec<_>>();
    assert_eq!((ExitCode::try_from(ended.status), stdout), (Ok(ExitCode::Protocol), expected), "{reply:?}: {stderr}");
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
    let mut replies = stdout.lines().map(|line| zirbana_document::wire::read::<Value>(line?.as_bytes()).map_err(io::Error::other)).collect::<io::Result<Vec<_>>>()?;
    replies.sort_by_key(|answer| answer.get("id").and_then(Value::as_u64));
    let expected = [
        (2, -32602, Some("request.postgres.bogus"), "Invalid params"),
        (3, -32602, Some("instance"), "Invalid params"),
        (4, -32603, None, "makes no fixture of a stream"),
        (6, -32602, Some("handle"), "Invalid params"),
    ];
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!((ExitCode::try_from(ended.status), replies.len()), (Ok(ExitCode::Unavailable), expected.len()), "{stderr}");
    assert!(stderr.contains("makes no fixture of a stream"), "{stderr}");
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
    let folder = tree.join(read_from).join("db");
    [tree.join("repo"), tree.join("repo/.worktrees/w"), fs_err::canonicalize(tree.join(working))?]
        .into_iter()
        .map(|candidate| candidate.join("db"))
        .filter(|candidate| *candidate != folder)
        .try_for_each(fs_err::create_dir_all)?;
    roots.iter().map(|root| tree.join(root)).try_for_each(|root| {
        let entry = EngineHome::User(home.path()).path(Location::Root { root: &root });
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
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!((ExitCode::try_from(ended.status), answer.get("id"), answer.pointer("/error/code")), (Ok(ExitCode::NoInput), Some(&json!(1)), Some(&json!(-32603))), "{answer}\n{stderr}");
    let path = format!("`{}`", folder.display());
    assert!(answer.pointer("/error/message").and_then(Value::as_str).is_some_and(|message| message.contains(&path) && message.contains("No such file or directory")), "{working}: {answer}");
    assert!(stderr.contains("No such file or directory") && stderr.contains(&path), "{working}: {stderr}");
    Ok(())
}
