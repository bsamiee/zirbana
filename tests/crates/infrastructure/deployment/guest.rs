use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::io;
use std::path::Path;

use rstest::rstest;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::time::timeout;
use zirbana::local::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::docker::LocalEngine;
use zirbana_deployment::development::docker::guest::largest;
use zirbana_deployment::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use zirbana_lima::configuration::Allocation;
use zirbana_lima::{Lima, LimaError};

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
    assert_matches!(answered, Ok(Err(DeploymentError::Foreign(_))));
    Ok(())
}

#[tokio::test]
async fn a_home_too_deep_for_a_socket_is_refused_where_the_guest_is_read() -> Result<(), LimaError> {
    let read = async |home: &Path| {
        let home = EngineHome::User(home);
        let lima = Lima::new(home.path(Location::Limactl), home.path(Location::Lima), OsStr::new(""))?;
        lima.instance(LIMA_INSTANCE, Duration::ZERO).await
    };
    let short = Path::new("/Users").join("é".repeat(24));
    let long = short.join("é".repeat(24));
    assert_eq!(read(&short).await?, None, "{}", short.display());
    assert_matches!(read(&long).await, Err(LimaError::SocketPath { instance, .. }) if instance == LIMA_INSTANCE, "{}", long.display());
    Ok(())
}
