use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_leases::server::Exclusive;
use zirbana_leases::{Client, Isolation, LeaseError, LeaseKey, LeaseRequest};

// --- [FIXTURES] ------------------------------------------------------------------------

const fn shared(request: u32) -> LeaseRequest<u32> { LeaseRequest::new(request, Isolation::Shared) }

fn decode(bytes: &[u8]) -> Result<LeaseRequest<u32>, String> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    serde_path_to_error::deserialize(&mut input).map_err(|error| error.path().to_string())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn each_request_gets_its_own_answer_and_each_resource_goes_back_once_and_in_time() -> Result<(), Box<dyn Error>> {
    let (concurrency, limit) = const { (NonZero::new(2).unwrap(), NonZero::new(4096).unwrap()) };
    let [slow, timed, stuck] = [1_001, 1_002, 1_003];
    let [patience, lifetime, slowness] = [1, 30, 60].map(Duration::from_secs);
    let (key, running, abandoning) = (LeaseKey::try_new("catalog")?, Cell::new(0), Notify::new());
    let (acquired, released) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let (mut near, far) = duplex(256);
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<u32>| {
        running.update(|count| count + 1);
        let _running = DropGuard::new((), |()| running.update(|count| count - 1));
        assert!(running.get() <= concurrency.get(), "{} acquisitions run at once", running.get());
        sleep(if request == slow { slowness } else { Duration::from_millis(20) / (request + 1) }).await;
        acquired.borrow_mut().push(request);
        Ok((request, request))
    };
    let release = async |resource: &mut u32| {
        released.borrow_mut().push((*resource, Instant::now()));
        (*resource != stuck).ok_or_else(|| io::Error::from(ErrorKind::ResourceBusy))
    };
    let server = Exclusive { concurrency, max_pending: NonZero::<usize>::MIN, .. };
    let serving = server.serve(far, &key, abandoning.notified().map(|()| LeaseError::Closed), decode, acquire, release);
    let calling = async {
        let (mut client, _) = Client::attach(&mut near, limit).await?;
        for (polls, request) in (0..).zip(100..) {
            let answers = abandoned(polls, client.acquire::<_, u32>((0..6).map(shared))).await.transpose()?;
            let next = client.acquire::<_, u32>([shared(request)]).await?.pop().ok_or("one request has one answer")??;
            assert_eq!(next.values, request, "after a call dropped at {polls} polls");
            if let Some(answers) = answers {
                let given = answers.into_iter().map(|answer| answer.map(|lease| lease.values)).collect::<Result<Vec<_>, _>>()?;
                assert_eq!(given, [0, 1, 2, 3, 4, 5]);

                client.acquire::<_, u32>([LeaseRequest { ttl_ms: NonZero::new(30_000), ..shared(timed) }, shared(stuck)]).await?;
                let begun = Instant::now();
                assert_matches!(timeout(patience, client.acquire::<_, u32>([slow; 2].map(shared))).await, Err(_));
                client.return_lease(next.handle).await?;
                assert_eq!((running.get(), begun.elapsed()), (0, patience), "a cancelled acquisition ends at once, and a release waits for none");
                drop(client);
                let flood = b"{}\n".repeat(1_000);
                assert_matches!(timeout(slowness, near.write_all(&flood)).await, Err(_), "nobody reads the answers");
                let ended = released.borrow().iter().copied().filter(|(resource, _)| *resource >= slow).collect::<Vec<_>>();
                assert_eq!(ended, [(timed, begun + lifetime)]);
                abandoning.notify_one();
                break;
            }
            client.return_lease(next.handle).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let (outcome, called) = timeout(Duration::from_hours(1), async { tokio::join!(serving, calling) }).await?;
    called?;
    assert_matches!(outcome.result, Err(LeaseError::LeaseLost(_)));
    assert_eq!(outcome.unreleased.into_iter().map(|(_, resource, _)| resource).collect::<Vec<_>>(), [stuck]);
    let (mut taken, mut returned) = (acquired.into_inner(), released.into_inner().into_iter().map(|(resource, _)| resource).collect::<Vec<_>>());
    taken.sort_unstable();
    returned.sort_unstable();
    assert_eq!(returned, taken);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_that_ends_its_input_is_answered_and_waits_for_no_acquisition() -> Result<(), Box<dyn Error>> {
    const HELD: u32 = 1;
    let (key, begun, released) = (LeaseKey::try_new("catalog")?, Instant::now(), RefCell::new(Vec::new()));
    let (near, far) = duplex(4096);
    let (reader, mut writer) = split(near);
    let mut lines = BufReader::new(reader).lines();
    let acquire = async |LeaseRequest { request, .. }: LeaseRequest<u32>| {
        if request != HELD {
            pending::<()>().await;
        }
        Ok::<_, io::Error>((request, ()))
    };
    let release = async |resource: &mut u32| {
        released.borrow_mut().push(*resource);
        Ok(())
    };
    let serving = Exclusive { concurrency: NonZero::<usize>::MIN, .. }.serve(far, &key, pending(), decode, acquire, release);
    let calling = async {
        for request in [HELD, 2, 3] {
            writer.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": request, "method": "fixture", "params": {"request": request}})).as_bytes()).await?;
        }
        let mut answers = vec![lines.next_line().await?, lines.next_line().await?];
        writer.shutdown().await?;
        while let Some(line) = lines.next_line().await? {
            answers.push(Some(line));
        }
        let read = answers.into_iter().flatten().map(|line| line.parse::<Value>().map(|answer| (answer.get("id").and_then(Value::as_u64), answer.pointer("/error/code").and_then(Value::as_i64))));
        Ok::<_, Box<dyn Error>>(read.collect::<Result<BTreeMap<_, _>, _>>()?)
    };
    let (outcome, answered) = timeout(Duration::from_hours(1), async { tokio::join!(serving, calling) }).await?;
    outcome.result?;
    let wanted = BTreeMap::from([(Some(0), None), (Some(1), None), (Some(2), Some(-32800)), (Some(3), Some(-32800))]);
    assert_eq!((answered?, released.take(), begun.elapsed()), (wanted, vec![HELD], Duration::ZERO));
    Ok(())
}
