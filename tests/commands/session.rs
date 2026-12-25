use core::future::pending;
use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::Router;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt, TryStreamExt};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, Join, join};
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::timeout;
use tokio_util::codec::{Framed, LinesCodec};
use tokio_util::task::AbortOnDropHandle;
use zirbana::decoding::read;
use zirbana_deployment::host::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};

use super::{Answer, Project, parsed};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DOCKER]

struct Docker {
    ended: UnboundedReceiver<String>,
    pulled: UnboundedReceiver<String>,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

impl Docker {
    fn serve(project: &Project) -> io::Result<Self> {
        let ((sender, ended), (pulling, pulled)) = (unbounded_channel(), unbounded_channel());
        let router = Router::new().fallback(async move |asked: Uri| -> Response {
            let path = asked.path();
            if path.ends_with("/networks")
                && let Some(session) = session(&asked)
            {
                sender.send(session).unwrap_or_default();
            }
            if path.ends_with("/images/create") {
                pulling.send(asked.query().unwrap_or_default().to_owned()).unwrap_or_default();
                return pending().await;
            }
            match path {
                _ if path.ends_with("/networks") || path.ends_with("/containers/json") => "[]".into_response(),
                _ if path.ends_with("/volumes") => r#"{"Volumes":[]}"#.into_response(),
                _ => (StatusCode::NOT_FOUND, r#"{"message":"absent"}"#).into_response(),
            }
        });
        Ok(Self { ended, pulled, _serving: AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(project.docker())?, router).into_future())) })
    }
}

fn session(asked: &Uri) -> Option<String> {
    let (_, filters) = url::form_urlencoded::parse(asked.query()?.as_bytes()).find(|(name, _)| name == "filters")?;
    let filters = read::<BTreeMap<String, BTreeSet<String>>>(filters.as_bytes()).ok()?;
    filters.get("label")?.iter().find_map(|label| label.strip_prefix("zirbana.session=")).map(str::to_owned)
}

// --- [STREAMS]

type Lines<S> = Framed<S, LinesCodec>;

async fn tell(stream: &mut Lines<impl AsyncWrite + Unpin>, message: &Value) -> io::Result<()> { stream.send(message.to_string()).await.map_err(io::Error::other) }

async fn told(stream: &mut Lines<impl AsyncRead + Unpin>) -> io::Result<Value> {
    let line = stream.next().await.ok_or(ErrorKind::UnexpectedEof)?.map_err(io::Error::other)?;
    parsed(&line)
}

fn held(answer: &Value) -> io::Result<String> { answer.get("result").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| io::Error::other(answer.to_string())) }

// --- [PROCESSES]

fn located(project: &Project, location: fn(&str) -> Location<'_>) -> io::Result<PathBuf> {
    let version = Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?.version;
    Ok(EngineHome::User(project.home.path()).path(location(&version)))
}

async fn serving(project: &Project) -> io::Result<Child> {
    let mut server = Command::from(project.engine(&["internal", "leases", "--grace", "0s"])).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let mut started = Framed::new(server.stdout.take().ok_or(ErrorKind::NotConnected)?, LinesCodec::new());
    held(&told(&mut started).await?).map(|_| server)
}

async fn holding(project: &Project, folder: &Path) -> io::Result<(Child, Lines<Join<ChildStdout, ChildStdin>>, String)> {
    let mut command = Command::from(project.engine(&["internal", "hold"]));
    let mut child = command.current_dir(folder).process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let (output, input) = child.stdout.take().zip(child.stdin.take()).ok_or(ErrorKind::NotConnected)?;
    let mut stream = Framed::new(join(output, input), LinesCodec::new());
    let session = held(&told(&mut stream).await?)?;
    Ok((child, stream, session))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::input_closed(false)]
#[case::killed(true)]
#[tokio::test]
async fn what_a_test_run_holds_goes_with_it_and_nothing_of_another_run(#[case] is_killed: bool) -> io::Result<()> {
    let project = Project::new(&[])?;
    let mut docker = Docker::serve(&project)?;
    let _server = serving(&project).await?;
    let (mut first, stream, ending) = holding(&project, project.folder.path()).await?;
    let (mut second, other, staying) = holding(&project, project.folder.path()).await?;
    if is_killed {
        first.kill().await?;
    } else {
        drop(stream);
        assert_eq!(first.wait().await?.code(), Some(0));
    }
    assert_eq!(docker.ended.recv().await.as_ref(), Some(&ending), "beside {staying}");
    drop(other);
    assert_eq!((second.wait().await?.code(), docker.ended.recv().await), (Some(0), Some(staying)));
    Ok(())
}

#[tokio::test]
async fn one_session_process_serves_a_home_and_a_second_one_says_who_does() -> io::Result<()> {
    let project = Project::new(&[])?;
    let _docker = Docker::serve(&project)?;
    let _server = serving(&project).await?;
    let refused = Answer::from(Command::from(project.engine(&["internal", "leases"])).output().await?);
    let lock = located(&project, |version| Location::SessionLock { version })?.display().to_string();
    let named = [parsed(&refused.stdout)?.pointer("/error/message").and_then(Value::as_str).unwrap_or_default(), &refused.stderr].map(|text| text.contains(&lock));
    assert_eq!((refused.status, named), (Some(75), [true, true]), "{refused:?}");
    holding(&project, project.folder.path()).await.map(drop)
}

#[tokio::test]
async fn a_test_run_whose_session_cannot_start_is_told_why() -> io::Result<()> {
    let project = Project::new(&[])?;
    let socket = located(&project, |version| Location::Socket { version })?;
    fs_err::create_dir_all(socket.with_file_name(""))?;
    fs_err::write(&socket, "a file of somebody else")?;
    let refused = Answer::from(Command::from(project.engine(&["internal", "hold"])).output().await?);
    assert_eq!((refused.status, refused.stdout.as_str(), refused.stderr.contains(&socket.display().to_string())), (Some(69), "", true), "{}", refused.stderr);
    Ok(())
}

#[tokio::test]
async fn each_fixture_request_is_answered_by_its_own_id() -> io::Result<()> {
    let project = Project::new(&[])?;
    let _docker = Docker::serve(&project)?;
    let _server = serving(&project).await?;
    let (mut child, mut stream, _) = holding(&project, project.folder.path()).await?;
    let requests = [
        (json!({ "request": { "postgres": { "bogus": true } } }), (json!(-32602), json!("request.postgres"))),
        (json!({ "request": { "cache": {} }, "instance": "every" }), (json!(-32602), json!("instance"))),
        (json!({ "request": { "stream": {} } }), (json!(-32603), Value::Null)),
    ];
    for (id, (params, _)) in iter::zip(1_u64.., &requests) {
        tell(&mut stream, &json!({ "jsonrpc": "2.0", "id": id, "method": "fixture", "params": params })).await?;
    }
    let answers = stream.by_ref().take(requests.len()).map(|line| parsed(&line.map_err(io::Error::other)?)).try_collect::<Vec<_>>().await?;
    drop(stream);
    let part = |answer: &Value, path: &str| answer.pointer(path).cloned().unwrap_or_default();
    let answers = answers.iter().map(|answer| (part(answer, "/id").as_u64(), (part(answer, "/error/code"), part(answer, "/error/data")))).collect::<BTreeMap<_, _>>();
    let want = iter::zip(1_u64.., requests).map(|(id, (_, want))| (Some(id), want)).collect();
    assert_eq!((child.wait().await?.code(), answers), (Some(0), want));
    Ok(())
}

#[rstest]
#[case::by_a_cancellation(true)]
#[case::by_the_end_of_its_input(false)]
#[tokio::test]
async fn a_fixture_that_is_withdrawn_waits_for_no_image(#[case] is_asked: bool) -> io::Result<()> {
    let project = Project::new(&[])?;
    let mut docker = Docker::serve(&project)?;
    let _server = serving(&project).await?;
    let (mut child, mut stream, _) = holding(&project, project.folder.path()).await?;
    tell(&mut stream, &json!({ "jsonrpc": "2.0", "id": 1, "method": "fixture", "params": { "request": { "postgres": {} }, "instance": "own" } })).await?;
    let pulling = async {
        while !docker.pulled.recv().await.ok_or(ErrorKind::NotConnected)?.contains("postgres") {}
        Ok::<_, io::Error>(())
    };
    tokio::select! {
        pulled = pulling => pulled?,
        refused = told(&mut stream) => return Err(io::Error::other(refused?.to_string())),
    }
    if is_asked {
        tell(&mut stream, &json!({ "jsonrpc": "2.0", "method": "$/cancel", "params": { "id": 1 } })).await?;
        assert_eq!(told(&mut stream).await?.pointer("/error/code"), Some(&json!(-32800)));
    }
    drop(stream);
    let ended = timeout(Duration::from_secs(10), child.wait()).await.map_err(|_| io::Error::new(ErrorKind::TimedOut, "the test run waits for the image nobody needs"))??;
    assert_eq!(ended.code(), Some(0));
    Ok(())
}

#[rstest]
#[case::through_a_link(&["repo"], "link/apps/api/bin", "repo")]
#[case::worktree_of_its_own(&["repo", "repo/.worktrees/w"], "repo/.worktrees/w/apps/api", "repo/.worktrees/w")]
#[case::worktree_nobody_generated(&["repo"], "repo/.worktrees/v/apps/api", "repo")]
#[case::no_project(&[], "repo/apps/api", "repo/apps/api")]
#[tokio::test]
async fn a_fixture_reads_its_schema_from_the_nearest_project_that_generated_its_files(#[case] roots: &[&str], #[case] working: &str, #[case] read_from: &str) -> io::Result<()> {
    let project = Project::new(&[])?;
    let _docker = Docker::serve(&project)?;
    let tree = fs_err::canonicalize(&project.folder)?;
    ["repo/apps/api/bin", "repo/.worktrees/w/apps/api", "repo/.worktrees/v/apps/api"].into_iter().try_for_each(|inside| fs_err::create_dir_all(tree.join(inside)))?;
    fs_err::os::unix::fs::symlink(tree.join("repo"), tree.join("link"))?;
    let source = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:api", source: { node: { path: "./apps/api" } } }] };"#.replace("<version>", env!("CARGO_PKG_VERSION"));
    roots.iter().try_for_each(|root| {
        fs_err::write(tree.join(root).join("backend.ts"), &source)?;
        fs_err::write(tree.join(root).join("apps/api/package.json"), "{}")?;
        let generated = Answer::from(project.engine(&["generate"]).current_dir(tree.join(root)).output()?);
        (generated.status == Some(0)).then_some(()).ok_or_else(|| io::Error::other(generated.stderr))
    })?;
    let _server = serving(&project).await?;
    let (_child, mut stream, _) = holding(&project, &tree.join(working)).await?;
    tell(&mut stream, &json!({ "jsonrpc": "2.0", "id": 1, "method": "fixture", "params": { "request": { "postgres": { "structure": "absent" } } } })).await?;
    let answer = told(&mut stream).await?;
    let path = format!("`{}`", tree.join(read_from).join("absent").display());
    assert!(answer.pointer("/error/message").and_then(Value::as_str).is_some_and(|message| message.contains(&path)), "{path}: {answer}");
    Ok(())
}
