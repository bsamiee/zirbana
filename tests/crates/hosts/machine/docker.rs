use rstest::rstest;
use semver::Version;
use zirbana_machine::docker::{Change, Installation, Membership};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bare_user((None, [false; 3], Membership::Absent), &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build((Some("39.7.1+distribution.7"), [true; 3], Membership::Effective), &[])]
#[case::running_with_an_old_login((Some("39.7.1"), [false, true, true], Membership::NextLogin), &[Change::Reconnect])]
#[case::reachable_through_another_policy((Some("39.7.1"), [true; 3], Membership::Absent), &[])]
#[case::reachable_prerelease((Some("39.7.1-rc.1"), [true; 3], Membership::Effective), &[Change::Install, Change::Start])]
fn docker_takes_every_missing_step_and_no_other(#[case] found: (Option<&str>, [bool; 3], Membership), #[case] want: &[Change]) -> Result<(), semver::Error> {
    let (release, [reachable, cli, service_active], membership) = found;
    let state = Installation { release: release.map(Version::parse).transpose()?, reachable, cli, service_active, membership };
    assert_eq!(state.changes(&Version::new(39, 7, 1)), want, "{state:?}");
    Ok(())
}
