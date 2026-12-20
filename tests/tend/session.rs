use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::io;
use std::path::Path;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};
use zirbana_document::session::Label;
use zirbana_session::client::{Lease, label};
use zirbana_session::error::LeaseError;
use zirbana_session::server::{LeasePolicy, serve};

const DEADLINE: Duration = Duration::from_secs(5);
const GRACE: Duration = Duration::from_millis(20);

type Cleanup = (Label, oneshot::Sender<io::Result<()>>);

#[rstest]
#[case::without_a_namespace(None, "37ce72412d54753578f0a288dd1c77b5bc7885fc50b103d3d5903b4d8471b206")]
#[case::in_a_pid_namespace(Some(4_026_531_836), "b516dac7c9fbff7c5f1f727f359990459d86d23e458e3f9839938613f9ee5c86")]
fn caller_label_remains_compatible_with_existing_session_objects(#[case] namespace: Option<u64>, #[case] digest: &str) {
    assert_eq!(label(71_692, 1_764_000_000, 4242, namespace).as_ref(), digest, "the process and namespace identify the same persisted Docker labels across versions");
}

#[tokio::test]
async fn owned_lease_correlates_the_reply_and_reports_an_unsolicited_line() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Clone, Copy)]
    enum Reply {
        Admitted,
        Repeated,
        ForeignId,
        ForeignLabel,
        MissingVersion,
    }

    let requested = Label::try_new("fixture-catalog")?;
    for reply in [Reply::Admitted, Reply::Repeated, Reply::ForeignId, Reply::ForeignLabel, Reply::MissingVersion] {
        let (client, peer) = duplex(4096);
        let exchange = async {
            let mut peer = BufReader::new(peer);
            let mut line = String::new();
            peer.read_line(&mut line).await?;
            let request: Value = serde_json::from_str(&line)?;
            let id = request.get("id").ok_or_else(|| io::Error::other(format!("hold omitted its request ID: {request}")))?;
            assert!(id.is_string() || id.is_number(), "the hold needs a JSON-RPC request ID: {request}");
            assert_eq!(request, json!({"jsonrpc":"2.0", "id":id, "method":"hold", "params":{"label":"fixture-catalog"}}), "the peer uses the established line protocol");
            let acknowledged = match reply {
                Reply::Admitted | Reply::Repeated => json!({"jsonrpc":"2.0", "id":id, "result":"fixture-catalog"}),
                Reply::ForeignId => json!({"jsonrpc":"2.0", "id":"unrelated", "result":"fixture-catalog"}),
                Reply::ForeignLabel => json!({"jsonrpc":"2.0", "id":id, "result":"fixture-billing"}),
                Reply::MissingVersion => json!({"id":id, "result":"fixture-catalog"}),
            }.to_string();
            let bytes = match reply {
                Reply::Repeated => format!("{acknowledged}\n{acknowledged}\n"),
                _ => format!("{acknowledged}\n"),
            };
            peer.get_mut().write_all(bytes.as_bytes()).await?;
            Ok::<_, Box<dyn Error>>((id.clone(), acknowledged))
        };
        let (answer, exchange) = timeout(DEADLINE, async { tokio::join!(Lease::hold(client, &requested), exchange) }).await?;
        let (id, acknowledged) = exchange?;
        match (reply, answer) {
            (Reply::Admitted | Reply::Repeated, Ok(mut held)) => {
                assert_eq!(held.acknowledgement(), acknowledged, "attach relays the admitted reply verbatim");
                let closed = timeout(DEADLINE, held.closed()).await?;
                assert_matches!((reply, closed), (Reply::Admitted, LeaseError::Closed) | (Reply::Repeated, LeaseError::Unexpected), "EOF and an extra response are different session outcomes");
            }
            (Reply::ForeignId, Err(LeaseError::Identity { expected, received })) => {
                assert_eq!((serde_json::to_value(expected)?, serde_json::to_value(received)?), (id, json!("unrelated")), "the refusal reports both request IDs");
            }
            (Reply::ForeignLabel, Err(LeaseError::Mismatch { expected, received })) => {
                assert_eq!((expected.as_ref(), received.as_ref()), ("fixture-catalog", "fixture-billing"), "the refusal reports both session labels");
            }
            (Reply::MissingVersion, Err(LeaseError::Version)) => (),
            (reply, answer) => return Err(io::Error::other(format!("wrong hold outcome for {reply:?}: {answer:?}")).into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn dropping_the_last_lease_cleans_only_its_label_before_idle() -> Result<(), Box<dyn Error>> {
    with_server(async |socket, cleaning| {
        let shared = Label::try_new("shared")?;
        let separate = Label::try_new("separate")?;
        let first = Lease::hold(UnixStream::connect(socket).await?, &shared).await?;
        let remaining = Lease::hold(UnixStream::connect(socket).await?, &shared).await?;
        let independent = Lease::hold(UnixStream::connect(socket).await?, &separate).await?;
        drop((first, independent));

        let (cleaned, settle) = next_cleanup(cleaning).await?;
        assert_eq!(cleaned, separate, "the independent owner has disconnected and the shared lease remains open");
        settle.send(Ok(())).map_err(|_| io::Error::other("independent cleanup was abandoned"))?;
        let early = timeout(GRACE, cleaning.recv()).await;
        assert_matches!(early, Err(_), "the live shared owner prevents cleanup and idle");

        let disconnected = Instant::now();
        drop(remaining);
        let (cleaned, settle) = next_cleanup(cleaning).await?;
        assert_eq!(cleaned, shared, "the shared label drops on the final disconnect");
        assert!(disconnected.elapsed() >= GRACE, "cleanup must wait through the grace period");
        settle.send(Ok(())).map_err(|_| io::Error::other("shared cleanup was abandoned"))?;
        assert_eq!(cleaning.recv().await.map(|(label, _)| label), None, "the server goes idle after each label is cleaned exactly once");
        Ok(())
    }).await
}

#[tokio::test]
async fn failed_cleanup_refuses_the_waiting_hold_and_retries_before_admitting_another() -> Result<(), Box<dyn Error>> {
    with_server(async |socket, cleaning| {
        let fixture = Label::try_new("fixture")?;
        let unrelated = Label::try_new("unrelated")?;
        drop(Lease::hold(UnixStream::connect(socket).await?, &fixture).await?);
        let (requested, settle) = next_cleanup(cleaning).await?;
        assert_eq!(requested, fixture, "the original lease starts cleanup for its own label");

        let mut waiting = UnixStream::connect(socket).await?;
        waiting.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"waiting\",\"method\":\"hold\",\"params\":{\"label\":\"fixture\"}}\n").await?;
        let mut waiting = BufReader::new(waiting).lines();
        let independent = Lease::hold(UnixStream::connect(socket).await?, &unrelated).await?;
        let early = timeout(GRACE, waiting.next_line()).await;
        assert_matches!(early, Err(_), "the shared label cannot be admitted while its cleanup is running");
        settle.send(Err(io::Error::other("fixture directory remained busy"))).map_err(|_| io::Error::other("the pending cleanup was abandoned"))?;
        let line = waiting.next_line().await?.ok_or_else(|| io::Error::other("the failed hold closed without its refusal"))?;
        assert_eq!(
            serde_json::from_str::<Value>(&line)?,
            json!({"jsonrpc":"2.0","id":"waiting","error":{"code":-32603,"message":"could not clean session `fixture`: fixture directory remained busy"}}),
            "the waiter receives the cleanup failure on its own request ID",
        );

        let retry = Lease::hold(UnixStream::connect(socket).await?, &fixture);
        let finish = async {
            let (requested, settle) = next_cleanup(cleaning).await?;
            assert_eq!(requested, fixture, "a new holder must retry the failed cleanup for the same label");
            let mut cancelled = UnixStream::connect(socket).await?;
            cancelled.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"cancelled\",\"method\":\"hold\",\"params\":{\"label\":\"fixture\"}}\n").await?;
            cancelled.shutdown().await?;
            let mut reply = Vec::new();
            cancelled.read_to_end(&mut reply).await?;
            assert!(reply.is_empty(), "the disconnected waiting hold ends while cleanup is still running: {reply:?}");
            settle.send(Ok(())).map_err(|_| io::Error::other("the retry was abandoned"))
        };
        let (admitted, finished) = tokio::join!(retry, finish);
        finished?;
        let admitted = admitted?;
        drop(admitted);
        let (requested, settle) = next_cleanup(cleaning).await?;
        assert_eq!(requested, fixture, "the new ownership has a cleanup of its own");
        settle.send(Ok(())).map_err(|_| io::Error::other("cleanup of the retry lease was abandoned"))?;
        drop(independent);
        let (requested, settle) = next_cleanup(cleaning).await?;
        assert_eq!(requested, unrelated, "a blocked fixture never changes another label's ownership");
        settle.send(Ok(())).map_err(|_| io::Error::other("the independent cleanup was abandoned"))?;
        Ok(())
    }).await
}

async fn with_server(client: impl AsyncFnOnce(&Path, &mut mpsc::UnboundedReceiver<Cleanup>) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("session.sock");
    let listener = UnixListener::bind(&socket)?;
    let (clean, mut cleaning) = mpsc::unbounded_channel();
    let server = async move {
        serve(
            listener,
            LeasePolicy { grace: GRACE, idle: Duration::from_secs(1) },
            async |label: &Label| {
                let (settle, outcome) = oneshot::channel();
                clean.send((label.clone(), settle)).map_err(io::Error::other)?;
                outcome.await.map_err(io::Error::other)?
            },
            async || Ok::<_, io::Error>(()),
            pending(),
        ).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, async { tokio::try_join!(server, client(&socket, &mut cleaning)).map(drop) }).await?
}

async fn next_cleanup(cleaning: &mut mpsc::UnboundedReceiver<Cleanup>) -> io::Result<Cleanup> {
    cleaning.recv().await.ok_or_else(|| io::Error::other("the session went idle without starting cleanup"))
}
