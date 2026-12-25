use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
use tokio::sync::Notify;
use tokio::task::yield_now;
use tokio::time::{Instant, sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_leases::server::Exclusive;
use zirbana_leases::{Client, Isolation, LeaseError, LeaseKey, LeaseRequest, Refusal};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_hours(1);
const LIMIT: NonZero<usize> = const { NonZero::new(4096).unwrap() };
const BUSY: &str = "the catalog is restoring";

const fn shared<R>(request: R) -> LeaseRequest<R> { LeaseRequest::new(request, Isolation::Shared) }

fn decode(bytes: &[u8]) -> Result<LeaseRequest<String>, String> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|error| error.path().to_string()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn each_request_waits_for_its_turn_and_gets_its_own_answer() -> Result<(), Box<dyn Error>> {
    const BATCH: u64 = 45;
    let (key, concurrency) = (LeaseKey::try_new("catalog")?, const { NonZero::new(3).unwrap() });
    let (running, most, released) = (Cell::new(0), Cell::new(0), RefCell::new(Vec::new()));
    let (near, far) = duplex(4096);
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>| {
        running.update(|count| count + 1);
        most.set(running.get().max(most.get()));
        sleep(Duration::from_millis(BATCH - request.parse::<u64>().map_err(io::Error::other)?)).await;
        running.update(|count| count - 1);
        (request != "7").then_some((request.clone(), request)).ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, BUSY))
    };
    let release = async |resource: &mut String| {
        released.borrow_mut().push(resource.clone());
        Ok(())
    };
    let serving = Exclusive { concurrency, max_pending: NonZero::<usize>::MIN, .. }.serve(far, &key, pending(), decode, acquire, release);
    let calling = async {
        let (mut client, attached) = Client::attach(near, LIMIT).await?;
        let answers = client.acquire::<_, String>((0..BATCH).map(|request| shared(request.to_string()))).await;
        let first = answers.first().and_then(|answer| answer.as_ref().ok()).ok_or("the first request has a lease")?.handle;
        let given = answers.into_iter().map(|answer| match answer {
            Ok(lease) => Ok(lease.values),
            Err(LeaseError::Refused(refusal)) => Err(Some(refusal)),
            Err(_) => Err(None),
        });
        let wanted = (0..BATCH).map(|request| if request == 7 { Err(Some(Refusal { code: -32603, message: BUSY.to_owned(), data: None })) } else { Ok(request.to_string()) });
        assert_eq!((attached, given.collect::<Vec<_>>()), (key.clone(), wanted.collect::<Vec<_>>()));
        client.return_lease(first).await?;
        assert_eq!(*released.borrow(), ["0"], "the others are still held");
        assert_matches!(client.return_lease(first).await, Err(LeaseError::Refused(refusal)) if refusal.code == -32602);
        Ok::<_, Box<dyn Error>>(())
    };
    let (outcome, called) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    called?;
    outcome.result?;
    let mut returned = released.take().iter().map(|resource| resource.parse()).collect::<Result<Vec<u64>, _>>()?;
    returned.sort_unstable();
    assert_eq!((outcome.unreleased.len(), most.get(), returned), (0, concurrency.get(), (0..BATCH).filter(|request| *request != 7).collect()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_resource_goes_back_in_its_time_beside_withdrawn_acquisitions_and_a_peer_that_stopped_reading() -> Result<(), Box<dyn Error>> {
    let (key, started, slow, ended, released) = (LeaseKey::try_new("catalog")?, Instant::now(), Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let (near, far) = duplex(4096);
    let (reader, mut writer) = split(near);
    let mut lines = BufReader::new(reader).lines();
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>| {
        if ["cancelled", "lost"].contains(&request.as_str()) {
            slow.notify_one();
            let _ended = DropGuard::new((), |()| ended.borrow_mut().push((started.elapsed().as_secs(), request.clone())));
            sleep(Duration::from_hours(1)).await;
        }
        Ok((request, ()))
    };
    let release = async |resource: &mut String| {
        released.borrow_mut().push((started.elapsed().as_secs(), resource.clone()));
        (resource.as_str() != "kept").ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, BUSY))
    };
    let lost = async {
        sleep(Duration::from_secs(61)).await;
        LeaseError::Closed
    };
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, lost, decode, acquire, release);
    let calling = async {
        let mut call = async |id: u64, method: &str, params: Value| {
            writer.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).as_bytes()).await?;
            let reply = lines.next_line().await?.ok_or("the server closed the connection")?.parse::<Value>()?;
            Ok::<_, Box<dyn Error>>(reply)
        };
        assert_eq!(call(1, "fixture", json!({"request": "returned"})).await?, json!({"jsonrpc": "2.0", "id": 0, "result": "catalog"}));
        let handle = call(2, "fixture", json!({"request": "timed", "ttl_ms": 30_000})).await?.pointer("/result/handle").cloned();
        for (id, method, params) in [(3, "fixture", json!({"request": "kept"})), (4, "fixture", json!({"request": "cancelled"}))] {
            call(id, method, params).await?;
        }
        slow.notified().await;
        assert_eq!(call(5, "release", json!({"handle": handle})).await?, json!({"jsonrpc": "2.0", "id": 5, "result": null}));
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"$/cancel\",\"params\":{\"id\":4}}\n").await?;
        let cancelled = lines.next_line().await?.ok_or("the server closed the connection")?.parse::<Value>()?;
        assert_eq!((cancelled.get("id"), cancelled.pointer("/error/code"), started.elapsed()), (Some(&json!(4)), Some(&json!(-32800)), Duration::ZERO));
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"fixture\",\"params\":{\"request\":\"lost\"}}\n").await?;
        slow.notified().await;
        Ok::<_, Box<dyn Error>>(writer.write_all(&b"{}\n".repeat(1_000)).await?)
    };
    let (outcome, called) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    called?;
    assert_matches!(outcome.result, Err(LeaseError::LeaseLost(cause)) if matches!(*cause, LeaseError::Closed));
    assert_eq!(outcome.unreleased.into_iter().map(|(_, resource, error)| (resource, error.kind())).collect::<Vec<_>>(), [("kept".to_owned(), ErrorKind::ResourceBusy)]);
    let named = |entries: &[(u64, &str)]| entries.iter().map(|&(at, resource)| (at, resource.to_owned())).collect::<Vec<_>>();
    assert_eq!((ended.take(), released.take()), (named(&[(0, "cancelled"), (61, "lost")]), named(&[(0, "returned"), (30, "timed"), (61, "kept")])));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_ends_its_input_is_answered_and_waits_for_no_acquisition() -> Result<(), Box<dyn Error>> {
    let (key, started, released) = (LeaseKey::try_new("catalog")?, Instant::now(), RefCell::new(Vec::new()));
    let (near, far) = duplex(4096);
    let (reader, mut writer) = split(near);
    let mut lines = BufReader::new(reader).lines();
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>| {
        if request != "held" {
            pending::<()>().await;
        }
        Ok::<_, io::Error>((request, ()))
    };
    let release = async |resource: &mut String| {
        released.borrow_mut().push(resource.clone());
        Ok(())
    };
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, pending(), decode, acquire, release);
    let calling = async {
        for (id, request) in [(1, "held"), (2, "acquiring"), (3, "queued")] {
            writer.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": "fixture", "params": {"request": request}})).as_bytes()).await?;
        }
        let mut answers = vec![lines.next_line().await?, lines.next_line().await?];
        writer.shutdown().await?;
        answers.extend([lines.next_line().await?, lines.next_line().await?, lines.next_line().await?]);
        let read = answers.into_iter().flatten().map(|line| line.parse::<Value>().map(|answer| (answer.get("id").and_then(Value::as_u64), answer.pointer("/error/code").and_then(Value::as_i64))));
        Ok::<_, Box<dyn Error>>(read.collect::<Result<BTreeMap<_, _>, _>>()?)
    };
    let (outcome, answered) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    outcome.result?;
    let wanted = BTreeMap::from([(Some(0), None), (Some(1), None), (Some(2), Some(-32800)), (Some(3), Some(-32800))]);
    assert_eq!((answered?, released.take(), started.elapsed()), (wanted, vec!["held".to_owned()], Duration::ZERO));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_call_dropped_at_any_await_leaves_its_connection_in_use_and_no_resource_behind() -> Result<(), Box<dyn Error>> {
    let (key, acquired, released) = (LeaseKey::try_new("catalog")?, RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let (near, far) = duplex(16);
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>| {
        yield_now().await;
        if request == "endless" {
            pending::<()>().await;
        }
        acquired.borrow_mut().push(request.clone());
        Ok((request.clone(), request))
    };
    let release = async |resource: &mut String| {
        released.borrow_mut().push(resource.clone());
        Ok::<_, io::Error>(())
    };
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, pending(), decode, acquire, release);
    let calling = async {
        let (mut client, _) = Client::attach(near, LIMIT).await?;
        for polls in 0.. {
            let is_done = abandoned(polls, client.acquire::<_, String>(["first", "second"].map(shared))).await.is_some();
            if is_done {
                assert_matches!(timeout(Duration::from_secs(1), client.acquire::<_, String>([shared("endless")])).await, Err(_));
            }
            let next = client.acquire::<_, String>([shared(polls.to_string())]).await.pop().ok_or("one request has one answer")??;
            assert_eq!(next.values, polls.to_string(), "after a call dropped at {polls} polls");
            client.return_lease(next.handle).await?;
            if is_done {
                break;
            }
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let (outcome, called) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    called?;
    outcome.result?;
    let [taken, returned] = [acquired, released].map(|names| {
        let mut names = names.into_inner();
        names.sort_unstable();
        names
    });
    assert_eq!((outcome.unreleased.len(), returned), (0, taken));
    Ok(())
}
