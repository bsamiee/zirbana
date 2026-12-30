use core::error::Error;

use rstest::rstest;
use semver::Version;
use zirbana_machine::Machine;
use zirbana_machine::docker::Daemon::{Answering, Running, Stopped};
use zirbana_machine::docker::{Change, Daemon, GROUP, Installation, Membership};
use zirbana_ssh_tests::with_host;

// --- [TESTS] ---------------------------------------------------------------------------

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
    #[case] daemon: Daemon,
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let state = Installation { release: release.map(Version::parse).transpose()?, cli, daemon, group: GROUP.to_owned(), membership };
    assert_eq!(state.changes(&Version::new(39, 7, 1)), want, "{state:?}");
    Ok(())
}

#[rstest]
#[case::calendar_release(["1000", "trial docker", "trial docker", "Docker version 19.03.15, build 99e3ed8", "", "Docker version 19.03.15, build 99e3ed8", "active\nactive"], Version::new(19, 3, 15),
    Running, Membership::Effective)]
#[case::answering_daemon(["1000", "trial", "trial docker", "Docker version 29.10.2, build 57d3ebd", "v29.10.0~rc.1", "v29.10.0~rc.1", "active"],
    Version { pre: semver::Prerelease::new("rc.1")?, ..Version::new(29, 10, 0) }, Answering, Membership::NextLogin)]
#[case::root_behind_a_socket(["0", "root", "root", "Docker version 20.10.24+dfsg1, build 297e128", "", "Docker version 20.10.24+dfsg1, build 297e128", "inactive\nactive"],
    Version { build: semver::BuildMetadata::new("dfsg1")?, ..Version::new(20, 10, 24) }, Running, Membership::Effective)]
#[case::starting_daemon(["1000", "trial", "trial", "Docker version 29.10.2, build 57d3ebd", "", "Docker version 29.10.2, build 57d3ebd", "activating\nactive"], Version::new(29, 10, 2), Stopped,
    Membership::Absent)]
#[tokio::test]
async fn an_installation_is_read_from_every_form_docker_states_itself_in(
    #[case] facts: [&'static str; 7],
    #[case] release: Version,
    #[case] daemon: Daemon,
    #[case] membership: Membership,
) -> Result<(), Box<dyn Error>> {
    let reply = move |_: &str| (0, facts.map(|fact| [fact, "\0"].concat()).concat().into_bytes());
    with_host(reply, async |client| {
        assert_eq!(Installation::observe(&Machine::from(client), GROUP).await?, Installation { release: Some(release), cli: true, daemon, group: GROUP.to_owned(), membership });
        Ok(())
    })
    .await
}
