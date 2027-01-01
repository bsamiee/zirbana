use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use ipnet::IpNet;
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Distribution;
use zirbana_machine::files::Content;
use zirbana_machine::packages::{Package, PackageState, Repository, Software};
use zirbana_machine::{MachineError, forwarding, sysctl};

use super::start;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bare_host_takes_a_package_a_program_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    const EARLIER: &str = r#"printf later >/srv/program; printf earlier >"$1"; chmod 700 "$1""#;
    const REFUSED: &str = "#!/bin/sh\necho 'curl: (7) Failed to connect to example.org port 443 after 3 ms: Connection refused' >&2\nexit 7\n";
    let (_container, machine) = start().await?;
    let path = "/usr/local/bin/program";
    machine.ensure_program("curl", "curl", Duration::from_mins(2)).await?;
    machine.root().exec(shell(EARLIER).args([path])).await?;
    let earlier = ("700\nearlierprogram\n", false);
    let later = ("755\nlaterprogram\n", true);
    for (url, body, want) in [("file:///srv/program", b"other", earlier), ("file:///srv/program", b"later", later), ("file:///srv/never", b"later", later)] {
        let installed = machine.root().install(&Download { url, sha256: Sha256::digest(body).into() }, Path::new(path)).await;
        let state = machine.root().exec(["sh", "-c", r#"stat -c %a "$0" && cat "$0" && ls -A /usr/local/bin"#, path]).await?;
        assert_eq!((str::from_utf8(&state)?, installed.is_ok()), want, "`{url}`: {installed:?}");
    }
    machine.root().place([("/usr/local/bin/curl", Content::file(REFUSED, 0o755))]).await?;
    let refused = machine.root().install(&Download { url: "https://example.org/program", sha256: [0; 32] }, Path::new(path)).await;
    assert_eq!(refused.map_err(|failure| failure.kind()), Err(ErrorKind::Other), "a server that refuses the host says nothing about the way to the host");

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    let spellings = ["net.ipv4.ping_group_range", "net/ipv4/ping_group_range"];
    let before = sysctl::observe(&machine, "example", spellings).await?.live;
    let profile = Path::new("/etc/sysctl.d/example.conf");
    assert_eq!(before.len(), spellings.len());
    for (key, value, reason) in [("net.ipv4.unknown", "1", "the kernel has no such setting"), ("net.ipv4.tcp_rmem", "many", "the kernel takes no such value")] {
        let refused = settings.iter().map(|(key, value)| (*key, value.clone())).chain([(key, value.to_owned())]).collect();
        assert_matches!(sysctl::reconcile(&machine, "example", &refused).await, Err(MachineError::Failed { .. } | MachineError::Command { .. }), "{reason}");
        let kernel = sysctl::observe(&machine, "example", spellings).await?;
        assert_eq!((kernel.live, kernel.profile), (before.clone(), None), "{reason}, so every setting stays as it was, in either spelling");
    }
    let others = [("/etc/sysctl.d/10-default.conf", Content::file("net.ipv4.ip_forward = 0\n", 0o644)), ("/etc/sysctl.d/other.conf", Content::file("# other\nnet/ipv4/ip_forward=0\n", 0o644))];
    machine.root().place(others).await?;
    assert_matches!(sysctl::reconcile(&machine, "example", &settings).await, Err(MachineError::Failed { .. }), "another owner keeps forwarding off");
    let linked = [("/etc/sysctl.conf", Content::file("net.ipv4.ip_forward = 1\n", 0o644)), ("/etc/sysctl.d/other.conf", Content::Link("../sysctl.conf".into()))];
    machine.root().place(linked).await?;
    let kernel = sysctl::observe(&machine, "example", []).await?;
    assert_eq!(settings.iter().map(|(key, desired)| kernel.is_kept(key, desired)).collect::<Vec<_>>(), [true, false], "another owner keeps forwarding on, in a file that a link leads to");
    machine.root().place([("/etc/sysctl.d/other.conf", Content::Absent)]).await?;
    for (declared, is_changed) in [(&settings, true), (&settings, false), (&BTreeMap::new(), true)] {
        let changed = sysctl::reconcile(&machine, "example", declared).await?;
        let is_kept = machine.root().read(profile).await?.is_some();
        assert_eq!((changed, is_kept), (is_changed, !declared.is_empty()), "{declared:?}");
    }
    Ok(())
}

#[tokio::test]
async fn docker_forwards_while_an_owner_does_and_a_host_without_it_keeps_its_policy() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = start().await?;
    machine.root().ensure_packages(&["iptables"], Duration::from_mins(2)).await?;
    let everywhere = ["0.0.0.0/0".parse::<IpNet>()?];
    for (before, prefixes, want) in [
        ("iptables --policy FORWARD DROP", &everywhere[..], "-P FORWARD DROP\n"),
        ("iptables --new-chain DOCKER-USER", &everywhere[..], "-P FORWARD ACCEPT\n"),
        (":", &[][..], "-P FORWARD DROP\n"),
        ("iptables --policy FORWARD ACCEPT", &[][..], "-P FORWARD ACCEPT\n"),
    ] {
        machine.root().exec(shell(before)).await?;
        forwarding::reconcile(&machine, "example", prefixes).await?;
        let printed = machine.root().text(shell("iptables --list-rules FORWARD; cat /etc/sysctl.d/example.conf 2>/dev/null || :")).await?;
        let kept = if prefixes.is_empty() { "" } else { "net.ipv4.ip_forward = 1\n" };
        assert_eq!(printed, format!("{want}{kept}"), "after `{before}`, forwarding to {prefixes:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_package_is_missing_until_it_is_configured_and_changes_follow_one_another_within_their_time() -> Result<(), Box<dyn Error>> {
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
    const APT: &str = "#!/bin/sh\nmkdir /srv/changing || echo \"$*\" >>/srv/beside\nsleep 0.5\nrmdir /srv/changing\n";
    let ((_container, machine), within) = (start().await?, Duration::from_mins(1));
    machine.root().exec(shell(PACKAGES)).await?;
    let listed = async || Ok::<_, MachineError>(machine.packages().await?.into_iter().filter(|package| package.name.starts_with("trial-")).collect::<Vec<_>>());
    let package = |name: &str, state| Package { name: name.to_owned(), architecture: "all".to_owned(), version: "1:2.0-3".to_owned(), state };
    assert_eq!(listed().await?, [package("trial-configured", PackageState::Installed), package("trial-unpacked", PackageState::Unconfigured)]);
    let names = ["trial-configured", "trial-unpacked"];
    assert_matches!(machine.ensure_packages(&names, Duration::from_secs(2)).await, Err(MachineError::Timeout { .. }));
    machine.ensure_packages(&names, within).await?;
    assert_eq!(listed().await?, [package("trial-configured", PackageState::Installed), package("trial-unpacked", PackageState::Installed)]);
    assert_eq!(machine.exec(["cat", "/srv/runs"]).await?, b"configured\n", "a change goes on when its caller has left, and the next one waits for it");

    machine.root().place([("/usr/bin/apt-get", Content::file(APT, 0o755))]).await?;
    let (installed, beside, offered) = tokio::join!(machine.ensure_packages(&["trial-one"], within), machine.ensure_packages(&["trial-other"], within), machine.package_version("trial-third"));
    installed.and(beside).and(offered)?;
    let overlapping = machine.root().read("/srv/beside").await?.map(String::from_utf8).transpose()?;
    assert_eq!(overlapping, None, "an update empties the folder another change has downloaded into, where the image cleans it");
    for program in ["/usr/bin/apt-get", "/usr/bin/dpkg-query"] {
        machine.root().place([(program, Content::file("#!/bin/sh\nexec sleep 60\n", 0o755))]).await?;
        let installing = timeout(Duration::from_secs(20), machine.ensure_packages(&["curl"], Duration::from_secs(1))).await;
        assert_matches!(installing, Ok(Err(MachineError::Timeout { .. })), "the time counts for `{program}` as for the pauses between attempts");
    }
    Ok(())
}

#[tokio::test]
async fn software_brings_its_signed_repository_unless_the_host_lists_it_and_takes_it_along() -> Result<(), Box<dyn Error>> {
    const KEY: Download<'static> = Download { url: "https://download.docker.com/linux/debian/gpg", sha256: hex_literal::hex!("1500c1f56fa9e26b9b8f42452a553675796ade0807cdce11975eb98170b3a570") };
    const URI: &str = "https://download.docker.com/linux/debian";
    let (_container, machine) = start().await?;
    let within = Duration::from_mins(3);
    let software = Software { name: "trial", packages: &["docker-buildx-plugin"], .. };
    let repository = |distribution: &Distribution| Some(Repository::Apt { uri: URI.to_owned(), suite: distribution.codename.clone()?, components: vec!["stable".to_owned()], key: KEY });
    let [sources, key] = ["/etc/apt/sources.list.d/trial.sources", "/etc/apt/keyrings/trial.asc"].map(Path::new);
    let state = async || {
        let is_installed = machine.packages().await?.iter().any(|package| package.name == "docker-buildx-plugin");
        let files = machine.observe::<()>([sources, key]).await?;
        Ok::<_, MachineError>((is_installed, files.into_keys().collect::<Vec<_>>()))
    };
    let versions = [machine.package_version("curl").await?, machine.package_version("docker-buildx-plugin").await?];
    assert_matches!(versions, [Some(_), None], "the distribution offers `curl` alone");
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
