#[cfg(feature = "ssh")]
use core::error::Error;
use core::iter;
#[cfg(feature = "ssh")]
use std::collections::{BTreeMap, BTreeSet};
use std::{ffi::OsStr, io, os::unix::ffi::OsStrExt, process::Command};

use rstest::rstest;
use semver::Version;
#[cfg(feature = "ssh")]
use zirbana_machine::Machine;
use zirbana_machine::docker::Daemon::{Answering, Running, Stopped};
#[cfg(feature = "ssh")]
use zirbana_machine::docker::Registries;
use zirbana_machine::docker::{Change, Daemon, GROUP, Installation, Membership, with_group};
#[cfg(feature = "ssh")]
use zirbana_ssh_tests::with_host;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bare_user(None, false, Stopped, Membership::Absent, &[Change::Install, Change::Start, Change::AddToGroup, Change::Reconnect])]
#[case::distribution_build(Some("39.7.1+distribution.7"), true, Answering, Membership::Effective, &[])]
#[case::running_with_an_old_login(Some("39.7.1"), true, Running, Membership::NextLogin, &[Change::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), true, Answering, Membership::Absent, &[])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), true, Answering, Membership::Effective, &[Change::Update, Change::Start])]
#[case::daemon_without_its_client(Some("39.7.1"), false, Running, Membership::Effective, &[Change::Update, Change::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] cli: bool,
    #[case] daemon: Daemon,
    #[case] membership: Membership,
    #[case] want: &[Change],
) -> Result<(), semver::Error> {
    let state = Installation { release: release.map(Version::parse).transpose()?, cli, daemon, membership };
    assert_eq!(state.changes(&Version::new(39, 7, 1)), want, "{state:?}");
    Ok(())
}

#[cfg(feature = "ssh")]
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
        assert_eq!(Installation::observe(&Machine::from(client), GROUP).await?, Installation { release: Some(release), cli: true, daemon, membership });
        Ok(())
    })
    .await
}

#[cfg(feature = "ssh")]
#[rstest]
#[case::neither(r#"{"docker.io":{"Secure":true}}"#, "", &["registry.internal:5000"], &["images.acme.test"])]
#[case::http_alone(r#"{"docker.io":{"Secure":true},"registry.internal:5000":{"Secure":false}}"#, "", &[], &["images.acme.test"])]
#[case::certificate_of_a_former_authority(r#"{"registry.internal:5000":{"Secure":false}}"#, "/etc/docker/certs.d/images.acme.test/ca.crt\0file\0Zm9ybWVy\0", &[], &["images.acme.test"])]
#[case::certificate_alone(r#"{"registry.internal:5000":{"Secure":true}}"#, "/etc/docker/certs.d/images.acme.test/ca.crt\0file\0YXV0aG9yaXR5\0", &["registry.internal:5000"], &[])]
#[case::both(r#"{"registry.internal:5000":{"Secure":false}}"#, "/etc/docker/certs.d/images.acme.test/ca.crt\0file\0YXV0aG9yaXR5\0", &[], &[])]
#[tokio::test]
async fn a_docker_lacks_the_registries_it_would_reach_otherwise_than_stated(
    #[case] known: &'static str,
    #[case] certificates: &'static str,
    #[case] http: &[&str],
    #[case] authorities: &[&str],
) -> Result<(), Box<dyn Error>> {
    let reply = move |command: &str| (0, if command.contains("IndexConfigs") { known } else { certificates }.as_bytes().to_vec());
    let named = |hosts: &[&str]| hosts.iter().map(|host| (*host).to_owned()).collect::<BTreeSet<_>>();
    let trusted = |hosts: &[&str]| hosts.iter().map(|host| ((*host).to_owned(), "authority".to_owned())).collect::<BTreeMap<_, _>>();
    let stated = Registries { http: named(&["registry.internal:5000"]), authorities: trusted(&["images.acme.test"]) };
    with_host(reply, async |client| {
        assert_eq!(stated.missing(&Machine::from(client)).await?, Registries { http: named(http), authorities: trusted(authorities) });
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
    let handed = rerun.get_args().last().unwrap_or_default();
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = Command::new("/bin/sh").arg("-c").arg(handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([path.as_bytes(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
    assert_eq!((rerun.get_program(), printed.stdout), (OsStr::new("sg"), want), "`/bin/sh -c {handed:?}` under a login shell whose start set `PATH=/var/empty`");
    Ok(())
}
