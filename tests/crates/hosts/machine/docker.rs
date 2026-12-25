use core::error::Error;
use core::iter;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

use rstest::rstest;
use semver::Version;
use zirbana_machine::Machine;
use zirbana_machine::docker::{Change, Daemon, GROUP, Installation, Membership, with_group};
use zirbana_ssh_tests::with_host;

// --- [FIXTURES] ------------------------------------------------------------------------

const MINIMUM: Version = Version::new(39, 7, 1);

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bare_user(None, false, Daemon::Stopped, Membership::Absent, &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build(Some("39.7.1+distribution.7"), true, Daemon::Answering, Membership::Effective, &[])]
#[case::stopped_supported(Some("39.7.1"), true, Daemon::Stopped, Membership::Effective, &[Change::Start])]
#[case::running_with_an_old_login(Some("39.7.1"), true, Daemon::Running, Membership::NextLogin, &[Change::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), true, Daemon::Answering, Membership::Absent, &[])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), true, Daemon::Answering, Membership::Effective, &[Change::Install, Change::Start])]
#[case::newer_daemon_without_a_cli(Some("40.0.0"), false, Daemon::Running, Membership::Effective, &[Change::Install, Change::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] cli: bool,
    #[case] daemon: Daemon,
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let state = Installation { release: release.map(Version::parse).transpose()?, cli, daemon, membership };
    assert_eq!(state.changes(&MINIMUM), want, "{state:?}");
    Ok(())
}

#[rstest]
#[case::calendar_release(["1000", "trial docker", "trial docker", "Docker version 19.03.15, build 99e3ed8", "", "Docker version 19.03.15, build 99e3ed8", "active\nactive"], Version::new(19, 3, 15), Daemon::Running, Membership::Effective)]
#[case::answering_daemon(["1000", "trial", "trial docker", "Docker version 29.10.2, build 57d3ebd", "v29.10.0~rc.1", "v29.10.0~rc.1", "active"], Version { pre: semver::Prerelease::new("rc.1")?, ..Version::new(29, 10, 0) }, Daemon::Answering, Membership::NextLogin)]
#[case::root_behind_a_socket(["0", "root", "root", "Docker version 20.10.24+dfsg1, build 297e128", "", "Docker version 20.10.24+dfsg1, build 297e128", "inactive\nactive"], Version { build: semver::BuildMetadata::new("dfsg1")?, ..Version::new(20, 10, 24) }, Daemon::Running, Membership::Effective)]
#[case::starting_daemon(["1000", "trial", "trial", "Docker version 29.10.2, build 57d3ebd", "", "Docker version 29.10.2, build 57d3ebd", "activating\nactive"], Version::new(29, 10, 2), Daemon::Stopped, Membership::Absent)]
#[tokio::test]
async fn an_installation_is_read_from_every_form_docker_states_itself_in(
    #[case] facts: [&'static str; 7],
    #[case] release: Version,
    #[case] daemon: Daemon,
    #[case] membership: Membership,
) -> Result<(), Box<dyn Error>> {
    let reply = move |_: &str| (0, facts.map(|fact| [fact, "\0"].concat()).concat().into_bytes());
    with_host(reply, async |client| {
        assert_eq!(Installation::observe(&Machine::from(client), GROUP).await?, Installation { release: Some(release), cli: true, daemon, membership });
        Ok(())
    })
    .await
}

#[test]
fn a_command_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let path = "/usr/bin:/bin:/opt/trial tools:/opt/a'path";
    let words = [b"it's".as_slice(), b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${GROUP_COMMAND-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let rerun = with_group(GROUP, Some(OsStr::new(path)), invocation).map_err(io::Error::other)?;
    let arguments = rerun.get_args().map(OsStr::to_owned).collect::<Vec<_>>();
    let [group, flag, handed] = <[OsString; 3]>::try_from(arguments).map_err(|arguments| io::Error::other(format!("`sg` takes {} words", arguments.len())))?;
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = Command::new("/bin/sh").arg("-c").arg(&handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([path.as_bytes(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
    assert_eq!(
        ((rerun.get_program(), group.as_os_str(), flag.as_os_str()), printed.status.code(), printed.stdout),
        ((OsStr::new("sg"), OsStr::new("docker"), OsStr::new("-c")), Some(0), want),
        "`/bin/sh -c {handed:?}` under a login shell whose start set `PATH=/var/empty`"
    );
    Ok(())
}
