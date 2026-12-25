use core::iter;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

use rstest::rstest;
use semver::Version;
use zirbana_machine::docker::{Change, GROUP, Installation, Membership, with_group};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bare_user(None, [false; 3], Membership::Absent, &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build(Some("39.7.1+distribution.7"), [true; 3], Membership::Effective, &[])]
#[case::stopped_supported(Some("39.7.1"), [false, true, false], Membership::Effective, &[Change::Start])]
#[case::running_with_an_old_login(Some("39.7.1"), [false, true, true], Membership::NextLogin, &[Change::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), [true; 3], Membership::Absent, &[])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), [true; 3], Membership::Effective, &[Change::Install, Change::Start])]
#[case::newer_daemon_without_a_cli(Some("40.0.0"), [false, false, true], Membership::Effective, &[Change::Install, Change::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] found: [bool; 3],
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let [reachable, cli, service_active] = found;
    let state = Installation { release: release.map(Version::parse).transpose()?, reachable, cli, service_active, membership };
    assert_eq!(state.changes(&Version::new(39, 7, 1)), want, "{state:?}");
    Ok(())
}

#[test]
fn a_command_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let path = "/usr/bin:/bin:/opt/trial tools:/opt/a'path";
    let words = [b"it's".as_slice(), b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${GROUP_COMMAND-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let rerun = with_group(GROUP, Some(OsStr::new(path)), invocation).map_err(io::Error::other)?;
    let handed = rerun.get_args().last().unwrap_or_default();
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = Command::new("/bin/sh").arg("-c").arg(handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([path.as_bytes(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
    assert_eq!((rerun.get_program(), printed.stdout), (OsStr::new("sg"), want), "`/bin/sh -c {handed:?}` under a login shell whose start set `PATH=/var/empty`");
    Ok(())
}
