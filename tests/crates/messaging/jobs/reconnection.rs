use core::cell::{Cell, RefCell};
use core::{ops::RangeInclusive, pin::pin, time::Duration};
use std::io;

use futures::future::{Either, select};
use jiff::Timestamp;
use rstest::rstest;
use tokio::time::{Instant, sleep};
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::Reconnection;

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: Duration = Duration::from_hours(1);
const REQUEST: Duration = Duration::from_secs(30);

// --- [FIXTURES] ------------------------------------------------------------------------

fn unreachable() -> JobsError { sqlx::Error::from(io::Error::from(io::ErrorKind::ConnectionRefused)).into() }
fn refused() -> JobsError { sqlx::Error::Configuration("no such role".into()).into() }
fn up_to(limit: Duration) -> RangeInclusive<Duration> { limit / 2..=limit }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::at_least_every_half_minute_of_an_outage(Reconnection { .. }, Duration::ZERO, unreachable, up_to(REQUEST))]
#[case::ever_less_often_where_its_login_is_refused(Reconnection { .. }, Duration::ZERO, refused, up_to(HOUR))]
#[case::as_often_as_its_caller_wants_where_its_login_is_refused(Reconnection { refusal_limit: REQUEST, .. }, Duration::ZERO, refused, up_to(REQUEST))]
#[case::soon_after_each_connection_that_held(Reconnection { .. }, REQUEST + Duration::from_secs(1), unreachable, Duration::ZERO..=Duration::from_secs(3))]
#[tokio::test(start_paused = true)]
async fn a_destination_is_tried(#[case] reconnection: Reconnection, #[case] lasting: Duration, #[case] failure: fn() -> JobsError, #[case] longest: RangeInclusive<Duration>) {
    let attempts = RefCell::new(Vec::new());
    let connect = async || {
        attempts.borrow_mut().push(Instant::now());
        sleep(lasting).await;
        if attempts.borrow().len() < 30 { Err(failure()) } else { Ok(()) }
    };
    reconnection.run(connect, drop).await;
    let waits = attempts.into_inner().array_windows().map(|[earlier, later]| later.duration_since(*earlier + lasting)).collect::<Vec<_>>();
    assert!(waits.iter().max().is_some_and(|wait| longest.contains(wait)), "{waits:?}");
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
