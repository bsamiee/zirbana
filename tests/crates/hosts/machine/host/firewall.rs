use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;

use uuid::Uuid;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Content;
use zirbana_machine::firewall::{self, Change, Observation, Opening, Policy, Table};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn policy(machine: &Machine, port: u16) -> Result<Policy, Box<dyn Error>> {
    let (source, target) = machine.ssh_connection().await?.ok_or("the host has no SSH connection")?;
    let private = [None, NonZero::new(5432)].map(|port| Opening { source: source.ip().into(), address: target.ip(), port });
    Ok(Policy { ssh: NonZero::try_from(target.port())?, operators: [source.ip().into()].into(), public: [port].into(), private: private.into(), private_port: Some(8081) })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_boot_drops_the_ssh_exception_but_another_rule_with_its_comment_is_drift() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, owner) = (Machine::from(connection), Uuid::from_u128(1));
    let request = policy(&machine, 443).await?;
    let within = Duration::from_mins(2);
    firewall::reconcile(&machine, owner, Change::Set(&request), within).await?;
    let observed = async || {
        let installed = firewall::observe(&machine, owner).await?;
        Ok::<_, MachineError>(installed.map(|Observation { boot_unit, table, .. }| (boot_unit, table)))
    };
    let installed = observed().await?;
    let unit = concat!(env!("CARGO_PKG_NAME"), ".service");
    machine.exec(["systemctl", "restart", unit], &[], Privilege::Root).await?;
    let booted = observed().await?;
    let units = Path::new("/etc/systemd/system");
    machine.place([(units.join("multi-user.target.wants").join(unit), Content::Absent)], Privilege::Root).await?;
    machine.exec(["systemctl", "add-wants", "rescue.target", unit], &[], Privilege::Root).await?;
    let rescue_only = observed().await?;
    firewall::reconcile(&machine, owner, Change::Open(&request), within).await?;
    assert_eq!((rescue_only, observed().await?), (Some((false, Table::Current)), installed), "rescue mode does not start the firewall on a normal boot");
    let override_file = units.join(format!("{unit}.d/replace.conf"));
    machine.place([(override_file.as_path(), Content::file(b"[Service]\nExecStart=\nExecStart=/usr/bin/true\n", 0o644))], Privilege::Root).await?;
    machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await?;
    let overridden = observed().await?;
    let changed = concat!("insert rule inet ", env!("CARGO_PKG_NAME"), " input tcp dport 443 drop comment \"applying SSH session\"\n");
    machine.exec(["nft", "--file", "-"], changed.as_bytes(), Privilege::Root).await?;
    assert_eq!(
        [installed, booted, overridden, observed().await?],
        [(true, Table::Current), (true, Table::Current), (false, Table::Current), (false, Table::Changed)].map(Some),
        "boot service overrides and live rule changes must be independent"
    );
    machine.exec(shell(r#"rm -- "$(command -v nft)""#, [""; 0]), &[], Privilege::Root).await?;
    assert_matches!(firewall::observe(&machine, owner).await, Err(MachineError::Command { .. }), "without nft the managed table cannot be read");
    Ok(())
}

#[tokio::test]
async fn a_concurrent_rule_cannot_be_adopted_as_the_installed_policy() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, owner, within) = (Machine::from(connection), Uuid::from_u128(1), Duration::from_mins(2));
    let request = policy(&machine, 443).await?;
    firewall::reconcile(&machine, owner, Change::Set(&request), within).await?;
    let writer = concat!(
        r#"#!/bin/sh
            /usr/sbin/nft "$@" || exit
            test "$*" = "--file -" && test /proc/self/ns/net -ef /proc/1/ns/net || exit 0
            exec /usr/sbin/nft insert rule inet "#,
        env!("CARGO_PKG_NAME"),
        " input tcp dport 443 drop\n"
    );
    machine.place([(Path::new("/usr/local/bin/nft"), Content::file(writer, 0o755))], Privilege::Root).await?;
    let changed = firewall::reconcile(&machine, owner, Change::Set(&request), within).await;
    let observed = firewall::observe(&machine, owner).await?;
    assert_matches!(changed, Err(MachineError::Failed { .. }), "another writer changed the table before reconciliation finished");
    assert_eq!(observed.map(|observed| observed.table), Some(Table::Changed), "the injected drop must remain visible as drift");
    Ok(())
}

#[tokio::test]
async fn a_partial_removal_keeps_its_owner_until_systemd_reloads() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, owner, within) = (Machine::from(connection), Uuid::from_u128(1), Duration::from_mins(2));
    let request = policy(&machine, 443).await?;
    firewall::reconcile(&machine, owner, Change::Set(&request), within).await?;
    let systemctl = Path::new("/usr/local/bin/systemctl");
    machine.place([(systemctl, Content::file(b"#!/bin/sh\ntest \"$1\" != daemon-reload && exec /usr/bin/systemctl \"$@\"\n", 0o755))], Privilege::Root).await?;
    assert_matches!(firewall::reconcile(&machine, owner, Change::Remove, within).await, Err(MachineError::Command { .. }), "the reload failed");
    machine.place([(systemctl, Content::Absent)], Privilege::Root).await?;
    let interrupted = firewall::observe(&machine, owner).await?;
    let unit = concat!(env!("CARGO_PKG_NAME"), ".service");
    let units = Path::new("/etc/systemd/system");
    let wants = units.join("multi-user.target.wants");
    machine.place([(wants.join(unit), Content::Link(units.join(unit)))], Privilege::Root).await?;
    let withdrawn = firewall::reconcile(&machine, owner, Change::Remove, within).await?;
    let retired = firewall::observe(&machine, owner).await?;
    let links = machine.read_folders([wants.as_path()], unit, Privilege::Root).await?;
    assert_eq!(links.get(&wants.join(unit)), None, "a restored unit must not start after its last owner has left");
    let interrupted = interrupted.map(|Observation { policies, boot_unit, table, .. }| (policies, boot_unit, table));
    assert_eq!(interrupted, Some(([request].into(), false, Table::Missing)), "the failed withdrawal lost its retry identity");
    assert_eq!((withdrawn, retired), ([].into(), None), "the retry must finish withdrawing the last policy");
    Ok(())
}

#[tokio::test]
async fn losing_the_policy_file_does_not_let_one_owner_withdraw_everyones_rules() -> Result<(), Box<dyn Error>> {
    const REFUSES_LIVE_RULES: &str = r#"#!/bin/sh
        test "$*" = "--file -" && test /proc/self/ns/net -ef /proc/1/ns/net && exit 1
        exec /usr/sbin/nft "$@""#;
    let (_container, connection) = Container::start().await?;
    let (machine, within) = (Machine::from(connection), Duration::from_mins(2));
    let [first, second] = [1, 2].map(Uuid::from_u128);
    let policies = async |owner| Ok::<_, MachineError>(firewall::observe(&machine, owner).await?.map(|observed| observed.policies));
    let old = policy(&machine, 80).await?;
    let [new, neighbor] = [443, 8443].map(|port| Policy { public: [port].into(), ..old.clone() });
    firewall::reconcile(&machine, first, Change::Set(&old), within).await?;
    let nft = Path::new("/usr/local/bin/nft");
    machine.place([(nft, Content::file(REFUSES_LIVE_RULES, 0o755))], Privilege::Root).await?;
    assert_matches!(firewall::reconcile(&machine, first, Change::Set(&new), within).await, Err(MachineError::Command { .. }));
    machine.place([(nft, Content::Absent)], Privilege::Root).await?;
    firewall::reconcile(&machine, second, Change::Set(&neighbor), within).await?;
    assert_eq!(policies(first).await?, Some([old.clone()].into()), "the neighbor must not publish a policy the host never took");
    let opened = firewall::reconcile(&machine, first, Change::Open(&new), within).await?;
    let settled = firewall::reconcile(&machine, first, Change::Set(&new), within).await?;
    assert_eq!((opened, settled), ([old, new.clone()].into(), [new].into()), "record each phase of the deployment for the selected owner");
    assert_eq!(policies(second).await?, Some([neighbor].into()), "the neighboring project still owns its rule");
    let rules = Path::new("/etc/nftables.d").join(env!("CARGO_PKG_NAME")).with_extension("nft");
    let previous = machine.read(&rules, Privilege::Root).await?.ok_or("the shared firewall has no boot rules")?;
    machine.place([(rules.with_extension("json"), Content::Absent)], Privilege::Root).await?;
    assert_matches!(firewall::observe(&machine, first).await, Err(MachineError::Malformed { .. }), "the surviving rules cannot be attributed");
    assert_matches!(firewall::reconcile(&machine, first, Change::Remove, within).await, Err(MachineError::Malformed { .. }), "the neighboring owner could lose its rules");
    assert_eq!(machine.read(&rules, Privilege::Root).await?, Some(previous), "the combined boot policy must survive a missing owner file");
    Ok(())
}
