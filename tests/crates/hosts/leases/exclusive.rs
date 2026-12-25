use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::sync::{Notify, mpsc};
use tokio::task::yield_now;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_faults::abandoned;
use zirbana_leases::server::Exclusive;
use zirbana_leases::{Client, Isolation, LeaseError, LeaseKey, LeaseRequest, Refusal};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_hours(1);
const LIMIT: NonZero<usize> = const { NonZero::new(4096).unwrap() };
const BUSY: &str = "the catalog is restoring";

const fn shared<R>(request: R) -> LeaseRequest<R> { LeaseRequest::new(request, Isolation::Shared) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn each_request_gets_its_own_answer_and_each_resource_goes_back_once_in_its_time() -> Result<(), Box<dyn Error>> {
    const BATCH: u64 = 40;
    const REFUSED: u64 = 7;
    const TIMED: u64 = 3;
    const RETURNED: u64 = 5;
    let (key, lasts, concurrency) = (LeaseKey::try_new("catalog")?, const { NonZero::new(500).unwrap() }, const { NonZero::new(3).unwrap() });
    let (running, most) = (Cell::new(0), Cell::new(0));
    let (acquired, released) = (RefCell::new(BTreeMap::new()), RefCell::new(Vec::new()));
    let (near, far) = duplex(4096);
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<u64>, _: CancellationToken| {
        running.update(|count| count + 1);
        most.set(running.get().max(most.get()));
        sleep(Duration::from_millis(BATCH - request)).await;
        running.update(|count| count - 1);
        acquired.borrow_mut().insert(request, Instant::now());
        (request != REFUSED).then_some((request, request)).ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, BUSY))
    };
    let release = async |resource: &mut u64| {
        released.borrow_mut().push((*resource, Instant::now()));
        Ok(())
    };
    let serving = Exclusive { concurrency, .. }.serve(far, &key, pending(), |bytes| serde_json::from_slice(bytes).map_err(|error| error.to_string()), acquire, release);
    let calling = async {
        let (mut client, attached) = Client::attach(near, LIMIT).await?;
        let requests = (0..BATCH).map(|request| LeaseRequest { ttl_ms: (request == TIMED).then_some(lasts), ..shared(request) });
        let answers = client.acquire::<_, u64>(requests).await;
        let given = answers.iter().map(|answer| match answer {
            Ok(lease) => Ok(lease.values),
            Err(LeaseError::Refused(refusal)) => Err(Some(refusal.clone())),
            Err(_) => Err(None),
        });
        let wanted = (0..BATCH).map(|request| if request == REFUSED { Err(Some(Refusal { code: -32603, message: BUSY.to_owned(), data: None })) } else { Ok(request) });
        assert_eq!((attached, given.collect::<Vec<_>>()), (key.clone(), wanted.collect::<Vec<_>>()));
        let handles = answers.into_iter().flatten().map(|lease| (lease.values, lease.handle)).collect::<BTreeMap<_, _>>();
        client.return_lease(*handles.get(&RETURNED).ok_or("a returned lease")?).await?;
        sleep(Duration::from_secs(1)).await;
        assert_eq!(released.borrow().iter().map(|(resource, _)| *resource).collect::<Vec<_>>(), [RETURNED, TIMED], "the others are still held");
        assert_matches!(client.return_lease(*handles.get(&TIMED).ok_or("a timed lease")?).await, Err(LeaseError::Refused(refusal)) if refusal.code == -32602);
        Ok::<_, Box<dyn Error>>(())
    };
    let (outcome, called) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    called?;
    outcome.result?;
    assert_eq!((outcome.unreleased.len(), most.get()), (0, concurrency.get()));
    let mut released = released.into_inner();
    released.sort_unstable();
    assert_eq!(released.iter().map(|(resource, _)| *resource).collect::<Vec<_>>(), (0..BATCH).filter(|request| *request != REFUSED).collect::<Vec<_>>());
    let expired = released.iter().find(|(resource, _)| *resource == TIMED).zip(acquired.borrow().get(&TIMED).copied()).map(|((_, end), start)| end.duration_since(start));
    assert_eq!(expired, Some(Duration::from_millis(lasts.get())));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_resource_nobody_is_left_to_use_is_released_or_handed_back() -> Result<(), Box<dyn Error>> {
    let key = LeaseKey::try_new("catalog")?;
    let (started, abandoning) = (Notify::new(), Notify::new());
    let (release, mut released) = mpsc::unbounded_channel();
    let (near, far) = duplex(4096);
    let lost = async {
        abandoning.notified().await;
        LeaseError::Closed
    };
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>, cancelled: CancellationToken| {
        if request == "ledger" {
            started.notify_one();
            cancelled.cancelled().await;
        }
        Ok((request, ()))
    };
    let give_back = async |resource: &mut String| {
        release.send(resource.clone()).map_err(io::Error::other)?;
        (resource.as_str() != "ledger").then_some(()).ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, BUSY))
    };
    let decode = |bytes: &[u8]| serde_json::from_slice(bytes).map_err(|error| error.to_string());
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, lost, decode, acquire, give_back);
    let calling = async {
        let (reader, mut writer) = tokio::io::split(near);
        let mut lines = BufReader::new(reader).lines();
        let mut answer = async || Ok::<_, Box<dyn Error>>(serde_json::from_str::<Value>(&lines.next_line().await?.ok_or("the server closed the connection")?)?);
        assert_eq!(answer().await?, json!({"jsonrpc": "2.0", "id": 0, "result": "catalog"}));
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"late\",\"method\":\"fixture\",\"params\":{\"request\":\"ledger\"}}\n").await?;
        started.notified().await;
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"$/cancel\",\"params\":{\"id\":\"late\"}}\n").await?;
        let cancelled = answer().await?;
        assert_eq!((cancelled.get("id"), cancelled.pointer("/error/code")), (Some(&json!("late")), Some(&json!(-32800))));
        assert_eq!(released.recv().await.as_deref(), Some("ledger"), "a resource that arrives after its request was cancelled goes back");
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"fixture\",\"params\":{\"request\":\"search\"}}\n").await?;
        let handle = answer().await?.pointer("/result/handle").and_then(Value::as_u64).ok_or("a lease has a handle")?;
        abandoning.notify_one();
        let mut last = [released.recv().await, released.recv().await];
        last.sort_unstable();
        assert_eq!(last, ["ledger", "search"].map(|resource| Some(resource.to_owned())), "an owner that is lost ends every lease");
        Ok::<_, Box<dyn Error>>(handle)
    };
    let (outcome, handle) = timeout(DEADLINE, async { tokio::join!(serving, calling) }).await?;
    let handle = handle?;
    assert_matches!(outcome.result, Err(LeaseError::LeaseLost(cause)) if matches!(*cause, LeaseError::Closed));
    let unreleased = outcome.unreleased.into_iter().map(|(held, resource, error)| (held.to_string() == handle.to_string(), resource, error.kind()));
    assert_eq!(unreleased.collect::<Vec<_>>(), [(false, "ledger".to_owned(), ErrorKind::ResourceBusy)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_call_dropped_at_any_await_leaves_its_connection_in_use_and_no_resource_behind() -> Result<(), Box<dyn Error>> {
    let key = LeaseKey::try_new("catalog")?;
    let (acquired, released) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let (near, far) = duplex(16);
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<String>, _: CancellationToken| {
        acquired.borrow_mut().push(request.clone());
        yield_now().await;
        Ok((request.clone(), request))
    };
    let release = async |resource: &mut String| {
        released.borrow_mut().push(resource.clone());
        Ok::<_, io::Error>(())
    };
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, pending(), |bytes| serde_json::from_slice(bytes).map_err(|error| error.to_string()), acquire, release);
    let calling = async {
        let (mut client, _) = Client::attach(near, LIMIT).await?;
        for polls in 0.. {
            let is_done = abandoned(polls, client.acquire::<_, String>(["first", "second"].map(|name| shared(format!("{name} {polls}"))))).await.is_some();
            let wanted = format!("next {polls}");
            let next = client.acquire::<_, String>([shared(&wanted)]).await.pop().ok_or("one request has one answer")??;
            assert_eq!(next.values, wanted, "after a call dropped at {polls} polls");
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
    let (mut acquired, mut released) = (acquired.into_inner(), released.into_inner());
    acquired.sort_unstable();
    released.sort_unstable();
    assert_eq!((outcome.unreleased.len(), released), (0, acquired));
    Ok(())
}
