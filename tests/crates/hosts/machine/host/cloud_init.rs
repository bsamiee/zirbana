use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::Privilege;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_first_boot_is_waited_out_to_its_end_and_across_a_reboot() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &[u8] = br#"#!/bin/sh
        case " $* " in *" --wait "*) . "$HOME/boot";; *) echo 'status: running';; esac
    "#;
    const REBOOT: &str = r#"
        mkdir rebooted 2>/dev/null || { echo 'status: done'; exit; }
        sudo systemctl stop ssh.service
        sudo systemd-run --quiet sh -c 'sleep 1; systemctl start ssh.service'
        kill -KILL "$PPID""#;
    let (_container, client) = Container::start().await?;
    let mut machine = Machine::from(client);
    assert_eq!(cloud_init::wait(&mut machine, Duration::from_secs(20)).await?, CloudInit::Absent);
    machine.write(Path::new("/usr/local/bin/cloud-init"), PROGRAM, 0o755, Privilege::Root).await?;
    let mut booted = async |boot: &str, within| {
        machine.write(Path::new("boot"), boot.as_bytes(), 0o644, Privilege::User).await?;
        cloud_init::wait(&mut machine, Duration::from_secs(within)).await
    };
    assert_eq!(booted("sleep 0.1; echo 'status: done'", 20).await?, CloudInit::Complete);
    let degraded = booted("echo 'status: done'; echo 'extended_status: degraded done' >&2; exit 2", 20).await?;
    assert_eq!(degraded, CloudInit::Degraded { detail: "status: done\nextended_status: degraded done\n".to_owned() });
    let failed = booted("echo 'status: error'; exit 1", 20).await;
    assert_matches!(failed, Err(MachineError::Command { source: CommandError { status: ExitStatus::Exited(1), stderr, .. }, .. }) if stderr == "status: error\n");
    assert_matches!(booted("sleep 60", 1).await, Err(MachineError::Timeout { .. }));
    assert_eq!(booted(REBOOT, 30).await?, CloudInit::Complete);
    assert_eq!(machine.exec(["echo", "back"], &[], Privilege::User).await?, b"back\n", "the machine keeps the connection made after the reboot");
    Ok(())
}
