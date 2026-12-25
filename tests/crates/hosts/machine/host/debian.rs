use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::StreamExt;
use rstest::rstest;
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::docker::{Installation, Membership};
use zirbana_machine::facts::network::{Interface, Route};
use zirbana_machine::facts::storage::BlockDevice;
use zirbana_machine::{Machine, sysctl};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_login(Privilege::User)]
#[case::of_root(Privilege::Root)]
#[tokio::test]
async fn a_dropped_command_ends_there_with_every_process_it_started(#[case] privilege: Privilege) -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(["mkfifo", "held"], &[], Privilege::User).await?;
    let mut held = machine.lines(["cat", "held"], Privilege::User).await?;
    let command = shell("exec 9>held; sleep 60 & echo started >&9; wait", [""; 0]);
    tokio::select! {
        ended = machine.run(&command, &[], privilege) => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = held.next() => assert_eq!(started.transpose()?.as_deref(), Some(b"started".as_slice())),
    }
    assert_matches!(timeout(Duration::from_secs(10), held.next()).await?, None, "a process still holds what it opened");
    Ok(())
}

#[tokio::test]
async fn a_bare_host_takes_a_package_a_program_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    const EARLIER: &str = "printf later >/srv/program; printf earlier >/usr/local/bin/program; chmod 700 /usr/local/bin/program";
    let (_container, client) = Container::start().await?;
    let (machine, patience) = (Machine::from(client), Duration::from_mins(2));
    assert_eq!(Installation::observe(&machine, "docker").await?, Installation { release: None, reachable: false, cli: false, service_active: false, membership: Membership::Absent });

    machine.ensure_program("curl", "curl", patience).await?;
    machine.exec(shell(EARLIER, [""; 0]), &[], Privilege::Root).await?;
    let path = Path::new("/usr/local/bin/program");
    let held = async || machine.exec(["sh", "-c", "stat -c %a $0 && cat $0 && ls -A /usr/local/bin", "/usr/local/bin/program"], &[], Privilege::Root).await;
    for (url, body, want) in [
        ("file:///srv/program", b"other", "700\nearlierprogram\n"),
        ("file:///srv/never", b"later", "700\nearlierprogram\n"),
        ("file:///srv/program", b"later", "755\nlaterprogram\n"),
        ("file:///srv/never", b"later", "755\nlaterprogram\n"),
    ] {
        let installed = machine.install(&Download { url, sha256: Sha256::digest(body).0 }, path, Privilege::Root).await;
        assert_eq!((String::from_utf8(held().await?)?.as_str(), installed.is_ok()), (want, want.starts_with("755")), "`{url}`: {installed:?}");
    }

    machine.ensure_program("ip", "iproute2", patience).await?;
    let interfaces = Interface::observe(&machine).await?;
    let route = Route::to(&machine, "192.0.2.1".parse()?).await?;
    let outward = interfaces.iter().find(|interface| interface.name == route.interface).ok_or("the default route leaves through a listed interface")?;
    assert!(outward.routable_addresses().any(|address| Some(address) == route.source), "{interfaces:?} {route:?}");
    assert!(!BlockDevice::observe(&machine).await?.is_empty(), "a privileged container lists the disks of its host");

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    for (wanted, is_changed) in [(&settings, true), (&settings, false), (&BTreeMap::new(), true), (&BTreeMap::new(), false)] {
        assert_eq!(sysctl::reconcile(&machine, "example", wanted).await?, is_changed, "{wanted:?}");
        assert_eq!((sysctl::matches(&machine, wanted).await?, machine.read(Path::new("/etc/sysctl.d/example.conf"), Privilege::Root).await?.is_some()), (true, !wanted.is_empty()));
    }
    Ok(())
}
