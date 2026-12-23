use rstest::rstest;
use semver::Version;
use zirbana_machine::docker::{Change, Installation, Membership};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINIMUM: Version = Version::new(39, 7, 1);

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bare_user(None, false, false, false, Membership::Absent, &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build(Some("39.7.1+distribution.7"), true, true, true, Membership::Effective, &[])]
#[case::stopped_supported(Some("39.7.1"), false, true, false, Membership::Effective, &[Change::Start])]
#[case::running_with_an_old_login(Some("39.7.1"), false, true, true, Membership::NextLogin, &[Change::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), true, true, true, Membership::Absent, &[])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), true, true, true, Membership::Effective, &[Change::Install, Change::Start])]
#[case::newer_daemon_without_a_cli(Some("40.0.0"), false, false, true, Membership::Effective, &[Change::Install, Change::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] reachable: bool,
    #[case] cli: bool,
    #[case] service_active: bool,
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let state = Installation { release: release.map(Version::parse).transpose()?, reachable, cli, service_active, membership };
    assert_eq!(state.changes(&MINIMUM), want, "{state:?}");
    Ok(())
}
