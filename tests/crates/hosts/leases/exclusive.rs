use core::assert_matches;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};

use serde_json::json;
use tokio::io::{BufReader, duplex};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana_leases::server::Exclusive;
use zirbana_leases::{Client, Isolation, Lease, LeaseError, LeaseKey, LeaseRequest};

use super::fixtures::{DEADLINE, Failure, TICK, response, send};

// --- [FIXTURES] ------------------------------------------------------------------------

fn decode(bytes: &[u8]) -> Result<LeaseRequest<String>, String> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|error| error.path().to_string()) }

// --- [PIPELINE] ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn fixture_pipeline_preserves_input_order_and_releases_each_binding_on_its_own_lifetime() -> Result<(), Failure> {
    let label = LeaseKey::try_new("catalog")?;
    let (transport, stream) = duplex(4096);
    let fast_finished = Notify::new();
    let (finished, mut acquired) = mpsc::unbounded_channel();
    let (release, mut released) = mpsc::unbounded_channel();
    let expiry = NonZero::<u64>::MIN.saturating_add(24);
    let server = Exclusive { concurrency: NonZero::<usize>::MIN.saturating_add(1), .. };
    let drive = server.serve(
        stream,
        &label,
        pending(),
        decode,
        async |request, _| {
            let LeaseRequest { request, instance, .. } = request;
            match request.as_str() {
                "slow" => {
                    fast_finished.notified().await;
                    finished.send((request.clone(), instance)).map_err(io::Error::other)?;
                }
                "fast" => {
                    finished.send((request.clone(), instance)).map_err(io::Error::other)?;
                    fast_finished.notify_one();
                }
                "unavailable" => return Err(io::Error::new(ErrorKind::ResourceBusy, "catalog is restoring")),
                _ => (),
            }
            Ok((request.clone(), format!("{request}.example")))
        },
        async move |resource: &mut String| release.send(resource.clone()).map_err(io::Error::other),
    );

    let consume = async {
        let (mut client, held) = Client::attach(transport, NonZero::<usize>::MIN.saturating_add(4095)).await?;
        assert_eq!(held, label);
        let results = client
            .acquire::<_, String>([
                LeaseRequest { ttl_ms: Some(expiry), ..LeaseRequest::new("slow", Isolation::Exclusive) },
                LeaseRequest::new("unavailable", Isolation::Shared),
                LeaseRequest::new("fast", Isolation::Shared),
                LeaseRequest::new("retained", Isolation::Shared),
            ])
            .await?;
        let [Ok(slow), Err(LeaseError::Refused(unavailable)), Ok(fast), Ok(retained)] = results.as_slice() else {
            return Err(io::Error::other(format!("fixture results are out of order: {results:?}")).into());
        };
        assert_eq!(
            (slow.values.as_str(), unavailable.code, unavailable.message.as_str(), fast.values.as_str(), retained.values.as_str()),
            ("slow.example", -32603, "catalog is restoring", "fast.example", "retained.example")
        );
        assert_eq!(BTreeSet::from([slow.handle, fast.handle, retained.handle]).len(), 3);
        assert_eq!([acquired.recv().await, acquired.recv().await], [Some(("fast".to_owned(), Isolation::Shared)), Some(("slow".to_owned(), Isolation::Exclusive))]);

        client.return_lease(fast.handle).await?;
        assert_eq!(released.recv().await.as_deref(), Some("fast"));
        assert_matches!(timeout(Duration::from_millis(expiry.get()).checked_sub(TICK).ok_or_else(|| io::Error::other("expiry shorter than one tick"))?, released.recv()).await, Err(_));
        assert_eq!(released.recv().await.as_deref(), Some("slow"), "the timed binding expires while the connection stays open");
        assert_matches!(client.return_lease(slow.handle).await, Err(LeaseError::Refused(error)) if error.code == -32602 && error.data.as_deref() == Some(r#""handle""#));
        drop(client);
        assert_eq!(released.recv().await.as_deref(), Some("retained"));
        Ok::<_, Failure>(())
    };

    let (outcome, consumed) = timeout(DEADLINE, async { tokio::join!(drive, consume) }).await?;
    consumed?;
    outcome.result?;
    assert!(outcome.unreleased.is_empty());
    assert_matches!(released.try_recv(), Err(mpsc::error::TryRecvError::Disconnected), "each successful binding was released once");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn requests_past_the_bound_wait_for_their_turn() -> Result<(), Failure> {
    let label = LeaseKey::try_new("catalog")?;
    let (transport, stream) = duplex(4096);
    let limit = NonZero::<usize>::MIN.saturating_add(255);
    let server = Exclusive { concurrency: NonZero::<usize>::MIN, frame_limit: limit, max_pending: NonZero::<usize>::MIN };
    let drive = server.serve(stream, &label, pending(), decode, async |request, _| Ok::<_, io::Error>((request.request.clone(), request.request)), async |_: &mut String| Ok(()));
    let consume = async {
        let (mut client, _) = Client::attach(transport, limit).await?;
        let wanted = (0..45).map(|index| index.to_string()).collect::<Vec<_>>();
        let leased = client.acquire::<_, String>(wanted.iter().map(|name| LeaseRequest::new(name, Isolation::Shared))).await?;
        assert_eq!(leased.into_iter().map(|lease| lease.map(|held| held.values)).collect::<Result<Vec<_>, _>>()?, wanted);
        Ok::<_, Failure>(())
    };
    let (outcome, consumed) = timeout(DEADLINE, async { tokio::join!(drive, consume) }).await?;
    consumed?;
    Ok(outcome.result?)
}

#[tokio::test(start_paused = true)]
async fn a_cancellation_behind_every_waiting_request_is_read() -> Result<(), Failure> {
    let label = LeaseKey::try_new("catalog")?;
    let (transport, stream) = duplex(4096);
    let (lost, owner) = oneshot::channel::<()>();
    let server = Exclusive { concurrency: NonZero::<usize>::MIN, max_pending: NonZero::<usize>::MIN, .. };
    let drive = server.serve(
        stream,
        &label,
        async {
            drop(owner.await);
            LeaseError::Closed
        },
        decode,
        async |_, token: CancellationToken| {
            token.cancelled().await;
            Err::<(String, String), _>(io::Error::other("the caller left"))
        },
        async |_: &mut String| Ok(()),
    );
    let consume = async {
        let mut peer = BufReader::new(transport);
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":0, "result":"catalog"}));
        for id in 1..=20 {
            send(&mut peer, &json!({"jsonrpc":"2.0", "id":id, "method":"fixture", "params":{"request":"ledger"}})).await?;
        }
        send(&mut peer, &json!({"jsonrpc":"2.0", "method":"$/cancel", "params":{"id":20}})).await?;
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":20, "error":{"code":-32800, "message":"Request cancelled"}}));
        drop(lost);
        Ok::<_, Failure>(())
    };
    let (outcome, consumed) = timeout(DEADLINE, async { tokio::join!(drive, consume) }).await?;
    consumed?;
    assert_matches!(outcome.result, Err(LeaseError::LeaseLost(_)));
    Ok(())
}

// --- [CANCELLATION] --------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn cancellation_recovers_a_late_allocation_and_returns_the_failed_final_release() -> Result<(), Failure> {
    let label = LeaseKey::try_new("catalog")?;
    let (transport, stream) = duplex(4096);
    let (started, mut allocating) = mpsc::unbounded_channel();
    let (release, mut released) = mpsc::unbounded_channel();
    let (lost, owner) = oneshot::channel();
    let mut peer = BufReader::new(transport);
    let server = Exclusive { concurrency: NonZero::<usize>::MIN, .. };
    let drive = server.serve(
        stream,
        &label,
        async {
            drop(owner.await);
            LeaseError::Closed
        },
        decode,
        async move |request, token: CancellationToken| {
            if request.request.as_str() == "ledger" {
                started.send(()).map_err(io::Error::other)?;
                token.cancelled().await;
            }
            Ok((request.request.clone(), format!("{}.example", request.request)))
        },
        async move |resource: &mut String| {
            release.send(resource.clone()).map_err(io::Error::other)?;
            match resource.as_str() {
                "ledger" => Err(io::Error::new(ErrorKind::ResourceBusy, "ledger database is still busy")),
                _ => Ok(()),
            }
        },
    );

    let consume = async {
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":0, "result":"catalog"}));
        send(&mut peer, &json!({"jsonrpc":"2.0", "id":"allocate", "method":"fixture", "params":{"request":"ledger"}})).await?;
        assert_eq!(allocating.recv().await, Some(()), "the request reached its driver before cancellation");
        send(&mut peer, &json!({"jsonrpc":"2.0", "method":"$/cancel", "params":{"id":"allocate"}})).await?;
        assert_eq!(response(&mut peer).await?, json!({"jsonrpc":"2.0", "id":"allocate", "error":{"code":-32800, "message":"Request cancelled"}}));
        assert_eq!(released.recv().await.as_deref(), Some("ledger"), "a late successful allocation still receives compensating release");

        send(&mut peer, &json!({"jsonrpc":"2.0", "id":22, "method":"fixture", "params":{"request":"dashboard"}})).await?;
        let frame = response(&mut peer).await?;
        assert_eq!((frame.get("jsonrpc"), frame.get("id")), (Some(&json!("2.0")), Some(&json!(22))));
        let Lease { handle, values }: Lease<String> = serde_path_to_error::deserialize(frame.get("result").ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?).map_err(io::Error::other)?;
        assert_eq!(values, "dashboard.example");
        lost.send(()).map_err(|()| io::Error::other("the relay stopped before the owner closed"))?;
        Ok::<_, Failure>(handle)
    };

    let (outcome, dashboard) = timeout(DEADLINE, async { tokio::join!(drive, consume) }).await?;
    let dashboard = dashboard?;
    assert_matches!(outcome.result, Err(LeaseError::LeaseLost(cause)) if matches!(*cause, LeaseError::Closed));
    let attempts = [released.try_recv().map_err(io::Error::other)?, released.try_recv().map_err(io::Error::other)?];
    assert_eq!(BTreeSet::from(attempts), BTreeSet::from(["ledger".to_owned(), "dashboard".to_owned()]));
    assert_matches!(released.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
    let [(handle, resource, reason)] = outcome.unreleased.as_slice() else {
        return Err(io::Error::other(format!("one allocation requires final recovery: {:?}", outcome.unreleased)).into());
    };
    assert_ne!(*handle, dashboard);
    assert_eq!((resource.as_str(), reason.kind(), reason.to_string()), ("ledger", ErrorKind::ResourceBusy, "ledger database is still busy".to_owned()));
    Ok(())
}
