use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::ready;
use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, mpsc::channel};

use axum::Router;
use axum::http::{Method, StatusCode, Uri};
use futures::{FutureExt, StreamExt, stream};
use proptest::prelude::{Strategy, any, prop_assert_eq};
use proptest::property_test;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::yield_now;
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana_faults::wire::{http_over_tcp, postgres, served};
use zirbana_faults::{Failpoint, Fault, Pause, Schedule, SweepError, block_on_paused, interleave, sweep};

// --- [VALUES] --------------------------------------------------------------------------

const RIVAL: usize = 9;
const SLOW: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::Error)]
struct Lost;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn effect(point: &Failpoint, effects: &RefCell<Vec<usize>>, id: usize, takes: Duration) -> Result<usize, Lost> {
    let work = async {
        sleep(takes).await;
        effects.borrow_mut().push(id);
        Ok(id)
    };
    point.call(work, || Lost).await
}

async fn program(point: &Failpoint, effects: &RefCell<Vec<usize>>) -> [Result<usize, Lost>; 3] {
    let call = async |id| effect(point, effects, id, Duration::ZERO).await;
    [call(0).await, call(1).await, call(2).await]
}

async fn is_answered(address: SocketAddr, method: Method, path: &str) -> io::Result<bool> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(format!("{method} {path} HTTP/1.1\r\nhost: store.test\r\nconnection: close\r\n\r\n").as_bytes()).await?;
    let mut answer = Vec::new();
    match stream.read_to_end(&mut answer).await {
        Err(failure) if failure.kind() != io::ErrorKind::ConnectionReset => Err(failure),
        Ok(_) | Err(_) => Ok(answer.starts_with(b"HTTP/1.1 200")),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FAULTS]

#[rstest]
#[case::lost_request(Fault::LostRequest, &[0, RIVAL, 2], Some([Ok(0), Err(Lost), Ok(2)]))]
#[case::lost_reply(Fault::LostReply, &[0, 1, RIVAL, 2], Some([Ok(0), Err(Lost), Ok(2)]))]
#[case::delayed_request(Fault::DelayedRequest, &[0, RIVAL, 1, 2], Some([Ok(0), Ok(1), Ok(2)]))]
#[case::delayed_reply(Fault::DelayedReply, &[0, 1, RIVAL, 2], Some([Ok(0), Ok(1), Ok(2)]))]
#[case::unreachable(Fault::Unreachable, &[0, RIVAL], Some([Ok(0), Err(Lost), Err(Lost)]))]
#[case::crash_before(Fault::CrashBefore, &[0, RIVAL], None)]
#[case::crash_after(Fault::CrashAfter, &[0, 1, RIVAL], None)]
#[case::cancellation(Fault::Cancellation, &[0, 1, RIVAL], None)]
#[tokio::test(start_paused = true)]
async fn a_fault_decides_what_took_effect_before_a_rival_and_what_the_program_learns(#[case] fault: Fault, #[case] applied: &[usize], #[case] answers: Option<[Result<usize, Lost>; 3]>) {
    let (point, effects) = (fault.at(1), RefCell::new(Vec::new()));
    let (answered, rival) = point.preempt(program(&point, &effects), effect(&Failpoint::off(), &effects, RIVAL, SLOW)).await;
    assert_eq!((effects.borrow().as_slice(), answered, rival), (applied, answers, Ok(RIVAL)), "{point}");
}

#[tokio::test(start_paused = true)]
async fn a_crash_finishes_the_calls_under_way_and_lets_no_later_one_through() {
    let (point, effects) = (Fault::CrashBefore.at(1), RefCell::new(Vec::new()));
    let later = async {
        sleep(SLOW / 2).await;
        effect(&point, &effects, 2, Duration::ZERO).await
    };
    let concurrent = async { tokio::join!(biased; effect(&point, &effects, 0, SLOW), effect(&point, &effects, 1, Duration::ZERO), later) };
    let ended = point.run(concurrent).await;
    assert_eq!((effects.borrow().as_slice(), ended), ([0].as_slice(), None));
}

#[tokio::test(start_paused = true)]
async fn a_cancellation_ends_one_program_and_no_later_one() {
    let (point, effects) = (Fault::Cancellation.at(0), RefCell::new(Vec::new()));
    let ended = [point.run(program(&point, &effects)).await, point.run(program(&point, &effects)).await];
    assert_eq!((effects.borrow().as_slice(), ended), ([0, 0, 1, 2].as_slice(), [None, Some([Ok(0), Ok(1), Ok(2)])]));
}

// --- [PAUSES]

#[rstest]
#[case::before_its_effect(Pause::before(0), &[1], &[1, 0])]
#[case::after_its_effect(Pause::after(0), &[0, 1], &[0, 1])]
#[tokio::test(start_paused = true)]
async fn a_paused_call_waits_until_its_case_resumes_it_while_others_go_on(#[case] pause: Pause, #[case] meanwhile: &[usize], #[case] settled: &[usize]) -> Result<(), Box<dyn Error>> {
    let (point, effects) = (Arc::clone(&pause.point), RefCell::new(Vec::new()));
    let mut first = pin!(effect(&point, &effects, 0, Duration::ZERO));
    let paused = pause.during(first.as_mut()).await?;
    assert_eq!((effect(&point, &effects, 1, Duration::ZERO).await, effects.borrow().as_slice()), (Ok(1), meanwhile), "{point}");
    paused.resume();
    assert_eq!((first.await, effects.borrow().as_slice()), (Ok(0), settled), "{point}");
    Ok(())
}

// --- [SWEEPS]

#[tokio::test(start_paused = true)]
async fn a_sweep_runs_the_whole_program_once_and_once_with_the_fault_at_each_call() -> Result<(), SweepError<Lost>> {
    let (outcomes, trials) = (RefCell::new(BTreeSet::new()), Cell::new(0));
    let sweeping = sweep(Fault::LostRequest, 2, async |point| {
        trials.update(|trials| trials + 1);
        let effects = RefCell::new(Vec::new());
        _ = program(point, &effects).await;
        outcomes.borrow_mut().insert(effects.into_inner());
        Ok(())
    });
    sweeping.await?;
    assert_eq!((trials.get(), outcomes.into_inner()), (4, BTreeSet::from([vec![1, 2], vec![0, 2], vec![0, 1], vec![0, 1, 2]])));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_interleaving_leads_two_programs_through_every_order_with_two_switches() -> Result<(), Box<dyn Error>> {
    let orders = RefCell::new(BTreeSet::new());
    let interleaving = interleave(async |point| {
        let effects = RefCell::new(Vec::new());
        let twice = async |point: &Failpoint, id| [effect(point, &effects, id, Duration::ZERO).await, effect(point, &effects, id, Duration::ZERO).await];
        assert_eq!(point.run(twice(&point.first, 0), twice(&point.second, 1)).await, ([Ok(0); 2], [Ok(1); 2]), "{point}");
        orders.borrow_mut().insert(effects.into_inner());
        Ok::<_, Lost>(())
    });
    interleaving.await?;
    assert_eq!(orders.into_inner(), BTreeSet::from([[0, 0, 1, 1], [0, 1, 0, 1], [0, 1, 1, 0], [1, 0, 0, 1], [1, 1, 0, 0]].map(Vec::from)));
    Ok(())
}

// --- [WIRE]

#[rstest]
#[case::lost_request(Fault::LostRequest, &["/0", "/read", "/2"], Some([true, true, false, true]))]
#[case::lost_reply(Fault::LostReply, &["/0", "/read", "/1", "/2"], Some([true, true, false, true]))]
#[case::unreachable(Fault::Unreachable, &["/0", "/read"], Some([true, true, false, false]))]
#[case::crash_before(Fault::CrashBefore, &["/0", "/read"], None)]
#[case::crash_after(Fault::CrashAfter, &["/0", "/read", "/1"], None)]
#[tokio::test]
async fn a_proxy_puts_the_fault_at_the_request_it_counts(#[case] fault: Fault, #[case] arrived: &[&str], #[case] answers: Option<[bool; 4]>) -> Result<(), Box<dyn Error>> {
    let (sender, requests) = channel();
    let (endpoint, _server) = served(Router::new().fallback(async move |uri: Uri| sender.send(uri.path().to_owned()).map_err(|_| StatusCode::GONE))).await?;
    let point = fault.at(1);
    let (address, _proxy) = http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &point, |method, _| *method == Method::POST).await?;
    let ask = async |method, path| is_answered(address, method, path).await;
    let program = async { Ok::<_, io::Error>([ask(Method::POST, "/0").await?, ask(Method::GET, "/read").await?, ask(Method::POST, "/1").await?, ask(Method::POST, "/2").await?]) };
    let answered = point.run(program).await.transpose()?;
    assert_eq!(answered, answers, "{point}");
    assert_eq!(requests.try_iter().collect::<Vec<_>>(), arrived, "{point}");
    Ok(())
}

#[rstest]
#[case::lost_reply(Fault::LostReply, Some(false))]
#[case::crash_after(Fault::CrashAfter, None)]
#[case::cancellation(Fault::Cancellation, None)]
#[tokio::test]
async fn a_request_whose_server_is_gone_still_meets_its_fault(#[case] fault: Fault, #[case] answer: Option<bool>) -> Result<(), Box<dyn Error>> {
    let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?;
    let point = fault.at(0);
    let (address, _proxy) = http_over_tcp(gone, &point, |_, _| true).await?;
    let answered = point.run(is_answered(address, Method::POST, "/0")).await.transpose()?;
    assert_eq!((point.is_reached(), answered), (true, answer), "{point}");
    Ok(())
}

#[tokio::test]
async fn silence_reaches_the_connections_that_are_open_and_no_later_one() -> Result<(), Box<dyn Error>> {
    const OPENING: u64 = (0x8 << 32) | 0x3_0000;
    const READY: &[u8] = b"Z\0\0\0\x05I";
    let database = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (point, upstream) = (Failpoint::off(), database.local_addr()?.to_string());
    let _answering = AbortOnDropHandle::new(tokio::spawn(async move {
        while let Ok((mut session, _)) = database.accept().await {
            tokio::spawn(async move { while session.read_u64().await.is_ok() && session.write_all(READY).await.is_ok() {} });
        }
    }));
    let (port, _proxy) = postgres(upstream, &point).await?;
    let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    let ask = async |session: &mut TcpStream| {
        session.write_u64(OPENING).await?;
        timeout(Duration::from_millis(500), session.read_exact(&mut [0; READY.len()])).await.ok().transpose()
    };
    let mut open = connect().await?;
    assert!(ask(&mut open).await?.is_some(), "an answer before the silence");
    point.silence();
    assert_eq!([ask(&mut open).await?.is_some(), ask(&mut connect().await?).await?.is_some()], [false, true], "answers to the open connection and to a new one");
    Ok(())
}

// --- [SCHEDULES]

#[property_test]
fn a_schedule_runs_each_program_to_its_end_and_answers_in_their_order(schedule: Schedule, #[strategy = 1_usize..5] count: usize) {
    let programs = (0..count).map(|id| {
        async move {
            for _ in id..count {
                yield_now().await;
            }
            id
        }
        .boxed_local()
    });
    prop_assert_eq!(block_on_paused(schedule.run(programs))?, (0..count).collect::<Vec<_>>());
}

#[test]
fn drawn_schedules_lead_two_programs_through_every_order_of_their_buffered_steps() -> Result<(), Box<dyn Error>> {
    let mut runner = TestRunner::deterministic();
    let drawn = iter::repeat_with(|| any::<Schedule>().new_tree(&mut runner).map(|tree| tree.current())).take(4_096);
    let schedules = drawn.collect::<Result<Vec<_>, _>>().map_err(|reason| reason.to_string())?;
    let orders = block_on_paused(async {
        let mut orders = BTreeSet::new();
        for schedule in &schedules {
            let order = RefCell::new(Vec::new());
            let program = |id| {
                let order = &order;
                async move {
                    order.borrow_mut().push(id);
                    stream::iter([yield_now()]).buffer_unordered(1).for_each(ready).await;
                    order.borrow_mut().push(id);
                }
                .boxed_local()
            };
            schedule.run([program(0), program(1)]).await;
            orders.insert(order.into_inner());
        }
        orders
    })?;
    assert_eq!(orders, BTreeSet::from([[0, 0, 1, 1], [0, 1, 0, 1], [0, 1, 1, 0], [1, 0, 0, 1], [1, 0, 1, 0], [1, 1, 0, 0]].map(Vec::from)));
    Ok(())
}
