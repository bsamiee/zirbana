use core::error::Error;
use std::env;
use std::path::Path;

use rstest::rstest;
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::engine::Engine;

// --- [VALUES] --------------------------------------------------------------------------

const DAEMON: &str = "5f3c1a52-8d0e-4b7a-9c55-2f6f0c1f7f0a";

const HOME: &str = "/home/ops";

const SOCKET: &str = "/run/docker.sock";

const VERSION: &str = "1.5.0";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_same(HOME, SOCKET, DAEMON, VERSION, true)]
#[case::from_another_home("/home/ada", SOCKET, DAEMON, VERSION, false)]
#[case::through_another_socket_of_the_same_docker(HOME, "/run/user/1000/docker.sock", DAEMON, VERSION, false)]
#[case::at_another_docker(HOME, SOCKET, "0f7a1c55-2f6f-4b7a-8d0e-1a525f3c0c1f", VERSION, false)]
#[case::of_another_version(HOME, SOCKET, DAEMON, "1.4.2", false)]
fn commands_share_a_session_process_exactly_when_they_share_what_it_removes(
    #[case] home: &str,
    #[case] socket: &str,
    #[case] daemon: &str,
    #[case] version: &str,
    #[case] is_shared: bool,
) -> Result<(), Box<dyn Error>> {
    let read = |version: &str| {
        let mut engine = Engine::read(env::current_exe()?)?;
        engine.version = version.to_owned();
        Ok::<_, Box<dyn Error>>(engine)
    };
    let engines = [read(VERSION)?, read(version)?];
    let [first, second] = &engines;
    let first = SessionProcess::new(Path::new(HOME), first, Path::new(SOCKET), DAEMON.to_owned())?;
    let second = SessionProcess::new(Path::new(home), second, Path::new(socket), daemon.to_owned())?;
    let shares = [first.endpoint() == second.endpoint(), first.owner("shop") == second.owner("shop")];
    assert_eq!(shares, [is_shared; 2], "the endpoint both connect to, and the owner of what their sessions make");
    Ok(())
}
