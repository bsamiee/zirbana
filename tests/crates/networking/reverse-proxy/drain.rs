use core::assert_matches;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use core::{error::Error, net::SocketAddr};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use http::StatusCode;
use rstest::rstest;
use tokio::time::{Instant, sleep};
use zirbana_faults::paused;
use zirbana_reverse_proxy::traefik::{Administration, Drain, HealthRequest, Host, Proxy, RouteError};

// --- [FIXTURES] ------------------------------------------------------------------------

struct ConnectionObserver {
    connected: BTreeSet<SocketAddr>,
    answers_after: [Duration; 2],
    has_polled: AtomicBool,
}

#[async_trait]
impl Host for ConnectionObserver {
    type Error = RouteError;

    async fn read(&self, _: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(None) }

    async fn write(&self, _: &BTreeMap<String, Option<Vec<u8>>>) -> Result<(), RouteError> { Ok(()) }

    async fn get(&self, _: &str) -> Result<Vec<u8>, RouteError> { Ok(b"{}".to_vec()) }

    async fn check(&self, _: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> { Ok(Vec::new()) }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, RouteError> {
        let [first, others] = self.answers_after;
        sleep(if self.has_polled.swap(true, Ordering::Relaxed) { others } else { first }).await;
        Ok(self.connected.clone())
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::each_later_than_the_wait([Duration::from_secs(4); 2], Duration::from_secs(1), true)]
#[case::the_first_never([Duration::MAX, Duration::ZERO], Duration::from_mins(1), true)]
#[case::none_at_all([Duration::MAX; 2], Duration::from_secs(10), false)]
fn a_drain_ends_with_its_time_however_late_the_proxy_answers(#[case] answers_after: [Duration; 2], #[case] within: Duration, #[case] is_answered: bool) -> Result<(), Box<dyn Error>> {
    const LAST_REQUEST: Duration = Duration::from_secs(5);
    let connected = BTreeSet::from(["192.0.2.12:8080".parse::<SocketAddr>()?]);
    let host = ConnectionObserver { connected: connected.clone(), answers_after, has_polled: AtomicBool::new(false) };
    let proxy = Proxy { host, administration: Administration { .. }, directory: "/routes".to_owned() };
    let (drained, took) = paused(async {
        let started = Instant::now();
        (proxy.drain(&connected.iter().map(|backend| (*backend, within)).collect()).await, started.elapsed())
    })?;
    match (is_answered, drained) {
        (true, drained) => assert_eq!(drained?, Drain { connected, ..Drain::default() }, "reply delays {answers_after:?} within {within:?}"),
        (false, unanswered) => assert_matches!(unanswered, Err(RouteError::Unanswered { .. }), "reply delays {answers_after:?} within {within:?}"),
    }
    assert!(took <= within + LAST_REQUEST, "one last request may outlast {within:?}, and this took {took:?}");
    Ok(())
}
