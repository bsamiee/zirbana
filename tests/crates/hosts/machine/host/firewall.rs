use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use uuid::Uuid;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::firewall::{self, Change, Firewall};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn policy(machine: &Machine, port: u16) -> Result<Firewall, Box<dyn Error>> {
    let (source, target) = machine.ssh_connection().await?.ok_or("the host has no SSH connection")?;
    Ok(Firewall {
        ssh: NonZero::try_from(target.port())?,
        operators: [source.ip().into()].into(),
        public: [port].into(),
        private: BTreeSet::default(),
        private_addresses: BTreeSet::default(),
        private_port: None,
    })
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
        let seen = firewall::observe(&machine, owner).await?;
        Ok::<_, MachineError>((seen.boot_unit?, seen.live?.and_then(|rules| rules.matches)))
    };
    let installed = observed().await?;
    let table = env!("CARGO_PKG_NAME").replace('-', "_");
    let unit = format!("{table}.service");
    machine.exec(["systemctl", "restart", &unit], &[], Privilege::Root).await?;
    let booted = observed().await?;
    let units = Path::new("/etc/systemd/system");
    machine.remove(&units.join("multi-user.target.wants").join(&unit), Privilege::Root).await?;
    machine.exec(["systemctl", "add-wants", "rescue.target", &unit], &[], Privilege::Root).await?;
    let rescue_only = observed().await?;
    firewall::reconcile(&machine, owner, Change::Open(&request), within).await?;
    assert_eq!((rescue_only, observed().await?), ((false, Some(true)), installed), "rescue mode does not start the firewall on a normal boot");
    let override_file = units.join(format!("{unit}.d/replace.conf"));
    machine.write(&override_file, b"[Service]\nExecStart=\nExecStart=/usr/bin/true\n", 0o644, Privilege::Root).await?;
    machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await?;
    let overridden = observed().await?;
    let changed = format!("insert rule inet {table} input tcp dport 443 drop comment \"applying SSH session\"\n");
    machine.exec(["nft", "--file", "-"], changed.as_bytes(), Privilege::Root).await?;
    assert_eq!(
        [installed, booted, overridden, observed().await?],
        [(true, Some(true)), (true, Some(true)), (false, Some(true)), (false, Some(false))],
        "boot service overrides and live rule changes must be independent"
    );
    machine.exec(shell(r#"rm -- "$(command -v nft)""#, [""; 0]), &[], Privilege::Root).await?;
    assert_matches!(firewall::observe(&machine, owner).await?.live, Err(MachineError::Command { .. }), "without nft the managed table cannot be read");
    Ok(())
}

#[tokio::test]
async fn a_concurrent_rule_cannot_be_adopted_as_the_installed_policy() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, owner, within) = (Machine::from(connection), Uuid::from_u128(1), Duration::from_mins(2));
    let request = policy(&machine, 443).await?;
    firewall::reconcile(&machine, owner, Change::Set(&request), within).await?;
    let table = env!("CARGO_PKG_NAME").replace('-', "_");
    let writer = format!(
        r#"#!/bin/sh
            /usr/sbin/nft "$@" || exit
            test "$*" = "--file -" && test /proc/self/ns/net -ef /proc/1/ns/net || exit 0
            exec /usr/sbin/nft insert rule inet {table} input tcp dport 443 drop"#
    );
    machine.write(Path::new("/usr/local/bin/nft"), writer.as_bytes(), 0o755, Privilege::Root).await?;
    let changed = firewall::reconcile(&machine, owner, Change::Set(&request), within).await;
    let observed = firewall::observe(&machine, owner).await?;
    assert_matches!(changed, Err(MachineError::Failed { .. }), "another writer changed the table before reconciliation finished");
    assert_eq!(observed.live?.and_then(|rules| rules.matches), Some(false), "the injected drop must remain visible as drift");
    Ok(())
}

#[tokio::test]
async fn a_partial_removal_keeps_its_owner_until_systemd_reloads() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, owner, within) = (Machine::from(connection), Uuid::from_u128(1), Duration::from_mins(2));
    let request = policy(&machine, 443).await?;
    firewall::reconcile(&machine, owner, Change::Set(&request), within).await?;
    let systemctl = Path::new("/usr/local/bin/systemctl");
    machine.write(systemctl, b"#!/bin/sh\ntest \"$1\" != daemon-reload && exec /usr/bin/systemctl \"$@\"\n", 0o755, Privilege::Root).await?;
    assert_matches!(firewall::reconcile(&machine, owner, Change::Remove, within).await, Err(MachineError::Command { .. }), "the reload failed");
    machine.remove(systemctl, Privilege::Root).await?;
    let interrupted = firewall::observe(&machine, owner).await?;
    let unit = format!("{}.service", env!("CARGO_PKG_NAME").replace('-', "_"));
    let units = Path::new("/etc/systemd/system");
    let wants = units.join("multi-user.target.wants");
    machine.link(&units.join(&unit), &wants.join(&unit), Privilege::Root).await?;
    let withdrawn = firewall::reconcile(&machine, owner, Change::Remove, within).await?;
    let retired = firewall::observe(&machine, owner).await?;
    let links = machine.read_folders([wants.as_path()], &unit, Privilege::Root).await?;
    assert_eq!(links.get(&wants.join(&unit)), None, "a restored unit must not start after its last owner has left");
    assert_eq!(interrupted.policy, [request].into(), "the failed withdrawal lost its retry identity");
    assert_eq!((interrupted.persistent_rules, withdrawn, retired.policy, retired.live?.is_some()), (false, [].into(), [].into(), false), "the retry must finish withdrawing the last policy");
    Ok(())
}

#[tokio::test]
async fn losing_the_policy_file_does_not_let_one_owner_withdraw_everyones_rules() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::start().await?;
    let (machine, within) = (Machine::from(connection), Duration::from_mins(2));
    let [first, second] = [1, 2].map(Uuid::from_u128);
    let old = policy(&machine, 80).await?;
    let [new, neighbor] = [443, 8443].map(|port| Firewall { public: [port].into(), ..old.clone() });
    firewall::reconcile(&machine, first, Change::Set(&old), within).await?;
    let unshare = Path::new("/usr/local/bin/unshare");
    machine.write(unshare, b"#!/bin/sh\nexit 1\n", 0o755, Privilege::Root).await?;
    assert_matches!(firewall::reconcile(&machine, first, Change::Set(&new), within).await, Err(MachineError::Command { .. }));
    machine.remove(unshare, Privilege::Root).await?;
    firewall::reconcile(&machine, second, Change::Set(&neighbor), within).await?;
    assert_eq!(firewall::observe(&machine, first).await?.policy, [old.clone()].into(), "the neighbor must not publish a policy that failed in the private namespace");
    let opened = firewall::reconcile(&machine, first, Change::Open(&new), within).await?;
    let settled = firewall::reconcile(&machine, first, Change::Set(&new), within).await?;
    assert_eq!((opened, settled), ([old, new.clone()].into(), [new].into()), "record each phase of the deployment for the selected owner");
    assert_eq!(firewall::observe(&machine, second).await?.policy, [neighbor].into(), "the neighboring project still owns its rule");
    let rules = Path::new("/etc/nftables.d").join(env!("CARGO_PKG_NAME").replace('-', "_")).with_extension("nft");
    let previous = machine.read(&rules, Privilege::Root).await?.ok_or("the shared firewall has no boot rules")?;
    machine.remove(&rules.with_extension("json"), Privilege::Root).await?;
    assert_matches!(firewall::observe(&machine, first).await, Err(MachineError::Malformed { .. }), "the surviving rules cannot be attributed");
    assert_matches!(firewall::reconcile(&machine, first, Change::Remove, within).await, Err(MachineError::Malformed { .. }), "the neighboring owner could lose its rules");
    assert_eq!(machine.read(&rules, Privilege::Root).await?, Some(previous), "the combined boot policy must survive a missing owner file");
    Ok(())
}
