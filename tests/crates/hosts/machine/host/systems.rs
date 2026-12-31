use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use rstest::rstest;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::docker::{self, Daemon, GROUP, Installation, Membership, RELEASE};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_bare_host_is_prepared_and_docker_leaves_it_again(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let within = Duration::from_mins(5);
    let (_container, client) = Container::on(system).await?;
    let (machine, receipt) = (Machine::from(client), Path::new("/var/lib/engine/docker"));
    machine.ensure_program("curl", "curl", within).await?;
    machine.root().exec(shell("mkdir /var/lib/docker /var/lib/containerd && mount -t tmpfs tmpfs /var/lib/docker && mount -t tmpfs tmpfs /var/lib/containerd")).await?;
    let machine = Installation::observe(&machine, GROUP).await?.prepare(machine, &RELEASE, receipt, within).await?;
    let prepared = Installation { release: Some(RELEASE), cli: true, daemon: Daemon::Answering, group: GROUP.to_owned(), membership: Membership::Effective };
    assert_eq!(Installation::observe(&machine, GROUP).await?, prepared);
    docker::remove(&machine, receipt, within).await?;
    let left = machine.root().observe::<()>([receipt]).await?;
    assert_eq!((Installation::observe(&machine, GROUP).await?.release, left), (None, BTreeMap::new()));
    Ok(())
}
