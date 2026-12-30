use core::iter::successors;
use core::time::Duration;
use std::io;

use jiff::Timestamp;
use proptest::{prop_assert, prop_assert_eq, property_test};
use tokio::time::Instant;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::{Clocks, Reconnection, Wait};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: Duration = Duration::from_hours(1);
const REQUEST: Duration = Duration::from_secs(30);

fn unreachable() -> JobsError { sqlx::Error::from(io::Error::from(io::ErrorKind::ConnectionRefused)).into() }

fn refused() -> JobsError { sqlx::Error::Configuration("no such role".into()).into() }

fn start() -> Clocks { Clocks { monotonic: Instant::now(), wall: Timestamp::UNIX_EPOCH } }

fn after(Clocks { monotonic, wall }: Clocks, passed: Duration) -> Clocks { Clocks { monotonic: monotonic + passed, wall: wall.checked_add(passed).unwrap_or(Timestamp::MAX) } }

fn attempts(first: Reconnection, error: &JobsError) -> impl Iterator<Item = Duration> {
    let begin = start();
    let failed = move |reconnection: Reconnection, at: Duration| {
        let now = after(begin, at);
        let (next, wait) = reconnection.interrupted(error, now);
        (next, at + wait.remaining(now).unwrap_or_default())
    };
    successors(Some(failed(first, Duration::ZERO)), move |&(reconnection, at)| Some(failed(reconnection, at))).map(|(_, at)| at)
}

fn attempts_of(seed: u64, now: Clocks) -> (Reconnection, Wait) {
    let first = Reconnection::new(seed).interrupted(&unreachable(), now);
    (0..10).fold(first, |(reconnection, _), _| reconnection.interrupted(&unreachable(), now))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_destination_is_reached_within_half_a_minute_of_the_end_of_an_outage(seed: u64, #[strategy = 1_u64..7_200] outage: u64) {
    let returned = Duration::from_secs(outage);
    let reached = attempts(Reconnection::new(seed), &unreachable()).find(|&at| at >= returned).unwrap_or(Duration::MAX);
    prop_assert!(reached <= returned + REQUEST, "reached {:?} after an outage of {:?}", reached, returned);
}

#[property_test]
fn a_refused_login_is_tried_ever_less_often_and_at_least_each_hour(seed: u64) {
    let tried = attempts(Reconnection::new(seed), &refused()).take(30).collect::<Vec<_>>();
    let longest = tried.array_windows().map(|[earlier, later]| later.saturating_sub(*earlier)).max().unwrap_or_default();
    prop_assert!((HOUR / 2..=HOUR).contains(&longest), "{:?}", longest);
}

#[property_test]
fn a_suspended_machine_tries_again_as_soon_as_it_wakes(seed: u64) {
    let now = start();
    let (_, wait) = attempts_of(seed, now);
    let woken = Clocks { wall: after(now, HOUR).wall, ..now };
    prop_assert_eq!((wait.remaining(now).is_some(), wait.remaining(woken)), (true, None));
}

#[property_test]
fn only_a_connection_that_held_starts_the_waits_over(seed: u64) {
    let now = start();
    let (reconnection, _) = attempts_of(seed, now);
    let [held, dropped] = [REQUEST + Duration::from_secs(1), Duration::ZERO].map(|lasted| {
        let ended = after(now, lasted);
        reconnection.connected(now).interrupted(&unreachable(), ended).1.remaining(ended).unwrap_or_default()
    });
    prop_assert!(held < Duration::from_secs(2) && dropped >= REQUEST / 2, "{:?} after a connection that held, {:?} after one that dropped at once", held, dropped);
}
