use rstest::rstest;
use semver::Version;
use zirbana_docker::installation::DaemonState::{Answering, Running, Stopped};
use zirbana_docker::installation::{Change, DaemonState, Installation, Membership, supports};
use zirbana_machine::facts::Distribution;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::debian("debian", &[], Some("trixie"), true)]
#[case::debian_before_its_release("debian", &[], None, false)]
#[case::a_derivative_of_ubuntu("linuxmint", &["ubuntu", "debian"], Some("noble"), true)]
#[case::rhel("rhel", &["fedora"], None, true)]
#[case::oracle_linux("ol", &["fedora"], None, true)]
#[case::amazon_linux("amzn", &["fedora"], None, false)]
#[case::arch("arch", &[], None, false)]
fn docker_publishes_packages_for(#[case] id: &str, #[case] like: &[&str], #[case] codename: Option<&str>, #[case] want: bool) {
    let like = like.iter().copied().map(str::to_owned).collect();
    let distribution = Distribution { id: id.to_owned(), like, version: None, codename: codename.map(str::to_owned), name: id.to_owned() };
    assert_eq!(supports(&distribution), want);
}

#[rstest]
#[case::bare_user(None, false, Stopped, Membership::Absent, &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build(Some("39.7.1+distribution.7"), true, Answering, Membership::Effective, &[])]
#[case::running_with_an_old_login(Some("39.7.1"), true, Running, Membership::NextLogin, &[Change::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), true, Answering, Membership::Absent, &[])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), true, Answering, Membership::Effective, &[Change::Update, Change::Start])]
#[case::daemon_without_its_client(Some("39.7.1+dfsg1"), false, Running, Membership::Absent, &[Change::AddClient, Change::AddToGroup, Change::Reconnect])]
#[case::stopped_daemon_without_its_client(Some("39.7.1+dfsg1"), false, Stopped, Membership::Effective, &[Change::AddClient, Change::Start])]
#[case::old_daemon_without_its_client(Some("20.10.24+dfsg1"), false, Running, Membership::Effective, &[Change::Update, Change::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] cli: bool,
    #[case] daemon: DaemonState,
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let state = Installation { release: release.map(Version::parse).transpose()?, cli, daemon, membership };
    assert_eq!(state.changes(&Version::new(39, 7, 1)), want, "{state:?}");
    Ok(())
}
