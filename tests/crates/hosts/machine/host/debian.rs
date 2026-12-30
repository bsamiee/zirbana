use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use futures::StreamExt;
use ipnet::IpNet;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_machine::commands::shell;
use zirbana_machine::docker::{self, Configuration, Daemon, GROUP, Installation, Registries};
use zirbana_machine::facts::Distribution;
use zirbana_machine::facts::network::{Interface, Route};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::packages::{Package, PackageState, Repository, Software};
use zirbana_machine::{Machine, MachineError, Privilege, sysctl};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_command_ends_there_with_every_process_it_started() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(["mkfifo", "open"]).await?;
    let command = shell("exec 9>open; sleep 60 & echo started >&9; wait");
    for privilege in [Privilege::User, Privilege::Root] {
        let (runner, mut open) = (machine.with_privilege(privilege), machine.lines(["cat", "open"]).await?);
        tokio::select! {
            ended = runner.run(&command) => return Err(format!("the command ended by itself: {ended:?}").into()),
            started = open.next() => assert_eq!(started.transpose()?.as_deref(), Some(b"started".as_slice())),
        }
        assert_matches!(timeout(Duration::from_secs(10), open.next()).await?, None, "a process of {privilege:?} still holds what it opened");
    }
    Ok(())
}

#[tokio::test]
async fn a_bare_host_takes_a_package_a_program_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    const EARLIER: &str = r#"printf later >/srv/program; printf earlier >"$1"; chmod 700 "$1""#;
    let (_container, client) = Container::start().await?;
    let (machine, path) = (Machine::from(client), "/usr/local/bin/program");
    machine.ensure_program("curl", "curl", Duration::from_mins(2)).await?;
    machine.root().exec(shell(EARLIER).args([path])).await?;
    let earlier = ("700\nearlierprogram\n", false);
    let later = ("755\nlaterprogram\n", true);
    for (url, body, want) in [("file:///srv/program", b"other", earlier), ("file:///srv/program", b"later", later), ("file:///srv/never", b"later", later)] {
        let installed = machine.root().install(&Download { url, sha256: Sha256::digest(body).into() }, Path::new(path)).await;
        let state = machine.root().exec(["sh", "-c", r#"stat -c %a "$0" && cat "$0" && ls -A /usr/local/bin"#, path]).await?;
        assert_eq!((str::from_utf8(&state)?, installed.is_ok()), want, "`{url}`: {installed:?}");
    }

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    let spellings = ["net.ipv4.ping_group_range", "net/ipv4/ping_group_range"];
    let before = sysctl::observe(&machine, "example", spellings).await?.live;
    let profile = Path::new("/etc/sysctl.d/example.conf");
    assert_eq!(before.len(), spellings.len());
    for (key, value, reason) in [("net.ipv4.unknown", "1", "the kernel has no such setting"), ("net.ipv4.tcp_rmem", "many", "the kernel takes no such value")] {
        let refused = settings.iter().map(|(key, value)| (*key, value.clone())).chain([(key, value.to_owned())]).collect();
        assert_matches!(sysctl::reconcile(&machine, "example", &refused).await, Err(MachineError::Failed { .. } | MachineError::Command { .. }), "{reason}");
        let sysctl::Observation { live, profile } = sysctl::observe(&machine, "example", spellings).await?;
        assert_eq!((&live, profile), (&before, None), "{reason}, so every setting stays as it was, in either spelling");
    }
    let others = [("/etc/sysctl.d/10-default.conf", Content::file("net.ipv4.ip_forward = 0\n", 0o644)), ("/etc/sysctl.d/other.conf", Content::file("# other\nnet/ipv4/ip_forward=0\n", 0o644))];
    machine.root().place(others).await?;
    assert_matches!(sysctl::reconcile(&machine, "example", &settings).await, Err(MachineError::Failed { .. }), "another owner keeps forwarding off");
    machine.root().place([("/etc/sysctl.d/other.conf", Content::file("net.ipv4.ip_forward = 1\n", 0o644))]).await?;
    assert_eq!(sysctl::kept_by_others(&machine, "example", &settings).await?, BTreeSet::from(["net.ipv4.ip_forward"]), "another owner keeps forwarding on");
    machine.root().place([("/etc/sysctl.d/other.conf", Content::Absent)]).await?;
    for (declared, is_changed) in [(&settings, true), (&settings, false), (&BTreeMap::new(), true)] {
        let changed = sysctl::reconcile(&machine, "example", declared).await?;
        let is_kept = machine.root().read(profile).await?.is_some();
        assert_eq!((changed, is_kept), (is_changed, !declared.is_empty()), "{declared:?}");
    }
    Ok(())
}

#[tokio::test]
async fn forwarding_follows_the_policy_where_docker_has_its_chains_and_nowhere_else() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.root().ensure_packages(&["iptables"], Duration::from_mins(2)).await?;
    let everywhere = ["0.0.0.0/0".parse::<IpNet>()?];
    let policy = async || Ok::<_, Box<dyn Error>>(String::from_utf8(machine.root().exec(shell("iptables --list-rules FORWARD")).await?)?);
    docker::drop_forwarding(&machine, everywhere).await?;
    assert_eq!(policy().await?, "-P FORWARD ACCEPT\n", "a host without Docker keeps its own policy");
    machine.root().exec(shell("iptables --new-chain DOCKER-USER")).await?;
    docker::drop_forwarding(&machine, everywhere).await?;
    assert_eq!(policy().await?, "-P FORWARD DROP\n");
    docker::accept_forwarding(&machine, everywhere).await?;
    assert_eq!(policy().await?, "-P FORWARD ACCEPT\n");
    Ok(())
}

#[tokio::test]
async fn a_package_dpkg_has_only_unpacked_is_missing_until_it_is_configured() -> Result<(), Box<dyn Error>> {
    const PACKAGES: &str = r#"
        set -e
        for package in configured unpacked removed; do
            mkdir -p "/srv/$package/DEBIAN" "/srv/$package/etc"
            printf 'Package: trial-%s\nVersion: 1:2.0-3\nArchitecture: all\nMaintainer: trial\nDescription: trial\n' "$package" >"/srv/$package/DEBIAN/control"
            echo "/etc/$package" >"/srv/$package/DEBIAN/conffiles"
            echo trial >"/srv/$package/etc/$package"
            test "$package" != unpacked || printf '#!/bin/sh\necho configured >>/srv/runs\nsleep 3\n' >"/srv/$package/DEBIAN/postinst"
            test "$package" != unpacked || chmod 755 "/srv/$package/DEBIAN/postinst"
            dpkg-deb --build "/srv/$package" "/srv/$package.deb"
        done
        dpkg --install /srv/configured.deb /srv/removed.deb
        dpkg --remove trial-removed
        dpkg --unpack /srv/unpacked.deb"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.root().exec(shell(PACKAGES)).await?;
    let listed = async || Ok::<_, MachineError>(machine.packages().await?.into_iter().filter(|package| package.name.starts_with("trial-")).collect::<Vec<_>>());
    let package = |name: &str, state| Package { name: name.to_owned(), architecture: "all".to_owned(), version: "1:2.0-3".to_owned(), state };
    assert_eq!(listed().await?, [package("trial-configured", PackageState::Installed), package("trial-unpacked", PackageState::Unconfigured)]);
    let names = ["trial-configured", "trial-unpacked"];
    assert_matches!(machine.ensure_packages(&names, Duration::from_secs(2)).await, Err(MachineError::Timeout { .. }));
    machine.ensure_packages(&names, Duration::from_mins(1)).await?;
    assert_eq!(listed().await?, [package("trial-configured", PackageState::Installed), package("trial-unpacked", PackageState::Installed)]);
    assert_eq!(machine.exec(["cat", "/srv/runs"]).await?, b"configured\n", "a change goes on when its caller has left, and the next one waits for it");

    for program in ["/usr/bin/apt-get", "/usr/bin/dpkg-query"] {
        machine.root().place([(Path::new(program), Content::file(b"#!/bin/sh\nexec sleep 60\n", 0o755))]).await?;
        let installing = timeout(Duration::from_secs(20), machine.ensure_packages(&["curl"], Duration::from_secs(1))).await;
        assert_matches!(installing, Ok(Err(MachineError::Timeout { .. })), "the time counts for `{program}` as for the pauses between attempts");
    }
    Ok(())
}

#[tokio::test]
async fn software_brings_its_signed_repository_unless_the_host_lists_it_and_takes_it_along() -> Result<(), Box<dyn Error>> {
    const KEY: Download<'static> = Download { url: "https://download.docker.com/linux/debian/gpg", sha256: hex_literal::hex!("1500c1f56fa9e26b9b8f42452a553675796ade0807cdce11975eb98170b3a570") };
    const URI: &str = "https://download.docker.com/linux/debian";
    let (_container, client) = Container::start().await?;
    let (machine, within) = (Machine::from(client), Duration::from_mins(3));
    let software = Software { name: "trial", packages: &["docker-buildx-plugin"], .. };
    let repository = |distribution: &Distribution| Some(Repository::Apt { uri: URI.to_owned(), suite: distribution.codename.clone()?, components: vec!["stable".to_owned()], key: KEY });
    let [sources, key] = ["/etc/apt/sources.list.d/trial.sources", "/etc/apt/keyrings/trial.asc"].map(Path::new);
    let state = async || {
        let is_installed = machine.packages().await?.iter().any(|package| package.name == "docker-buildx-plugin");
        let files = machine.observe::<()>([sources, key]).await?;
        Ok::<_, MachineError>((is_installed, files.into_keys().collect::<Vec<_>>()))
    };
    let versions = machine.package_versions(&["curl", "docker-buildx-plugin"]).await?;
    assert_eq!(versions.into_keys().collect::<Vec<_>>(), ["curl"], "the distribution offers `curl` alone");
    let refused = software.install(&machine, |_| None, within).await;
    assert_matches!(refused, Err(MachineError::Failed { .. }), "the supplier has no packages for this distribution");
    let unknown = Software { packages: &["docker-buildx-plugin", "trial-never"], ..software }.install(&machine, repository, within).await;
    assert_matches!(unknown, Err(MachineError::Command { .. }));
    assert_eq!(state().await?, (false, Vec::new()), "a refused installation leaves no repository behind");
    software.install(&machine, repository, within).await?;
    assert_eq!(state().await?, (true, vec![key.to_owned(), sources.to_owned()]));
    let current = machine.contents::<[u8; 32]>([sources, key]).await?;
    machine.root().place([sources, key].map(|path| (path, Content::file("of an earlier release", 0o644)))).await?;
    software.install(&machine, repository, within).await?;
    assert_eq!(machine.contents::<[u8; 32]>([sources, key]).await?, current, "a host follows its supplier to another key or address");
    software.remove(&machine, within).await?;
    assert_eq!(state().await?, (false, Vec::new()));

    let codename = Distribution::observe(&machine).await?.codename.unwrap_or_default();
    let list = format!("deb [signed-by=/etc/apt/keyrings/other.asc] {URI}/ {codename} stable\n");
    let others = [("/etc/apt/keyrings/other.asc", Content::file(KEY.read().await?, 0o644)), ("/etc/apt/sources.list.d/other.list", Content::file(list, 0o644))];
    machine.root().place(others).await?;
    software.install(&machine, repository, within).await?;
    assert_eq!(state().await?, (true, Vec::new()), "a second key for the same source would stop every later `apt-get`");
    Ok(())
}

#[tokio::test]
async fn a_host_is_reached_at_its_loopback_and_leaves_through_an_interface_with_its_address() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let mut greeting = [0; 4];
    machine.connect((Ipv4Addr::LOCALHOST, 22).into()).await?.read_exact(&mut greeting).await?;
    assert_eq!(&greeting, b"SSH-");
    assert!(machine.connect((Ipv4Addr::LOCALHOST, 9).into()).await.is_err(), "nothing listens on the port");

    machine.ensure_program("ip", "iproute2", Duration::from_mins(2)).await?;
    let (route, interfaces) = tokio::join!(Route::to(&machine, Ipv4Addr::new(192, 0, 2, 1).into()), Interface::observe(&machine));
    let (route, interfaces) = (route?, interfaces?);
    let sources = interfaces.iter().filter(|interface| interface.name == route.interface).flat_map(Interface::routable_addresses).collect::<Vec<_>>();
    assert!(route.gateway.is_some() && route.source.is_some_and(|source| sources.contains(&source)), "{route:?} through {interfaces:?}");
    Ok(())
}

#[tokio::test]
async fn a_docker_lacks_the_registries_it_would_reach_otherwise_than_stated() -> Result<(), Box<dyn Error>> {
    const LOOPBACK: &str = r#""InsecureRegistryCIDRs":["127.0.0.0/8","::1/128"]"#;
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
    let declared = Registries { http: [registry.clone()].into(), authorities: trusted.clone() };
    let missing = |is_http_missing: bool, is_authority_missing: bool| Registries {
        http: is_http_missing.then(|| registry.clone()).into_iter().collect(),
        authorities: if is_authority_missing { trusted.clone() } else { BTreeMap::new() },
    };
    let cases = [
        (r#"{"docker.io":{"Secure":true}}"#, None, missing(true, true)),
        (r#"{"docker.io":{"Secure":true},"registry.internal:5000":{"Secure":false}}"#, None, missing(false, true)),
        (r#"{"registry.internal:5000":{"Secure":false}}"#, Some("former"), missing(false, true)),
        (r#"{"registry.internal:5000":{"Secure":true}}"#, Some("authority"), missing(true, false)),
        (r#"{"registry.internal:5000":{"Secure":false}}"#, Some("authority"), missing(false, false)),
    ];
    for (known, authority, want) in cases {
        let program = Content::file(format!("#!/bin/sh\nprintf '%s' '{{\"IndexConfigs\":{known},{LOOPBACK}}}'\n"), 0o755);
        let certificate = authority.map_or(Content::Absent, |text| Content::file(text, 0o644));
        machine.root().place([("/usr/local/bin/docker", program), ("/etc/docker/certs.d/images.acme.test/ca.crt", certificate)]).await?;
        assert_eq!(declared.missing(&machine, &Configuration::System).await?, want, "Docker answers {known}, and its authority is {authority:?}");
    }
    let loopback = Registries { http: ["127.0.0.1:5000", "[::1]", "localhost:5000"].map(str::to_owned).into(), ..Registries::default() };
    assert_eq!(loopback.missing(&machine, &Configuration::System).await?, Registries::default(), "Docker reaches loopback over HTTP on its own");
    machine.root().place([("/etc/docker/certs.d/images.acme.test/hosts.toml", Content::file("[host.\"https://images.acme.test\"]\n", 0o644))]).await?;
    let decided = Registries { http: BTreeSet::new(), authorities: trusted };
    assert_eq!(decided.missing(&machine, &Configuration::System).await?, Registries::default(), "a `hosts.toml` decides alone how Docker reaches its registry");
    machine.root().exec(["chmod", "700", "/etc/docker"]).await?;
    let closed = decided.missing(&machine, &Configuration::System).await;
    assert_matches!(closed, Err(denied) if denied.kind() == ErrorKind::PermissionDenied, "a user cannot read the settings, and nobody is asked for a password");
    let reached = Registries { http: [registry].into(), ..Registries::default() };
    assert_eq!(reached.missing(&machine, &Configuration::System).await?, Registries::default(), "Docker tells a user that it reaches the registry");
    assert_eq!(decided.missing(&machine.root(), &Configuration::System).await?, Registries::default(), "root reads the settings");
    machine.root().place([("/usr/local/bin/docker", Content::file(REACHES_ANOTHER_HOST, 0o755))]).await?;
    assert_eq!(Installation::observe(&machine, GROUP).await?.daemon, Daemon::Stopped, "a server that `DOCKER_HOST` names is not the Docker of this host");
    Ok(())
}

#[tokio::test]
async fn docker_takes_up_a_registry_or_gets_every_former_file_back() -> Result<(), Box<dyn Error>> {
    const DOCKER: &str = r#"#!/bin/sh
        ! grep -q registry.internal /run/taken-up || insecure=false
        printf '{"IndexConfigs":{"registry.internal:5000":{"Secure":%s}},"InsecureRegistryCIDRs":[]}' "${insecure:-true}""#;
    const SERVICE: &str = "[Service]\nExecStart=/bin/sleep infinity\nExecReload=/bin/sh -c 'test ! -e /run/refuses && cp /etc/docker/daemon.json /run/taken-up'\n";
    const START: &str = r#"echo '{}' >/run/taken-up; touch "$1"; systemctl daemon-reload; systemctl start docker.service"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let [settings, authority, refuses] = ["/etc/docker/daemon.json", "/etc/docker/certs.d/images.acme.test/ca.crt", "/run/refuses"].map(Path::new);
    let files = [("/usr/local/bin/docker", Content::file(DOCKER, 0o755)), ("/etc/systemd/system/docker.service", Content::file(SERVICE, 0o644))];
    machine.root().place(files).await?;
    machine.root().place([(settings, Content::file(r#"{"log-driver":"local"}"#, 0o640))]).await?;
    machine.root().exec(shell(START).args([refuses])).await?;
    let declared = Registries { http: ["registry.internal:5000".to_owned()].into(), authorities: [("images.acme.test".to_owned(), "authority".to_owned())].into() };
    let state = async || machine.root().observe::<Vec<u8>>([settings, authority]).await;
    let before = state().await?;
    assert_matches!(declared.allow(&machine, &Configuration::System).await, Err(MachineError::Command { .. }), "Docker refuses to reload");
    assert_eq!(state().await?, before, "mode, content and the missing certificate are as they were");
    machine.root().place([(refuses, Content::Absent)]).await?;
    declared.allow(&machine, &Configuration::System).await?;
    let contents = machine.root().contents::<Vec<u8>>([settings, authority]).await?;
    let written = contents.get(settings).map(|text| machine.decode::<Value>("settings of Docker", text)).transpose()?;
    let want = json!({ "insecure-registries": ["127.0.0.0/8", "::1/128", "registry.internal:5000"], "log-driver": "local" });
    assert_eq!((written, contents.get(authority).map(Vec::as_slice)), (Some(want), Some(b"authority".as_slice())));
    Ok(())
}

#[tokio::test]
async fn an_installed_docker_goes_with_its_repository_and_receipt_and_leaves_what_it_stored() -> Result<(), Box<dyn Error>> {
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
    let (_container, client) = Container::start().await?;
    let (machine, receipt) = (Machine::from(client), Path::new("/var/lib/engine/docker"));
    machine.root().exec(shell(INSTALLED).args([receipt])).await?;
    assert!(!docker::is_partly_removed(&machine, receipt).await?, "an installed daemon is no removal that stopped");
    machine.root().run(["dpkg", "--remove", "docker-ce"]).await?;
    for (attempt, is_cut) in [("first", true), ("repeated", false)] {
        assert_eq!(docker::is_partly_removed(&machine, receipt).await?, is_cut, "before the {attempt} removal, `docker-ce` is on its way out: {is_cut}");
        docker::remove(&machine, receipt, Duration::from_mins(1)).await?;
        let packages = machine.run(["dpkg-query", "-W", "docker-ce-cli", "containerd.io"]).await?;
        let left = machine.root().observe::<()>([receipt, Path::new("/etc/apt/sources.list.d/docker.sources"), Path::new("/var/lib/docker/volumes")]).await?;
        assert_eq!((packages.stdout.as_slice(), left), (b"".as_slice(), [("/var/lib/docker/volumes".into(), Node::Folder)].into()), "the {attempt} removal");
    }
    Ok(())
}
