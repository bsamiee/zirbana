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
use zirbana_leases::server::{Outcome, Policy, Stop, serve, wait_ready};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState, ReleaseMode};

use super::fixtures::{DEADLINE, Failure, TICK, response, send};

// --- [TRANSPORT] -----------------------------------------------------------------------

const GRACE: Duration = Duration::from_millis(30);
const IDLE: Duration = Duration::from_millis(60);
const FRAME_LIMIT: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(255);

const POLICY: Policy = Policy { grace: GRACE, idle: Some(IDLE), .. };

#[derive(Debug)]
struct Cleanup {
    label: LeaseKey,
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
        async || Ok(()),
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

async fn waiting_for_hold(listener: &mpsc::Sender<DuplexStream>, id: &str, label: &LeaseKey) -> Result<BufReader<DuplexStream>, Failure> {
    let mut peer = BufReader::new(connect(listener).await?);
    send(&mut peer, &json!({"jsonrpc":"2.0", "id":id, "method":"hold", "params":{"key":label}})).await?;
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
#[case::eof(b"", |error| assert_matches!(error, LeaseError::Closed))]
#[case::unsolicited(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":\"billing\"}\n", |error| assert_matches!(error, LeaseError::Protocol { .. }))]
#[case::partial(b"{\"jsonrpc\":\"2.0\"", |error| assert_matches!(error, LeaseError::Protocol { .. }))]
#[tokio::test(start_paused = true)]
async fn connected_client_correlates_requests_and_reports_how_the_peer_closed(#[case] trailing: &[u8], #[case] ended: fn(LeaseError)) -> Result<(), Failure> {
    let requested = LeaseKey::try_new("catalog")?;
    let (connection, peer) = duplex(4096);
    let mut client = Client::new(connection);
    let exchange = async {
        let mut peer = BufReader::new(peer);
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":0, "method":"hold", "params":{"key":"catalog"}}));
        send(&mut peer, &json!({"jsonrpc":"2.0", "id":0, "result":"catalog"})).await?;
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":1, "method":"release", "params":{"key":"catalog","mode":"grace"}}));
        send(&mut peer, &json!({"jsonrpc":"2.0", "id":1, "result":null})).await?;
        peer.get_mut().write_all(trailing).await?;
        Ok::<_, Failure>(())
    };
    let requests = async move {
        client.hold(&requested, None).await?;
        client.release(&requested, ReleaseMode::Grace).await?;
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
    assert_matches!(result, Err(LeaseError::Protocol { .. }));
})]
#[case::missing_version(json!({"id":0, "result":"catalog"}), |result| {
    assert_matches!(result, Err(LeaseError::Protocol { .. }));
})]
#[case::refused(json!({"jsonrpc":"2.0", "id":0, "error":{"code":-32603,"message":"directory busy","data":{"key":"catalog"}}}), |result| {
    assert_matches!(result, Err(LeaseError::Refused(error)) if error.code == -32603 && error.message == "directory busy" && error.data.as_deref() == Some(r#"{"key":"catalog"}"#));
})]
#[tokio::test(start_paused = true)]
async fn client_keeps_the_peer_failure(#[case] reply: Value, #[case] refused: fn(Result<(), LeaseError>)) -> Result<(), Failure> {
    let requested = LeaseKey::try_new("catalog")?;
    let (client, peer) = duplex(4096);
    let mut client = Client::new(client);
    let mut peer = BufReader::new(peer);
    send(&mut peer, &reply).await?;
    refused(timeout(DEADLINE, client.hold(&requested, None)).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_call_leaves_its_answer_to_nobody_and_the_connection_in_use() -> Result<(), Failure> {
    let requested = LeaseKey::try_new("catalog")?;
    let (client, peer) = duplex(4096);
    let mut client = Client::new(client);
    let mut peer = BufReader::new(peer);
    assert_matches!(timeout(TICK, client.hold(&requested, None)).await, Err(_), "the caller stopped waiting");
    send(&mut peer, &json!({"jsonrpc":"2.0", "id":0, "result":"catalog"})).await?;
    send(&mut peer, &json!({"jsonrpc":"2.0", "id":1, "result":null})).await?;
    timeout(DEADLINE, client.ping()).await??;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn listener_recovers_from_rejected_frames_on_the_same_connection() -> Result<(), Failure> {
    let label = LeaseKey::try_new("catalog")?;
    let outcome = with_server(Policy { frame_limit: FRAME_LIMIT, ..POLICY }, async |listener, cleaning, _| {
        let mut client = BufReader::new(connect(listener).await?);
        let oversized = format!("{}\n", " ".repeat(FRAME_LIMIT.get() + 1));
        let batch = [
            oversized.as_bytes(),
            b"\xff\n{\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":21,\"method\":\"hold\",\"params\":{\"key\":\"unowned\",\"grace\":0}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":22,\"method\":\"unknown\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":23}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":24,\"method\":\"hold\",\"params\":{\"key\":\"\"}}\n",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":25,\"method\":\"ping\"}{\"jsonrpc\":\"2.0\",\"id\":26,\"method\":\"ping\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":\"hold-catalog\",\"method\":\"hold\",\"params\":{\"key\":\"catalog\"}}\n",
        ];
        client.get_mut().write_all(&batch.concat()).await?;
        for expected in [
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32007, "message":"Request is too big"}}),
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}}),
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}}),
            json!({"jsonrpc":"2.0", "id":21, "error":{"code":-32602, "message":"Invalid params", "data":"grace"}}),
            json!({"jsonrpc":"2.0", "id":22, "error":{"code":-32601, "message":"Method not found"}}),
            json!({"jsonrpc":"2.0", "id":23, "error":{"code":-32600, "message":"Invalid request"}}),
            json!({"jsonrpc":"2.0", "id":24, "error":{"code":-32602, "message":"Invalid params", "data":"key"}}),
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}}),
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
async fn requests_arrive_whole_across_writes_and_up_to_the_frame_limit() -> Result<(), Failure> {
    let outcome = with_server(Policy { frame_limit: FRAME_LIMIT, ..POLICY }, async |listener, _, _| {
        let mut client = BufReader::new(connect(listener).await?);
        let (head, tail) = r#"{"jsonrpc":"2.0","id":"split","method":"ping"}"#.split_at(20);
        client.get_mut().write_all(head.as_bytes()).await?;
        assert_matches!(timeout(TICK, response(&mut client)).await, Err(_), "half a request has no answer");
        client.get_mut().write_all(format!("{tail}\n").as_bytes()).await?;
        assert_eq!(response(&mut client).await?, json!({"jsonrpc":"2.0", "id":"split", "result":null}));
        let padded = |length: usize| format!("{:<length$}\n", r#"{"jsonrpc":"2.0","id":"padded","method":"ping"}"#);
        client.get_mut().write_all(padded(FRAME_LIMIT.get()).as_bytes()).await?;
        assert_eq!(response(&mut client).await?, json!({"jsonrpc":"2.0", "id":"padded", "result":null}));
        client.get_mut().write_all(padded(FRAME_LIMIT.get() + 1).as_bytes()).await?;
        assert_eq!(response(&mut client).await?, json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32007, "message":"Request is too big"}}));
        assert_eq!(disconnect(&mut client).await?, 0);
        Ok(())
    })
    .await?;
    assert_matches!(outcome.stop, Ok(Stop::Idle));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn startup_reports_readiness_and_preserves_the_childs_refusal() -> Result<(), Failure> {
    let listening: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"result\":\"listening\"}\n";
    let refusal: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"address already in use\"}}\n";
    let stale: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":\"listening\"}\n";
    wait_ready(listening).await?;
    assert_matches!(wait_ready(refusal).await, Err(LeaseError::Refused(error)) if error.code == -32603 && error.message == "address already in use" && error.data.is_none());
    assert_matches!(wait_ready(stale).await, Err(LeaseError::Protocol { .. }));
    Ok(())
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn returning_within_grace_keeps_the_shared_session_until_its_new_deadline() -> Result<(), Failure> {
    let (shared, separate) = (LeaseKey::try_new("shared")?, LeaseKey::try_new("separate")?);
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut first = Client::new(connect(listener).await?);
        let mut last = Client::new(connect(listener).await?);
        first.hold(&shared, None).await?;
        first.hold(&separate, None).await?;
        last.hold(&shared, None).await?;
        assert_eq!(
            last.status().await?.leases,
            BTreeMap::from([(shared.clone(), LeaseState::Held { holders: 2, expires_in_ms: None }), (separate.clone(), LeaseState::Held { holders: 1, expires_in_ms: None }),])
        );
        first.release(&shared, ReleaseMode::Immediate).await?;
        drop(first);

        let separate_cleanup = next_cleanup(cleaning).await?;
        assert_eq!(separate_cleanup.label, separate);
        separate_cleanup.settle(Ok(()))?;

        last.release(&shared, ReleaseMode::Grace).await?;
        assert_matches!(last.status().await?.leases.get(&shared), Some(LeaseState::Grace { .. }));
        let within_grace = GRACE.saturating_sub(TICK);
        assert_matches!(timeout(within_grace, cleaning.recv()).await, Err(_), "the shared label is still in grace");
        let mut returned = Client::new(connect(listener).await?);
        returned.hold(&shared, None).await?;
        drop(last);
        assert_matches!(timeout(GRACE + TICK, cleaning.recv()).await, Err(_), "the previous deadline no longer owns the label");

        returned.release(&shared, ReleaseMode::Grace).await?;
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
    let (fixture, unrelated) = (LeaseKey::try_new("fixture")?, LeaseKey::try_new("unrelated")?);
    let cause = "fixture directory remained busy";
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut owner = Client::new(connect(listener).await?);
        owner.hold(&fixture, None).await?;
        let mut independent = Client::new(connect(listener).await?);
        independent.hold(&unrelated, None).await?;

        let release = async {
            assert_matches!(owner.release(&fixture, ReleaseMode::Immediate).await,
                Err(LeaseError::Refused(error)) if error.code == -32603 && error.message == format!("could not clean `fixture`: {cause}") && error.data.is_none());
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
                    "jsonrpc":"2.0", "id":"waiting", "error":{"code":-32603, "message":format!("could not clean `fixture`: {cause}")}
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
        cancelled.get_mut().shutdown().await?;
        assert_eq!(response(&mut cancelled).await?, json!({"jsonrpc":"2.0", "id":"cancelled", "error":{"code":-32800, "message":"Request cancelled"}}), "a waiter that leaves receives no admission");
        assert_eq!(cancelled.read_line(&mut String::new()).await?, 0);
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
    let timed = LeaseKey::try_new("timed")?;
    let phase = Duration::from_millis(20);
    let lifetime = phase * 2;
    let outcome = with_server(POLICY, async |listener, cleaning, _| {
        let mut first = Client::new(connect(listener).await?);
        let mut observer = Client::new(connect(listener).await?);
        assert_matches!(first.hold(&timed, Some(Duration::ZERO)).await, Err(LeaseError::InvalidLifetime { ttl }) if ttl.is_zero());
        first.hold(&timed, Some(lifetime)).await?;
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

        observer.hold(&timed, Some(lifetime)).await?;
        let stopped = Instant::now();
        let stopping = observer.release(&timed, ReleaseMode::Timed);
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
    let (alpha, beta, queued, live) = (LeaseKey::try_new("alpha")?, LeaseKey::try_new("beta")?, LeaseKey::try_new("queued")?, LeaseKey::try_new("live")?);
    let policy = Policy { cleanup_concurrency: NonZero::<usize>::MIN.saturating_add(1), ..POLICY };
    let outcome = with_server(policy, async |listener, cleaning, stop| {
        let mut active = Client::new(connect(listener).await?);
        let mut retiring = Client::new(connect(listener).await?);
        let mut earlier = Client::new(connect(listener).await?);
        active.hold(&live, None).await?;
        retiring.hold(&queued, None).await?;
        earlier.hold(&alpha, None).await?;
        earlier.hold(&beta, None).await?;
        drop(earlier);
        let mut started = [next_cleanup(cleaning).await?, next_cleanup(cleaning).await?].into_iter().map(|cleanup| (cleanup.label.clone(), cleanup)).collect::<BTreeMap<_, _>>();
        assert_eq!(started.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::from([alpha.clone(), beta.clone()]));
        drop(retiring);
        assert_matches!(timeout(GRACE + TICK, cleaning.recv()).await, Err(_), "two started cleanups exhaust capacity");
        assert_eq!(active.status().await?.leases.get(&queued), Some(&LeaseState::Queued { waiters: 0 }));

        stop.send(()).map_err(|()| io::Error::other("session stopped before shutdown was requested"))?;
        assert_matches!(active.closed().await, LeaseError::Closed, "shutdown closes live connections before draining");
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
    let label = LeaseKey::try_new("slow-cleanup")?;
    let policy = Policy { max_connections: Some(NonZero::<usize>::MIN), connection_timeout: Some(wait), shutdown_drain: Some(wait), clean_on_shutdown: true, ..POLICY };
    let outcome = with_server(policy, async |listener, cleaning, stop| {
        let connected = Instant::now();
        let mut stalled = Client::new(connect(listener).await?);
        stalled.ping().await?;
        let mut admitted = Client::new(connect(listener).await?);
        let close = async {
            assert_matches!(stalled.closed().await, LeaseError::Closed);
            assert_eq!(Instant::now().duration_since(connected), wait);
        };
        let admission = async {
            admitted.hold(&label, None).await?;
            assert_eq!(Instant::now().duration_since(connected), wait, "the live stream waits for the occupied connection slot");
            assert_eq!(admitted.status().await?.connections, 1);
            Ok::<_, Failure>(())
        };
        let ((), admitted_result) = tokio::join!(close, admission);
        admitted_result?;
        sleep(wait + TICK).await;
        admitted.ping().await?;

        stop.send(()).map_err(|()| io::Error::other("session already stopped"))?;
        assert_matches!(admitted.closed().await, LeaseError::Closed);
        let mut cleanup = next_cleanup(cleaning).await?;
        assert_eq!(cleanup.label, label);
        let draining = Instant::now();
        cleanup.finish.closed().await;
        assert_eq!(Instant::now().duration_since(draining), wait, "the drain owns the cleanup until the deadline");
        Ok(())
    })
    .await?;
    assert_matches!(outcome.stop, Err(LeaseError::Timeout { limit, .. }) if limit == wait);
    assert!(outcome.failed_cleanups.is_empty(), "a dropped callback has no driver failure");
    assert_eq!(outcome.remaining, BTreeMap::from([(label, LeaseState::Cleaning { waiters: 0 })]));
    Ok(())
}
