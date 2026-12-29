use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::docker::{self, Daemon, GROUP, Installation, Registries};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::{Machine, MachineError, sysctl};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_command_ends_there_with_every_process_it_started() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(["mkfifo", "held"], &[], Privilege::User).await?;
    let command = shell("exec 9>held; sleep 60 & echo started >&9; wait", [""; 0]);
    for privilege in [Privilege::User, Privilege::Root] {
        let mut held = machine.lines(["cat", "held"], Privilege::User).await?;
        tokio::select! {
            ended = machine.run(&command, &[], privilege) => return Err(format!("the command ended by itself: {ended:?}").into()),
            started = held.next() => assert_eq!(started.transpose()?.as_deref(), Some(b"started".as_slice())),
        }
        assert_matches!(timeout(Duration::from_secs(10), held.next()).await?, None, "a process of {privilege:?} still holds what it opened");
    }
    Ok(())
}

#[tokio::test]
async fn a_bare_host_takes_a_package_a_program_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    const EARLIER: &str = r#"printf later >/srv/program; printf earlier >"$1"; chmod 700 "$1""#;
    let (_container, client) = Container::start().await?;
    let (machine, path) = (Machine::from(client), "/usr/local/bin/program");
    machine.ensure_program("curl", "curl", Duration::from_mins(2)).await?;
    machine.exec(shell(EARLIER, [path]), &[], Privilege::Root).await?;
    let earlier = ("700\nearlierprogram\n", false);
    let later = ("755\nlaterprogram\n", true);
    for (url, body, want) in [("file:///srv/program", b"other", earlier), ("file:///srv/program", b"later", later), ("file:///srv/never", b"later", later)] {
        let installed = machine.install(&Download { url, sha256: Sha256::digest(body).into() }, Path::new(path), Privilege::Root).await;
        let held = machine.exec(["sh", "-c", r#"stat -c %a "$0" && cat "$0" && ls -A /usr/local/bin"#, path], &[], Privilege::Root).await?;
        assert_eq!((str::from_utf8(&held)?, installed.is_ok()), want, "`{url}`: {installed:?}");
    }

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    let spellings = ["net.ipv4.ping_group_range", "net/ipv4/ping_group_range"];
    let before = sysctl::observe(&machine, "example", spellings).await?.live;
    let unknown = settings.iter().map(|(key, value)| (*key, value.clone())).chain([("net.ipv4.unknown", "1".to_owned())]).collect();
    assert_matches!(sysctl::reconcile(&machine, "example", &unknown).await, Err(MachineError::Failed { .. }), "the kernel has no such setting");
    assert_eq!((before.len(), sysctl::observe(&machine, "example", spellings).await?.live), (spellings.len(), before), "a refused change leaves every setting as it was, in either spelling");
    let profile = Path::new("/etc/sysctl.d/example.conf");
    for (wanted, is_changed) in [(&settings, true), (&settings, false), (&BTreeMap::new(), true)] {
        let changed = sysctl::reconcile(&machine, "example", wanted).await?;
        let is_kept = machine.read(profile, Privilege::Root).await?.is_some();
        assert_eq!((changed, is_kept), (is_changed, !wanted.is_empty()), "{wanted:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_package_command_that_hangs_ends_with_the_time_it_was_given() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    for program in ["/usr/bin/apt-get", "/usr/bin/dpkg-query"] {
        machine.place([(Path::new(program), Content::file(b"#!/bin/sh\nexec sleep 60\n", 0o755))], Privilege::Root).await?;
        let installing = timeout(Duration::from_secs(20), machine.ensure_packages(&["curl"], Duration::from_secs(1))).await;
        assert_matches!(installing, Ok(Err(MachineError::Timeout { .. })), "the time counts for `{program}` as for the pauses between attempts");
    }
    Ok(())
}

#[tokio::test]
async fn a_docker_lacks_the_registries_it_would_reach_otherwise_than_stated() -> Result<(), Box<dyn Error>> {
    const REACHES_ANOTHER_HOST: &str = r#"#!/bin/sh
        case "$*" in
            --version) echo 'Docker version 29.10.2, build 57d3ebd';;
            *unix:///var/run/docker.sock*) exit 1;;
            *) echo 29.10.2;;
        esac"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let (registry, images) = ("registry.internal:5000".to_owned(), "images.acme.test".to_owned());
    let trusted = BTreeMap::from([(images, "authority".to_owned())]);
    let stated = Registries { http: [registry.clone()].into(), authorities: trusted.clone() };
    let missing = |is_http_missing: bool, is_authority_missing: bool| Registries {
        http: is_http_missing.then(|| registry.clone()).into_iter().collect(),
        authorities: if is_authority_missing { trusted.clone() } else { BTreeMap::new() },
    };
    for (known, authority, want) in [
        (r#"{"docker.io":{"Secure":true}}"#, None, missing(true, true)),
        (r#"{"docker.io":{"Secure":true},"registry.internal:5000":{"Secure":false}}"#, None, missing(false, true)),
        (r#"{"registry.internal:5000":{"Secure":false}}"#, Some("former"), missing(false, true)),
        (r#"{"registry.internal:5000":{"Secure":true}}"#, Some("authority"), missing(true, false)),
        (r#"{"registry.internal:5000":{"Secure":false}}"#, Some("authority"), missing(false, false)),
    ] {
        let program = Content::file(format!("#!/bin/sh\nprintf '%s' '{known}'\n"), 0o755);
        let certificate = authority.map_or(Content::Absent, |text| Content::file(text, 0o644));
        machine.place([("/usr/local/bin/docker", program), ("/etc/docker/certs.d/images.acme.test/ca.crt", certificate)], Privilege::Root).await?;
        assert_eq!(stated.missing(&machine).await?, want, "Docker answers {known}, and its authority is {authority:?}");
    }
    machine.place([("/usr/local/bin/docker", Content::file(REACHES_ANOTHER_HOST, 0o755))], Privilege::Root).await?;
    assert_eq!(Installation::observe(&machine, GROUP).await?.daemon, Daemon::Stopped, "a server that `DOCKER_HOST` names is not the Docker of this host");
    Ok(())
}

#[tokio::test]
async fn an_installed_docker_goes_with_its_repository_and_receipt_and_leaves_what_it_stored() -> Result<(), Box<dyn Error>> {
    const INSTALLED: &str = r#"
        set -e
        for package in docker-ce-cli containerd.io; do
            mkdir -p "/srv/$package/DEBIAN"
            printf 'Package: %s\nVersion: 1\nArchitecture: all\nMaintainer: trial\nDescription: trial\n' "$package" > "/srv/$package/DEBIAN/control"
            dpkg-deb --build "/srv/$package" "/srv/$package.deb"
            dpkg --install "/srv/$package.deb"
        done
        mkdir -p /etc/apt/sources.list.d /var/lib/docker/volumes /var/lib/engine/empty
        touch /etc/apt/sources.list.d/docker.list "$1""#;
    let (_container, client) = Container::start().await?;
    let (machine, receipt) = (Machine::from(client), Path::new("/var/lib/engine/docker"));
    machine.exec(shell(INSTALLED, [receipt]), &[], Privilege::Root).await?;
    for attempt in ["first", "repeated"] {
        docker::remove(&machine, receipt, Duration::from_mins(1)).await?;
        let packages = machine.run(["dpkg-query", "-W", "docker-ce-cli", "containerd.io"], &[], Privilege::User).await?;
        let left = machine.observe::<()>([receipt, Path::new("/etc/apt/sources.list.d/docker.list"), Path::new("/var/lib/docker/volumes")], Privilege::Root).await?;
        assert_eq!((packages.stdout.as_slice(), left), (b"".as_slice(), [("/var/lib/docker/volumes".into(), Node::Folder)].into()), "the {attempt} removal");
    }
    let folders = ["/var/lib/engine/empty", "/var/lib/docker", "/var/lib/absent"].map(Path::new);
    machine.remove_empty(folders, Privilege::Root).await?;
    assert_eq!(machine.observe::<()>(folders, Privilege::Root).await?, [("/var/lib/docker".into(), Node::Folder)].into(), "a folder that holds something stays");
    Ok(())
}
