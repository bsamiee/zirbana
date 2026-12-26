use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use core::{error::Error, net::SocketAddr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use rstest::rstest;
use tokio::time::{Instant, sleep};
use zirbana_faults::paused;
use zirbana_reverse_proxy::traefik::{Administration, Host, Proxy};
use zirbana_reverse_proxy::{RouteError, traefik::proxy::Drain};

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

    async fn write(&self, _: &str, _: Option<&[u8]>) -> Result<(), RouteError> { Ok(()) }

    async fn get(&self, _: &str) -> Result<Vec<u8>, RouteError> { Ok(b"{}".to_vec()) }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, RouteError> {
        let [first, others] = self.answers_after;
        sleep(if self.has_polled.swap(true, Ordering::Relaxed) { others } else { first }).await;
        Ok(self.connected.clone())
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::each_later_than_the_wait([Duration::from_secs(20); 2], Duration::from_secs(1))]
#[case::the_first_never([Duration::MAX, Duration::ZERO], Duration::from_mins(1))]
fn a_drain_names_the_open_connections_however_late_the_proxy_answers(#[case] answers_after: [Duration; 2], #[case] within: Duration) -> Result<(), Box<dyn Error>> {
    let connected = BTreeSet::from(["192.0.2.12:8080".parse::<SocketAddr>()?]);
    let host = ConnectionObserver { connected: connected.clone(), answers_after, has_polled: AtomicBool::new(false) };
    let proxy = Proxy { host, administration: Administration { port: NonZero::<u16>::MIN }, directory: "/routes".to_owned() };
    let (drained, took) = paused(async {
        let (loaded, started) = (proxy.loaded().await?, Instant::now());
        Ok::<_, RouteError>((proxy.drain(&connected, &loaded, within).await?, started.elapsed()))
    })??;
    assert_eq!(drained, Drain { routed: BTreeSet::new(), connected }, "reply delays {answers_after:?} within {within:?}");
    assert!(took < Duration::from_mins(2), "a lost answer costs no more than its own time, and this took {took:?}");
    Ok(())
}
