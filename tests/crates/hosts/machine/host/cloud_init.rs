use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_first_boot_is_waited_out_to_its_end_and_across_a_reboot() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &[u8] = br#"#!/bin/sh
        case " $* " in *' --wait '*) . "$HOME/waiting";; *) . "$HOME/stated";; esac"#;
    const REBOOT: &str = "test ! -e booted || return 0; touch booted; sudo systemctl stop ssh.service
        sudo systemd-run --quiet sh -c 'sleep 1; systemctl start ssh.service'
        sudo kill -KILL $(grep -ls '[t]rial@notty' /proc/[0-9]*/cmdline | cut -d / -f 3)";
    const DONE: &str = "test -e booted && echo 'status: done' || echo 'status: running'";
    let (_container, client) = Container::start().await?;
    let mut machine = Machine::from(client);
    machine.write(Path::new("/usr/local/bin/cloud-init"), PROGRAM, 0o755, Privilege::Root).await?;
    let mut booted = async |waiting: &str, stated: &str, within| {
        machine.exec(shell(r#"rm -f booted; echo "$1" >waiting; echo "$2" >stated"#, [waiting, stated]), &[], Privilege::User).await?;
        cloud_init::wait(&mut machine, Duration::from_secs(within)).await
    };
    assert_eq!(booted("sleep 0.1; touch booted", DONE, 20).await?, CloudInit::Complete);
    assert_eq!(booted("", "echo 'status: done, degraded'; exit 2", 20).await?, CloudInit::Degraded { detail: "status: done, degraded".to_owned() });
    assert_matches!(booted("", "echo 'status: error'; exit 1", 20).await, Err(MachineError::Command { .. }));
    assert_matches!(booted("sleep 60; touch booted", DONE, 1).await, Err(MachineError::Timeout { .. }));
    assert_eq!(booted(REBOOT, DONE, 40).await?, CloudInit::Complete);
    Ok(())
}
