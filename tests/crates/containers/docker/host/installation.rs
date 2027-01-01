use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use rstest::rstest;
use zirbana_docker::installation::{DaemonState, Installation, Membership, RELEASE, is_partly_removed, remove};
use zirbana_docker::registries::Configuration;
use zirbana_machine::commands::shell;
use zirbana_machine::files::{Content, Node};
use zirbana_machine::{Machine, MachineError, Privilege};
use zirbana_registry::Connection;
use zirbana_ssh_tests::Container;

use super::Outcome;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn start() -> Outcome<(Container, Machine)> {
    let (container, client) = Container::start().await?;
    Ok((container, client.into()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INSTALLATION]

#[rstest]
#[case::by_apt("ubuntu_22_04", None)]
#[case::by_dnf("almalinux_9", None)]
#[case::in_place_of_the_one_it_had("debian_12", Some("docker.io"))]
#[tokio::test]
async fn a_host_gets_docker_with_a_receipt_only_where_it_had_none_and_loses_it_without_its_data(#[case] system: &str, #[case] former: Option<&str>) -> Outcome<()> {
    let within = Duration::from_mins(5);
    let (_container, client) = Container::on(system).await?;
    let (machine, [receipt, volumes]) = (Machine::from(client), ["/var/lib/engine/docker", "/var/lib/docker/volumes"].map(Path::new));
    machine.ensure_program("curl", "curl", within).await?;
    machine.root().exec(shell("mkdir /var/lib/docker /var/lib/containerd && mount -t tmpfs tmpfs /var/lib/docker && mount -t tmpfs tmpfs /var/lib/containerd")).await?;
    machine.ensure_packages(former.as_slice(), within).await?;
    let machine = Installation::observe(&machine).await?.prepare(machine, &RELEASE, receipt, within).await?;
    let prepared = Installation { release: Some(RELEASE), cli: true, daemon: DaemonState::Answering, membership: Membership::Effective };
    assert_eq!(Installation::observe(&machine).await?, prepared);
    let is_receipted = !machine.root().observe::<()>([receipt]).await?.is_empty();
    assert_eq!(is_receipted, former.is_none(), "a receipt lets the engine remove a Docker, so one that was there before gets none");
    remove(&machine, receipt, within).await?;
    let left = machine.root().observe::<()>([receipt, volumes]).await?;
    assert_eq!((Installation::observe(&machine).await?.release, left), (None, [(volumes.to_owned(), Node::Folder)].into()));
    Ok(())
}

#[tokio::test]
async fn docker_is_read_from_the_programs_units_and_groups_of_its_host() -> Outcome<()> {
    const CLIENT_OF_ANOTHER_HOST: &str = r#"#!/bin/sh
        case "$*" in
            --version) echo 'Docker version 29.10.2, build 57d3ebd';;
            *unix:///var/run/docker.sock*) exit 1;;
            *) echo 29.10.2;;
        esac"#;
    const SERVICE: &str = "[Service]\nExecStartPre=/bin/sh -c 'until test -e /run/ready; do sleep 0.1; done'\nExecStart=/bin/sleep infinity\n";
    const STARTING: &str = r#"systemctl start --no-block docker.service; until test "$(systemctl is-active docker.service)" = activating; do sleep 0.1; done"#;
    const STARTED: &str = "touch /run/ready; systemctl start docker.service; usermod --append --groups docker trial";
    let (_container, machine) = start().await?;
    let units = [("docker.service", SERVICE), ("docker.socket", "[Socket]\nListenStream=/run/docker.sock\n")];
    machine.root().place(units.map(|(name, unit)| (Path::new("/etc/systemd/system").join(name), Content::file(unit, 0o644)))).await?;
    machine.root().place([("/usr/local/bin/docker", Content::file(CLIENT_OF_ANOTHER_HOST, 0o755))]).await?;
    machine.root().exec(shell("groupadd docker && systemctl daemon-reload")).await?;
    let installed = |release: &str, daemon, membership| Ok::<_, semver::Error>(Installation { release: Some(release.parse()?), cli: true, daemon, membership });
    for (printed, release) in [("v29.10.0~rc.1, build 57d3ebd", "29.10.0-rc.1"), ("20.10.24+dfsg1, build 297e128", "20.10.24+dfsg1"), ("19.03.15, build 99e3ed8", "19.3.15")] {
        let program = Content::file(format!("#!/bin/sh\necho 'Docker version {printed}'\n"), 0o755);
        machine.root().place([("/usr/local/bin/dockerd", program)]).await?;
        assert_eq!(Installation::observe(&machine).await?, installed(release, DaemonState::Stopped, Membership::Absent)?, "a server that `DOCKER_HOST` names is not the Docker of this host");
    }
    let steps =
        [("systemctl start docker.socket", DaemonState::Running, Membership::Absent), (STARTING, DaemonState::Stopped, Membership::Absent), (STARTED, DaemonState::Running, Membership::NextLogin)];
    for (step, daemon, membership) in steps {
        machine.root().exec(shell(step)).await?;
        assert_eq!(Installation::observe(&machine).await?, installed("19.3.15", daemon, membership)?, "after `{step}`");
    }
    assert_eq!(Installation::observe(&machine.reconnect().await?).await?.membership, Membership::Effective);
    Ok(())
}

#[tokio::test]
async fn docker_is_refused_on_a_system_without_its_packages_before_anything_changes() -> Outcome<()> {
    const AMAZON: &str = "ID=\"amzn\"\nID_LIKE=\"fedora\"\nVERSION_ID=\"2023\"\nPRETTY_NAME=\"Amazon Linux 2023\"\n";
    let (_container, machine) = start().await?;
    let [receipt, source] = ["/var/lib/engine/docker", "/etc/yum.repos.d/docker.repo"].map(Path::new);
    machine.root().place([("/etc/os-release", Content::file(AMAZON, 0o644))]).await?;
    let prepared = Installation::observe(&machine).await?.prepare(machine.clone(), &RELEASE, receipt, Duration::from_mins(1)).await;
    assert_matches!(prepared, Err(MachineError::Failed { source: Some(reason), .. }) if reason.to_string().contains("Amazon Linux 2023"));
    assert_eq!(machine.root().observe::<()>([receipt, source]).await?, BTreeMap::new());
    Ok(())
}

#[tokio::test]
async fn an_installed_docker_goes_with_its_repository_and_receipt_and_leaves_what_it_stored() -> Outcome<()> {
    const INSTALLED: &str = r#"
        set -e
        for package in docker-ce docker-ce-cli containerd.io; do
            mkdir -p "/srv/$package/DEBIAN"
            test "$package" != docker-ce || printf '#!/bin/sh\ntest -e /srv/cut || { touch /srv/cut; kill -KILL $PPID; sleep 1; }\n' > "/srv/$package/DEBIAN/postrm"
            test "$package" != docker-ce || chmod 755 "/srv/$package/DEBIAN/postrm"
            printf 'Package: %s\nVersion: 1\nArchitecture: all\nMaintainer: trial\nDescription: trial\n' "$package" > "/srv/$package/DEBIAN/control"
            dpkg-deb --build "/srv/$package" "/srv/$package.deb"
            dpkg --install "/srv/$package.deb"
        done
        mkdir -p /etc/apt/sources.list.d /var/lib/docker/volumes /var/lib/engine
        touch /etc/apt/sources.list.d/docker.sources "$1""#;
    let (_container, machine) = start().await?;
    let receipt = Path::new("/var/lib/engine/docker");
    machine.root().exec(shell(INSTALLED).args([receipt])).await?;
    assert!(!is_partly_removed(&machine, receipt).await?, "an installed daemon is no removal that stopped");
    machine.root().run(["dpkg", "--remove", "docker-ce"]).await?;
    for (attempt, is_cut) in [("first", true), ("repeated", false)] {
        assert_eq!(is_partly_removed(&machine, receipt).await?, is_cut, "before the {attempt} removal, `docker-ce` is on its way out: {is_cut}");
        remove(&machine, receipt, Duration::from_mins(1)).await?;
        let packages = machine.run(["dpkg-query", "-W", "docker-ce-cli", "containerd.io"]).await?;
        let left = machine.root().observe::<()>([receipt, Path::new("/etc/apt/sources.list.d/docker.sources"), Path::new("/var/lib/docker/volumes")]).await?;
        assert_eq!((packages.stdout.as_slice(), left), (b"".as_slice(), [("/var/lib/docker/volumes".into(), Node::Folder)].into()), "the {attempt} removal");
    }
    Ok(())
}

// --- [REGISTRIES]

#[rstest]
#[case::of_the_system(Configuration::System, "/etc/docker/certs.d", Privilege::Root)]
#[case::of_a_user(Configuration::Rootless, "/home/trial/.config/docker/certs.d", Privilege::User)]
#[tokio::test]
async fn a_docker_reaches_a_registry_as_stated_unless_a_file_of_its_owner_decides(#[case] settings: Configuration, #[case] folder: &str, #[case] privilege: Privilege) -> Outcome<()> {
    const IMAGES: &str = "images.acme.test";
    const REGISTRY: &str = "registry.internal:5000";
    let (_container, machine) = start().await?;
    let owner = machine.with_privilege(privilege);
    let authority = || Connection::Authority("authority".to_owned());
    let declared = BTreeMap::from([(IMAGES.parse()?, authority()), (REGISTRY.parse()?, Connection::Http)]);
    let encrypted = BTreeMap::from([(REGISTRY.parse()?, authority())]);
    let files = [(IMAGES, "ca.crt"), (IMAGES, "hosts.toml"), (REGISTRY, "hosts.toml"), (REGISTRY, "ca.crt")];
    let [certificate, decision, http, replaced] = files.map(|(host, name)| Path::new(folder).join(host).join(name));
    let placed = async || machine.contents::<Vec<u8>>([&certificate, &decision, &http, &replaced]).await;
    let steps = [
        ((&certificate, Content::Absent), &[IMAGES, REGISTRY][..], "nothing is stated on the host"),
        ((&certificate, Content::file("former", 0o644)), &[IMAGES, REGISTRY][..], "the host trusts another authority"),
        ((&decision, Content::file("[host.\"https://images.acme.test\"]\n", 0o644)), &[REGISTRY][..], "a `hosts.toml` of its owner decides alone"),
        ((&decision, Content::Absent), &[IMAGES, REGISTRY][..], "nobody decides any more"),
    ];
    for (placement, want, when) in steps {
        owner.place([placement]).await?;
        assert_eq!(settings.missing(&machine, &declared).await?, want.iter().copied().map(str::to_owned).collect::<BTreeSet<_>>(), "{when}");
    }
    settings.allow(&machine, &declared).await?;
    assert_eq!(placed().await?, [(certificate.clone(), b"authority".to_vec()), (http.clone(), b"server = \"http://registry.internal:5000\"\n".to_vec())].into());
    settings.allow(&machine, &encrypted).await?;
    assert_eq!(placed().await?, [&certificate, &replaced].map(|path| (path.clone(), b"authority".to_vec())).into(), "a registry that is encrypted now loses its way over HTTP");
    Ok(())
}

#[tokio::test]
async fn settings_that_are_closed_to_a_user_are_read_by_root_alone() -> Outcome<()> {
    let (_container, machine) = start().await?;
    let declared = BTreeMap::from([("images.acme.test".parse()?, Connection::Http)]);
    Configuration::System.allow(&machine, &declared).await?;
    machine.root().exec(["chmod", "700", "/etc/docker"]).await?;
    assert_matches!(Configuration::System.missing(&machine, &declared).await, Err(denied) if denied.kind() == ErrorKind::PermissionDenied);
    assert_eq!(Configuration::System.missing(&machine.root(), &declared).await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn docker_desktop_restarts_for_what_changed_alone_and_loses_it_again_where_it_cannot() -> Outcome<()> {
    const DOCKER: &str = "#!/bin/sh\necho \"$*\" >>/tmp/asked\ntest -e /tmp/starts\n";
    let (_container, machine) = start().await?;
    machine.root().place([("/usr/local/bin/docker", Content::file(DOCKER, 0o755))]).await?;
    let declared = BTreeMap::from([("registry.internal:5000".parse()?, Connection::Http)]);
    let missing = async || Configuration::Desktop.missing(&machine, &declared).await;
    assert_matches!(Configuration::Desktop.allow(&machine, &declared).await, Err(MachineError::Command { .. }));
    assert_eq!(missing().await?, ["registry.internal:5000".to_owned()].into(), "its settings are as before once it did not restart");
    machine.exec(["touch", "/tmp/starts"]).await?;
    for _ in 0..2 {
        Configuration::Desktop.allow(&machine, &declared).await?;
    }
    assert_eq!((missing().await?, machine.text(["cat", "/tmp/asked"]).await?), (BTreeSet::new(), "desktop restart\n".repeat(2)), "one refused restart, one that worked and none for settings in place");
    Ok(())
}
