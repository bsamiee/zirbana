use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use serde_json::json;
use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_first_boot_is_waited_out_to_its_end_and_across_a_reboot() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &[u8] = br#"#!/bin/sh
        case " $* " in *' --wait '*) . "$HOME/waiting";; *) . "$HOME/status";; esac"#;
    const REBOOT: &str = "test ! -e booted || return 0; touch booted; sudo systemctl stop ssh.service
        sudo systemd-run --quiet sh -c 'sleep 1; systemctl start ssh.service'
        sudo kill -KILL $(grep -ls '[t]rial@notty' /proc/[0-9]*/cmdline | cut -d / -f 3)";
    let report = |status: &str, warnings: &[&str]| json!({ "status": status, "detail": "DataSourceNone", "errors": [], "recoverable_errors": { "WARNING": warnings } }).to_string();
    let done = format!("test -e booted && echo '{}' || echo '{}'", report("done", &[]), report("running", &[]));
    let (_container, client) = Container::start().await?;
    let mut machine = Machine::from(client);
    machine.place([(Path::new("/usr/local/bin/cloud-init"), Content::file(PROGRAM, 0o755))], Privilege::Root).await?;
    let mut booted = async |waiting: &str, status: &str, within| {
        machine.exec(shell(r#"rm -f booted; echo "$1" >waiting; echo "$2" >status"#, [waiting, status]), &[], Privilege::User).await?;
        cloud_init::wait(&mut machine, Duration::from_secs(within)).await
    };
    assert_eq!(booted("sleep 0.1; touch booted", &done, 20).await?, CloudInit::Complete);
    let degraded = format!("echo '{}'; exit 2", report("done", &["no data source"]));
    assert_eq!(booted("", &degraded, 20).await?, CloudInit::Degraded { detail: "WARNING: no data source".to_owned() });
    let failed = booted("", &format!("echo '{}'; exit 1", report("error", &[])), 20).await;
    assert_matches!(failed, Err(MachineError::Command { source, .. }) if source.diagnostic == "DataSourceNone", "an error without a list of errors still says where the boot stopped");
    assert_matches!(booted("sleep 60; touch booted", &done, 1).await, Err(MachineError::Timeout { .. }));
    assert_eq!(booted(REBOOT, &done, 40).await?, CloudInit::Complete);
    Ok(())
}
