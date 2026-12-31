use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use rstest::rstest;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::time::timeout;
use zirbana::local::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::development::docker::guest::largest;
use zirbana_deployment::host::docker::LocalEngine;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_docker::DockerError;
use zirbana_lima::Allocation;

// --- [FIXTURES] ------------------------------------------------------------------------

fn request(cpus: u16, gibibytes: u64) -> Docker { Docker { cpus: NonZero::new(cpus), memory: NonZero::new(gibibytes << 30).map(Size), .. } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SIZES]

#[rstest]
#[case::nobody_asks(&[], (4, 4))]
#[case::one_checkout_gets_less_than_the_default(&[request(1, 2)], (1, 2))]
#[case::each_size_comes_from_whoever_asks_for_most(&[request(2, 12), request(8, 3), request(6, 6)], (8, 12))]
#[case::a_checkout_without_a_size_keeps_the_default_beside_smaller_ones(&[request(2, 2), request(0, 0), request(3, 3)], (4, 4))]
#[case::more_than_the_default_serves_a_checkout_without_a_size(&[request(2, 12), request(0, 0)], (4, 12))]
fn the_guest_holds_the_most_any_checkout_asks_for_whichever_ran_last(#[case] requests: &[Docker], #[case] (cpus, gibibytes): (u16, u64)) {
    let default = Allocation { cpus: const { NonZero::new(4).unwrap() }, memory: const { NonZero::new(4 << 30).unwrap() } };
    let sizes = [largest(requests, default), largest(requests.iter().rev(), default)].map(|size| (size.cpus.get(), size.memory.get()));
    assert_eq!(sizes, [(cpus, gibibytes << 30); 2], "{requests:?}");
}

// --- [SOCKETS]

#[tokio::test(start_paused = true)]
async fn a_docker_that_accepts_and_never_answers_is_given_up() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let _silent = UnixListener::bind(&socket)?;
    let answered = timeout(Duration::from_mins(1), LocalEngine::at(EngineHome::User(home.path()), socket).connect()).await;
    assert_matches!(answered, Ok(Err(silence)) if silence.only::<DockerError>().is_some());
    Ok(())
}
