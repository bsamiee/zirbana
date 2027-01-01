use core::cell::{Cell, RefCell};
use core::{pin::pin, time::Duration};
use std::io;

use futures::future::{Either, select};
use jiff::Timestamp;
use tokio::time::{Instant, sleep};
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::Reconnection;

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: Duration = Duration::from_hours(1);
const REQUEST: Duration = Duration::from_secs(30);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn waits(reconnection: Reconnection, lasting: Duration, failure: fn() -> JobsError) -> Vec<Duration> {
    let attempts = RefCell::new(Vec::new());
    let connect = async || {
        attempts.borrow_mut().push(Instant::now());
        sleep(lasting).await;
        if attempts.borrow().len() < 30 { Err(failure()) } else { Ok(()) }
    };
    reconnection.run(connect, drop).await;
    attempts.into_inner().array_windows().map(|[earlier, later]| later.duration_since(*earlier + lasting)).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn unreachable() -> JobsError { sqlx::Error::from(io::Error::from(io::ErrorKind::ConnectionRefused)).into() }
fn refused() -> JobsError { sqlx::Error::Configuration("no such role".into()).into() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_destination_is_tried_at_least_every_half_minute_of_an_outage() {
    let waits = waits(Reconnection { .. }, Duration::ZERO, unreachable).await;
    assert!(waits.iter().all(|wait| *wait <= REQUEST) && waits.last() >= Some(&(REQUEST / 2)), "{waits:?}");
}

#[tokio::test(start_paused = true)]
async fn a_refused_login_is_tried_ever_less_often_up_to_a_limit_of_the_caller() {
    for (reconnection, limit) in [(Reconnection { .. }, HOUR), (Reconnection { refusal_limit: REQUEST, .. }, REQUEST)] {
        let longest = waits(reconnection, Duration::ZERO, refused).await.into_iter().max().unwrap_or_default();
        assert!((limit / 2..=limit).contains(&longest), "{longest:?} with a limit of {limit:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_suspended_machine_tries_again_as_it_wakes() {
    thread_local!(static WALL: Cell<Timestamp> = const { Cell::new(Timestamp::UNIX_EPOCH) });
    let last = Cell::new(Instant::now());
    let connect = async || {
        last.set(Instant::now());
        Err::<!, _>(refused())
    };
    let waking = async {
        sleep(HOUR * 5).await;
        let suspended = (last.get(), Instant::now());
        WALL.set(WALL.get() + HOUR);
        sleep(Duration::from_secs(11)).await;
        suspended
    };
    let trying = Reconnection { wall_clock: || WALL.get(), .. }.run(connect, drop);
    let Either::Right(((before, woken), _)) = select(pin!(trying), pin!(waking)).await;
    assert!(last.get() >= woken, "tried {:?} before it was suspended, and not again {:?} after it woke", woken - before, woken.elapsed());
}

#[tokio::test(start_paused = true)]
async fn only_a_connection_that_held_starts_the_waits_over() {
    let waits = waits(Reconnection { .. }, REQUEST + Duration::from_secs(1), unreachable).await;
    assert!(waits.iter().all(|wait| *wait < Duration::from_secs(3)), "{waits:?}");
}
