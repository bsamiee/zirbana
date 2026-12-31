use core::time::Duration;
use std::io;

use jiff::Timestamp;
use proptest::{prop_assert, prop_assert_eq, property_test};
use tokio::time::Instant;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::{Clocks, Reconnection};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: Duration = Duration::from_hours(1);
const REQUEST: Duration = Duration::from_secs(30);

fn unreachable() -> JobsError { sqlx::Error::from(io::Error::from(io::ErrorKind::ConnectionRefused)).into() }

fn start() -> Clocks { Clocks { monotonic: Instant::now(), wall: Timestamp::UNIX_EPOCH } }

fn after(Clocks { monotonic, wall }: Clocks, passed: Duration) -> Clocks { Clocks { monotonic: monotonic + passed, wall: wall + passed } }

fn attempts(seed: u64, error: &JobsError) -> impl Iterator<Item = Duration> {
    let begin = start();
    (0..).scan((Reconnection::new(seed), Duration::ZERO), move |(reconnection, at), _| {
        let now = after(begin, *at);
        *reconnection = reconnection.interrupted(error, now);
        *at += reconnection.remaining(now).unwrap_or_default();
        Some(*at)
    })
}

fn interrupted(seed: u64, now: Clocks) -> Reconnection { (0..11).fold(Reconnection::new(seed), |reconnection, _| reconnection.interrupted(&unreachable(), now)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_destination_is_reached_within_half_a_minute_of_the_end_of_an_outage(seed: u64, #[strategy = 1_u64..7_200] outage: u64) {
    let returned = Duration::from_secs(outage);
    let reached = attempts(seed, &unreachable()).find(|&at| at >= returned).unwrap_or(Duration::MAX);
    prop_assert!(reached <= returned + REQUEST, "reached {:?} after an outage of {:?}", reached, returned);
}

#[property_test]
fn a_refused_login_is_tried_ever_less_often_and_at_least_each_hour(seed: u64) {
    let refused = sqlx::Error::Configuration("no such role".into()).into();
    let tried = attempts(seed, &refused).take(30).collect::<Vec<_>>();
    let longest = tried.array_windows().map(|[earlier, later]| later.saturating_sub(*earlier)).max().unwrap_or_default();
    prop_assert!((HOUR / 2..=HOUR).contains(&longest), "{:?}", longest);
}

#[property_test]
fn a_suspended_machine_tries_again_as_soon_as_it_wakes(seed: u64) {
    let now = start();
    let waiting = interrupted(seed, now);
    let woken = Clocks { wall: after(now, HOUR).wall, ..now };
    prop_assert_eq!((waiting.remaining(now).is_some(), waiting.remaining(woken)), (true, None));
}

#[property_test]
fn only_a_connection_that_held_starts_the_waits_over(seed: u64) {
    let now = start();
    let reconnection = interrupted(seed, now);
    let [held, dropped] = [REQUEST + Duration::from_secs(1), Duration::ZERO].map(|lasted| {
        let ended = after(now, lasted);
        reconnection.connected(now).interrupted(&unreachable(), ended).remaining(ended).unwrap_or_default()
    });
    prop_assert!(held < Duration::from_secs(2) && dropped >= REQUEST / 2, "{:?} after a connection that held, {:?} after one that dropped at once", held, dropped);
}
