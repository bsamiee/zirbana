mod fixture;

use core::assert_matches;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::{StreamExt, stream};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use zirbana::wire::read;
use zirbana_leases::server::{Outcome, Policy, Readiness, Stop, serve, wait_ready};
use zirbana_leases::{Client, Label, LeaseState, Process, SessionError};

// --- [TRANSPORT] -----------------------------------------------------------------------

const GRACE: Duration = Duration::from_millis(30);
const IDLE: Duration = Duration::from_millis(60);
const TICK: Duration = Duration::from_millis(1);
const DEADLINE: Duration = Duration::from_secs(5);
const FRAME_LIMIT: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(255);

const POLICY: Policy = Policy { grace: GRACE, idle: Some(IDLE), .. };

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Deadline(#[from] tokio::time::error::Elapsed),
}

#[derive(Debug)]
struct Cleanup {
    label: Label,
    finish: oneshot::Sender<io::Result<()>>,
}

impl Cleanup {
    fn settle(self, result: io::Result<()>) -> io::Result<()> { self.finish.send(result).map_err(|_| io::Error::other("server abandoned started cleanup")) }
}

async fn with_server(
    policy: Policy,
    caller: impl AsyncFnOnce(&mpsc::Sender<DuplexStream>, &mut mpsc::UnboundedReceiver<Cleanup>, oneshot::Sender<()>) -> Result<(), Failure>,
) -> Result<Outcome<io::Error>, Failure> {
    let (connect, mut listener) = mpsc::channel(4);
    let (clean, mut cleaning) = mpsc::unbounded_channel();
    let (stop, requested) = oneshot::channel();
    let incoming = stream::poll_fn(move |context| listener.poll_recv(context)).map(Ok);
    let server = serve(
        incoming,
        policy,
        async move |label| {
            let (finish, result) = oneshot::channel();
            clean.send(Cleanup { label: label.clone(), finish }).map_err(|_| io::Error::other("the cleanup listener closed"))?;
            result.await.map_err(io::Error::other)?
        },
        async {
            match requested.await {
                Ok(()) => (),
                Err(_) => pending().await,
            }
        },
    );
    let exercise = async {
        caller(&connect, &mut cleaning, stop).await?;
        Ok::<_, Failure>(cleaning)
    };
    let (outcome, completed) = timeout(DEADLINE, async { tokio::join!(server, exercise) }).await?;
    let mut observed = completed?;
    assert_matches!(observed.try_recv(), Err(mpsc::error::TryRecvError::Disconnected), "every cleanup belongs to an observed label");
    Ok(outcome)
}

async fn connect(listener: &mpsc::Sender<DuplexStream>) -> io::Result<DuplexStream> {
    let (client, server) = duplex(4096);
    listener.send(server).await.map_err(io::Error::other)?;
    Ok(client)
}

async fn response(peer: &mut BufReader<DuplexStream>) -> Result<Value, Failure> {
    let mut line = String::new();
    let length = peer.read_line(&mut line).await?;
    (length > 0 && line.ends_with('\n')).then_some(()).ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, "expected a newline-terminated response"))?;
    Ok(read(line.as_bytes())?)
}

async fn send(peer: &mut BufReader<DuplexStream>, request: &Value) -> io::Result<()> { peer.get_mut().write_all(format!("{request}\n").as_bytes()).await }

async fn waiting_for_hold(listener: &mpsc::Sender<DuplexStream>, id: &str, label: &Label) -> Result<BufReader<DuplexStream>, Failure> {
    let mut peer = BufReader::new(connect(listener).await?);
    send(&mut peer, &json!({"jsonrpc":"2.0", "id":id, "method":"hold", "params":{"label":label}})).await?;
    send(&mut peer, &json!({"jsonrpc":"2.0", "id":"ping", "method":"ping"})).await?;
    assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":"ping", "result":null}), "the hold waits for cleanup while requests on the same connection continue");
    Ok(peer)
}

async fn disconnect(client: &mut BufReader<DuplexStream>) -> io::Result<usize> {
    client.get_mut().shutdown().await?;
    client.read_line(&mut String::new()).await
}

async fn next_cleanup(cleaning: &mut mpsc::UnboundedReceiver<Cleanup>) -> io::Result<Cleanup> { cleaning.recv().await.ok_or_else(|| io::Error::other("session stopped before cleanup began")) }

// --- [PROTOCOL] ------------------------------------------------------------------------

#[rstest]
#[case::without_a_namespace(None, "37ce72412d54753578f0a288dd1c77b5bc7885fc50b103d3d5903b4d8471b206")]
#[case::in_a_pid_namespace(Some(4_026_531_836), "b516dac7c9fbff7c5f1f727f359990459d86d23e458e3f9839938613f9ee5c86")]
fn caller_label_matches_persisted_docker_labels(#[case] pid_namespace: Option<u64>, #[case] expected: &str) {
    assert_eq!(Label::from(Process { pid: 71_692, started_at: 1_764_000_000, group: 4242, pid_namespace }).as_ref(), expected);
}

#[rstest]
#[case::eof(b"", |error| assert_matches!(error, SessionError::Closed))]
#[case::unsolicited(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":\"billing\"}\n", |error| assert_matches!(error, SessionError::Unexpected))]
#[case::partial(b"{\"jsonrpc\":\"2.0\"", |error| assert_matches!(error, SessionError::Unterminated))]
#[tokio::test(start_paused = true)]
async fn connected_client_correlates_requests_and_reports_how_the_peer_closed(#[case] trailing: &[u8], #[case] ended: fn(SessionError)) -> Result<(), Failure> {
    let requested = Label::try_new("catalog")?;
    let (connection, peer) = duplex(4096);
    let mut client = Client::new(connection);
    let exchange = async {
        let mut peer = BufReader::new(peer);
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":0, "method":"hold", "params":{"label":"catalog"}}));
        send(&mut peer, &json!({"jsonrpc":"2.0", "id":0, "result":"catalog"})).await?;
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":1, "method":"release", "params":{"label":"catalog","mode":"grace"}}));
        send(&mut peer, &json!({"jsonrpc":"2.0", "id":1, "result":null})).await?;
        peer.get_mut().write_all(trailing).await?;
        Ok::<_, Failure>(())
    };
    let requests = async move {
        client.hold(&requested).await?;
        client.release(&requested).await?;
        ended(client.closed().await);
        Ok::<_, Failure>(())
    };
    let (asked, answered) = timeout(DEADLINE, async { tokio::join!(requests, exchange) }).await?;
    asked?;
    answered?;
    Ok(())
}

#[rstest]
#[case::wrong_id(json!({"jsonrpc":"2.0", "id":"0", "result":"catalog"}), |result| {
    assert_matches!(result, Err(SessionError::Identity { expected, received }) if expected == "0" && received == "\"0\"");
})]
#[case::wrong_label(json!({"jsonrpc":"2.0", "id":0, "result":"billing"}), |result| {
    assert_matches!(result, Err(SessionError::Mismatch { expected, received }) if expected.as_ref() == "catalog" && received.as_ref() == "billing");
})]
#[case::missing_version(json!({"id":0, "result":"catalog"}), |result| {
    assert_matches!(result, Err(SessionError::Version));
})]
#[case::refused(json!({"jsonrpc":"2.0", "id":0, "error":{"code":-32603,"message":"directory busy","data":{"label":"catalog"}}}), |result| {
    assert_matches!(result, Err(SessionError::Refused(error)) if error.code == -32603 && error.message == "directory busy" && error.data.as_deref() == Some(r#"{"label":"catalog"}"#));
})]
#[tokio::test(start_paused = true)]
async fn client_keeps_the_peer_failure(#[case] reply: Value, #[case] refused: fn(Result<(), SessionError>)) -> Result<(), Failure> {
    let requested = Label::try_new("catalog")?;
    let (client, peer) = duplex(4096);
    let mut client = Client::new(client);
    let mut peer = BufReader::new(peer);
    send(&mut peer, &reply).await?;
    refused(timeout(DEADLINE, client.hold(&requested)).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn listener_recovers_from_rejected_frames_on_the_same_connection() -> Result<(), Failure> {
    let label = Label::try_new("catalog")?;
    let outcome = with_server(Policy { frame_limit: FRAME_LIMIT, ..POLICY }, async |listener, cleaning, _| {
        let mut client = BufReader::new(connect(listener).await?);
        let oversized = format!("{}\n", " ".repeat(FRAME_LIMIT.get() + 1));
        let batch = [
            oversized.as_bytes(),
            b"\xff\n{\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":21,\"method\":\"hold\",\"params\":{\"label\":\"unowned\",\"grace\":0}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":22,\"method\":\"unknown\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":\"hold-catalog\",\"method\":\"hold\",\"params\":{\"label\":\"catalog\"}}\n",
        ];
        client.get_mut().write_all(&batch.concat()).await?;
        for expected in [
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32007, "message":"Request is too big"}}),
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}}),
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}}),
            json!({"jsonrpc":"2.0", "id":21, "error":{"code":-32602, "message":"Invalid params", "data":"grace"}}),
            json!({"jsonrpc":"2.0", "id":22, "error":{"code":-32601, "message":"Method not found"}}),
            json!({"jsonrpc":"2.0", "id":"hold-catalog", "result":"catalog"}),
        ] {
            assert_eq!(response(&mut client).await?, expected);
        }
        assert_eq!(disconnect(&mut client).await?, 0);
        let cleanup = next_cleanup(cleaning).await?;
        assert_eq!(cleanup.label, label);
        cleanup.settle(Ok(()))?;
        Ok(())
    })
    .await?;
    assert_eq!((outcome.stop?, outcome.failed_cleanups.len(), outcome.remaining.len()), (Stop::Idle, 0, 0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn startup_reports_readiness_and_preserves_the_childs_refusal() -> Result<(), Failure> {
    let listening: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"result\":\"listening\"}\n";
    let refusal: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"address already in use\"}}\n";
    let stale: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":\"listening\"}\n";
    wait_ready(listening).await?;
    assert_matches!(wait_ready(refusal).await, Err(SessionError::Refused(error)) if error.code == -32603 && error.message == "address already in use" && error.data.is_none());
    assert_matches!(wait_ready(stale).await, Err(SessionError::Identity { expected, received }) if expected == "null" && received == "0");

    let mut success = Vec::new();
    let mut failure = Vec::new();
    Readiness::new(&mut success).listening()?;
    Readiness::new(&mut failure).failed(&io::Error::new(ErrorKind::AddrInUse, "address already in use"))?;
    assert!(success.ends_with(b"\n") && failure.ends_with(b"\n"));
    assert_eq!([read::<Value>(&success)?, read(&failure)?], [read::<Value>(listening)?, read(refusal)?]);
    Ok(())
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn returning_within_grace_keeps_the_shared_session_until_its_new_deadline() -> Result<(), Failure> {
    let (shared, separate) = (Label::try_new("shared")?, Label::try_new("separate")?);
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut first = Client::new(connect(listener).await?);
        let mut last = Client::new(connect(listener).await?);
        first.hold(&shared).await?;
        first.hold(&separate).await?;
        last.hold(&shared).await?;
        assert_eq!(
            last.status().await?.leases,
            BTreeMap::from([(shared.clone(), LeaseState::Held { holders: 2, expires_in_ms: None }), (separate.clone(), LeaseState::Held { holders: 1, expires_in_ms: None }),])
        );
        first.release_now(&shared).await?;
        drop(first);

        let separate_cleanup = next_cleanup(cleaning).await?;
        assert_eq!(separate_cleanup.label, separate);
        separate_cleanup.settle(Ok(()))?;

        last.release(&shared).await?;
        assert_matches!(last.status().await?.leases.get(&shared), Some(LeaseState::Grace { .. }));
        let within_grace = GRACE.saturating_sub(TICK);
        assert_matches!(timeout(within_grace, cleaning.recv()).await, Err(_), "the shared label is still in grace");
        let mut returned = Client::new(connect(listener).await?);
        returned.hold(&shared).await?;
        drop(last);
        assert_matches!(timeout(GRACE + TICK, cleaning.recv()).await, Err(_), "the previous deadline no longer owns the label");

        returned.release(&shared).await?;
        drop(returned);
        assert_matches!(timeout(within_grace, cleaning.recv()).await, Err(_), "the new holder receives a full grace period");
        let cleanup = next_cleanup(cleaning).await?;
        assert_eq!(cleanup.label, shared);
        assert_matches!(timeout(IDLE + TICK, cleaning.recv()).await, Err(_), "idle waits for the last cleanup to complete");
        cleanup.settle(Ok(()))?;
        Ok(())
    })
    .await?;
    assert_eq!((outcome.stop?, outcome.failed_cleanups.len(), outcome.remaining.len()), (Stop::Idle, 0, 0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn failed_cleanup_refuses_its_waiter_and_retry_releases_only_live_holders() -> Result<(), Failure> {
    let (fixture, unrelated) = (Label::try_new("fixture")?, Label::try_new("unrelated")?);
    let cause = "fixture directory remained busy";
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut owner = Client::new(connect(listener).await?);
        owner.hold(&fixture).await?;
        let mut independent = Client::new(connect(listener).await?);
        independent.hold(&unrelated).await?;

        let release = async {
            assert_matches!(owner.release_now(&fixture).await,
                Err(SessionError::Refused(error)) if error.code == -32603 && error.message == format!("could not clean session `fixture`: {cause}") && error.data.is_none());
        };
        let fail_cleanup = async {
            let cleanup = next_cleanup(cleaning).await?;
            assert_eq!(cleanup.label, fixture);
            let mut waiting = waiting_for_hold(listener, "waiting", &fixture).await?;
            assert_eq!(independent.status().await?.leases.get(&fixture), Some(&LeaseState::Cleaning { waiters: 1 }));
            cleanup.settle(Err(io::Error::new(ErrorKind::ResourceBusy, cause)))?;
            assert_eq!(
                response(&mut waiting).await?,
                json!({
                    "jsonrpc":"2.0", "id":"waiting", "error":{"code":-32603, "message":format!("could not clean session `fixture`: {cause}")}
                })
            );
            Ok::<_, Failure>(())
        };
        let ((), failed) = tokio::join!(release, fail_cleanup);
        failed?;
        assert_eq!(independent.status().await?.leases.get(&fixture), Some(&LeaseState::Failed { attempts: 1, retry_in_ms: None, reason: cause.to_owned() }));

        let mut retry = waiting_for_hold(listener, "retry", &fixture).await?;
        let retry_cleanup = next_cleanup(cleaning).await?;
        assert_eq!(retry_cleanup.label, fixture);
        let mut cancelled = waiting_for_hold(listener, "cancelled", &fixture).await?;
        assert_eq!(independent.status().await?.leases.get(&fixture), Some(&LeaseState::Cleaning { waiters: 2 }));
        assert_eq!(disconnect(&mut cancelled).await?, 0, "a disconnected waiter receives no admission");
        assert_eq!(independent.status().await?.leases.get(&fixture), Some(&LeaseState::Cleaning { waiters: 1 }));

        retry_cleanup.settle(Ok(()))?;
        assert_eq!(response(&mut retry).await?, json!({"jsonrpc":"2.0", "id":"retry", "result":"fixture"}));
        assert_eq!(independent.status().await?.leases.get(&fixture), Some(&LeaseState::Held { holders: 1, expires_in_ms: None }));
        assert_eq!(disconnect(&mut retry).await?, 0);
        let released = next_cleanup(cleaning).await?;
        assert_eq!(released.label, fixture);
        released.settle(Ok(()))?;
        drop((owner, independent));

        let independent_cleanup = next_cleanup(cleaning).await?;
        assert_eq!(independent_cleanup.label, unrelated);
        independent_cleanup.settle(Ok(()))?;
        Ok(())
    })
    .await?;
    let failures = outcome.failed_cleanups.into_iter().map(|(label, error)| (label, error.kind(), error.to_string())).collect::<Vec<_>>();
    assert_eq!((outcome.stop?, failures, outcome.remaining.len()), (Stop::Idle, vec![(fixture, ErrorKind::ResourceBusy, cause.to_owned())], 0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn timed_holds_outlive_their_connection_and_renew_without_shortening() -> Result<(), Failure> {
    let timed = Label::try_new("timed")?;
    let phase = Duration::from_millis(20);
    let lifetime = phase * 2;
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut first = Client::new(connect(listener).await?);
        let mut observer = Client::new(connect(listener).await?);
        assert_matches!(first.hold_for(&timed, Duration::ZERO).await, Err(SessionError::InvalidLifetime { ttl }) if ttl.is_zero());
        first.hold_for(&timed, lifetime).await?;
        let opened = Instant::now();
        drop(first);
        assert_matches!(timeout(phase, cleaning.recv()).await, Err(_), "disconnect does not retire a timed hold");
        assert_eq!(observer.status().await?.leases.get(&timed), Some(&LeaseState::Held { holders: 0, expires_in_ms: Some(20) }));
        observer.renew(&timed, lifetime).await?;
        observer.renew(&timed, TICK).await?;
        assert_matches!(timeout(lifetime.saturating_sub(TICK), cleaning.recv()).await, Err(_), "the old expiry and a shorter renewal leave the extended hold in place");
        let expired = next_cleanup(cleaning).await?;
        assert_eq!((&expired.label, Instant::now().duration_since(opened)), (&timed, phase + lifetime));
        expired.settle(Ok(()))?;

        observer.hold_for(&timed, lifetime).await?;
        let stopped = Instant::now();
        let stopping = observer.stop_timed(&timed);
        let finishing = async {
            let cleanup = next_cleanup(cleaning).await?;
            assert_eq!((&cleanup.label, Instant::now()), (&timed, stopped), "explicit stop starts cleanup without a grace period");
            cleanup.settle(Ok(()))?;
            Ok::<_, Failure>(())
        };
        let (request, finished) = tokio::join!(stopping, finishing);
        request?;
        finished?;
        assert!(observer.status().await?.leases.is_empty());
        Ok(())
    })
    .await?;
    assert_eq!((outcome.stop?, outcome.failed_cleanups.len(), outcome.remaining.len()), (Stop::Idle, 0, 0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_drains_started_and_queued_cleanups_and_reports_remaining_owners() -> Result<(), Failure> {
    let (alpha, beta, queued, live) = (Label::try_new("alpha")?, Label::try_new("beta")?, Label::try_new("queued")?, Label::try_new("live")?);
    let policy = Policy { cleanup_concurrency: NonZero::<usize>::MIN.saturating_add(1), ..POLICY };
    let outcome = with_server(policy, async |listener, cleaning, stop| {
        let mut active = Client::new(connect(listener).await?);
        let mut retiring = Client::new(connect(listener).await?);
        let mut earlier = Client::new(connect(listener).await?);
        active.hold(&live).await?;
        retiring.hold(&queued).await?;
        earlier.hold(&alpha).await?;
        earlier.hold(&beta).await?;
        drop(earlier);
        let mut started = [next_cleanup(cleaning).await?, next_cleanup(cleaning).await?].into_iter().map(|cleanup| (cleanup.label.clone(), cleanup)).collect::<BTreeMap<_, _>>();
        assert_eq!(started.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::from([alpha.clone(), beta.clone()]));
        drop(retiring);
        assert_matches!(timeout(GRACE + TICK, cleaning.recv()).await, Err(_), "two started cleanups exhaust capacity");
        assert_eq!(active.status().await?.leases.get(&queued), Some(&LeaseState::Queued { waiters: 0 }));

        stop.send(()).map_err(|()| io::Error::other("session stopped before shutdown was requested"))?;
        assert_matches!(active.closed().await, SessionError::Closed, "shutdown closes live connections before draining");
        started.remove(&beta).ok_or_else(|| io::Error::other("beta cleanup did not start"))?.settle(Ok(()))?;
        let cleanup = next_cleanup(cleaning).await?;
        assert_eq!(cleanup.label, queued);
        cleanup.settle(Err(io::Error::new(ErrorKind::DirectoryNotEmpty, "queued data remains")))?;
        started.remove(&alpha).ok_or_else(|| io::Error::other("alpha cleanup did not start"))?.settle(Err(io::Error::new(ErrorKind::ResourceBusy, "alpha still busy")))?;
        Ok(())
    })
    .await?;
    let failures = outcome.failed_cleanups.into_iter().map(|(label, error)| (label, (error.kind(), error.to_string()))).collect::<BTreeMap<_, _>>();
    assert_eq!(
        (outcome.stop?, failures, outcome.remaining),
        (
            Stop::Shutdown,
            BTreeMap::from([(alpha.clone(), (ErrorKind::ResourceBusy, "alpha still busy".to_owned())), (queued.clone(), (ErrorKind::DirectoryNotEmpty, "queued data remains".to_owned())),]),
            BTreeMap::from([
                (alpha, LeaseState::Failed { attempts: 1, retry_in_ms: None, reason: "alpha still busy".to_owned() }),
                (queued, LeaseState::Failed { attempts: 1, retry_in_ms: None, reason: "queued data remains".to_owned() }),
                (live, LeaseState::Held { holders: 1, expires_in_ms: None }),
            ]),
        )
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn admission_recovers_a_stalled_connection_and_shutdown_bounds_cleanup() -> Result<(), Failure> {
    let wait = GRACE * 2;
    let label = Label::try_new("slow-cleanup")?;
    let policy = Policy { max_connections: Some(NonZero::<usize>::MIN), connection_timeout: Some(wait), shutdown_drain: Some(wait), clean_on_shutdown: true, ..POLICY };
    let outcome = with_server(policy, async |listener, cleaning, stop| {
        let connected = Instant::now();
        let mut stalled = Client::new(connect(listener).await?);
        stalled.ping().await?;
        let mut admitted = Client::new(connect(listener).await?);
        let close = async {
            assert_matches!(stalled.closed().await, SessionError::Closed);
            assert_eq!(Instant::now().duration_since(connected), wait);
        };
        let admission = async {
            admitted.hold(&label).await?;
            assert_eq!(Instant::now().duration_since(connected), wait, "the live stream waits for the occupied connection slot");
            assert_eq!(admitted.status().await?.connections, 1);
            Ok::<_, Failure>(())
        };
        let ((), admitted_result) = tokio::join!(close, admission);
        admitted_result?;
        sleep(wait + TICK).await;
        admitted.ping().await?;

        stop.send(()).map_err(|()| io::Error::other("session already stopped"))?;
        assert_matches!(admitted.closed().await, SessionError::Closed);
        let mut cleanup = next_cleanup(cleaning).await?;
        assert_eq!(cleanup.label, label);
        let draining = Instant::now();
        cleanup.finish.closed().await;
        assert_eq!(Instant::now().duration_since(draining), wait, "the drain owns the cleanup until the deadline");
        Ok(())
    })
    .await?;
    assert_matches!(outcome.stop, Err(SessionError::DrainTimeout { timeout }) if timeout == wait);
    assert!(outcome.failed_cleanups.is_empty(), "a dropped callback has no driver failure");
    assert_eq!(outcome.remaining, BTreeMap::from([(label, LeaseState::Cleaning { waiters: 0 })]));
    Ok(())
}
