use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use rstest::rstest;
use serde_json::json;
use zirbana_compute::machines::{BootDisk, Request, Size};
use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::{Client, ClientConfig, SshError};
use zirbana_ssh_tests::{Container, Order};

use super::start;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn ordered(order: Order<'_>) -> Result<(Container, Client), Box<dyn Error>> {
    let size = Size::Named("small".to_owned());
    let (user, port) = (order.user, Some(order.port).filter(|port| port.get() != 22));
    Container::order(order, |public_key| Request { name: "web", size: &size, boot: BootDisk::default(), network: None, user, public_key, port, launch: &() }.user_data()).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_the_oldest_cloud_init("debian_12", "deploy", 2222)]
#[case::on_ubuntu("ubuntu_22_04", "deploy", 2222)]
#[case::where_systemd_holds_the_socket_of_ssh("ubuntu_24_04", "deploy", 2222)]
#[case::on_enterprise_linux("almalinux_9", "deploy", 2222)]
#[case::named_like_a_group_of_the_image("ubuntu_24_04", "staff", 22)]
#[case::as_root("debian_12", "root", 22)]
#[tokio::test]
async fn an_ordered_server_admits_its_declared_login_alone_and_keeps_its_host_key(#[case] system: &str, #[case] user: &str, #[case] port: u16) -> Result<(), Box<dyn Error>> {
    let (mut container, client) = ordered(Order { system, user, port: port.try_into()?, .. }).await?;
    let machine = Machine::from(client);
    assert_eq!(cloud_init::wait(&machine, Duration::from_mins(1)).await?, CloudInit::Complete);

    let login = machine.exec(["id", "--user", "--name"]).await?;
    let account = machine.root().exec(shell(r#"id --user --name; getent shadow "$1" | cut -d : -f 2 | cut -c 1"#).args([user])).await?;
    assert_eq!((str::from_utf8(&login)?, str::from_utf8(&account)?), (format!("{user}\n").as_str(), "root\n!\n"), "the login, then `sudo` without a question and a locked password");
    let root = Client::open(ClientConfig { user: "root".into(), ..container.options.clone() }).await;
    assert_eq!(matches!(root, Err(SshError::Login { .. })), user != "root", "{root:?}");

    let restarted = container.reboot().await?;
    assert_eq!(*restarted.host_key(), container.host_key);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn what_a_first_boot_could_not_do_is_an_error_in_the_words_of_cloud_init(#[values("debian_12", "ubuntu_24_04", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let (_container, client) = ordered(Order { system, user: "deploy", vendor_data: "#cloud-config\nruncmd: ['false']\n", .. }).await?;
    let ended = cloud_init::wait(&Machine::from(client), Duration::from_mins(1)).await;
    assert_matches!(&ended, Err(MachineError::Command { source, .. }) if source.diagnostic.contains("1 failures (runcmd)"), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_first_boot_is_waited_out_across_a_reboot_and_says_what_it_lacks() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &[u8] = br#"#!/bin/sh
        case " $* " in *' --wait '*) . "$HOME/waiting";; *) . "$HOME/status";; esac"#;
    const REBOOT: &str = "test ! -e booted || return 0; touch booted; sudo systemctl stop ssh.service
        sudo systemd-run --quiet sh -c 'sleep 1; systemctl start ssh.service'
        sudo kill -KILL $(grep -ls '[t]rial@notty' /proc/[0-9]*/cmdline | cut -d / -f 3)";
    let report = |status: &str, warnings: &[&str]| format!("echo '{}'", json!({ "status": status, "detail": "DataSourceNone", "errors": [], "recoverable_errors": { "WARNING": warnings } }));
    let earlier = [(1, "not run"), (2, "not started"), (3, "running")].map(|(turn, stage)| format!("{turn}) {};; ", report(stage, &[]))).concat();
    let (_container, machine) = start().await?;
    machine.root().place([(Path::new("/usr/local/bin/cloud-init"), Content::file(PROGRAM, 0o755))]).await?;
    let booted = async |waiting: &str, status: &str, within| {
        machine.current().await?.exec(shell(r#"rm -f booted; echo "$1" >waiting; echo "$2" >status"#).args([waiting, status])).await?;
        cloud_init::wait(&machine, Duration::from_secs(within)).await
    };
    let degraded = format!("case $(wc -c <asked) in {earlier}*) {}; exit 2;; esac", report("done", &["no data source"]));
    let ended = booted("printf . >>asked", &degraded, 20).await?;
    assert_eq!(ended, CloudInit::Degraded { detail: "WARNING: no data source".to_owned() }, "asked again while the boot is under way, in the words of old and new releases");
    let failed = booted("", &format!("{}; exit 1", report("error", &[])), 20).await;
    assert_matches!(failed, Err(MachineError::Command { source, .. }) if source.diagnostic == "DataSourceNone", "an error without a list of errors still says where the boot stopped");
    assert_matches!(booted("sleep 60", &report("running", &[]), 1).await, Err(MachineError::Timeout { .. }));
    assert_eq!(booted(REBOOT, &report("done", &[]), 40).await?, CloudInit::Complete);
    Ok(())
}
