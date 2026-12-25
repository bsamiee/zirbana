use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use rstest::rstest;
use tokio::time::timeout;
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
async fn a_bare_host_takes_a_package_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    assert_matches!(Installation::observe(&machine, "docker").await?, Installation { release: None, reachable: false, cli: false, service_active: false, membership: Membership::Absent });

    let patience = Duration::from_mins(2);
    machine.ensure_program("tree", "tree", patience).await?;
    assert_eq!(machine.find_programs("/usr/local/bin:/usr/bin".as_ref(), ["tree"], Privilege::User).await?, BTreeMap::from([("tree".to_owned(), PathBuf::from("/usr/bin/tree"))]));

    machine.ensure_program("ip", "iproute2", patience).await?;
    let interfaces = Interface::observe(&machine).await?;
    let route = Route::to(&machine, "192.0.2.1".parse()?).await?;
    let outward = interfaces.iter().find(|interface| interface.name == route.interface).ok_or("the default route leaves through a listed interface")?;
    assert!(outward.routable_addresses().any(|address| Some(address) == route.source), "{interfaces:?} {route:?}");
    assert!(!BlockDevice::observe(&machine).await?.is_empty(), "a privileged container lists the disks of its host");

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    assert!(sysctl::reconcile(&machine, "example", &settings).await?);
    assert!(!sysctl::reconcile(&machine, "example", &settings).await?, "a second run changes nothing");
    assert!(sysctl::reconcile(&machine, "example", &BTreeMap::new()).await?);
    assert_eq!(machine.read(Path::new("/etc/sysctl.d/example.conf"), Privilege::Root).await?, None);
    Ok(())
}
