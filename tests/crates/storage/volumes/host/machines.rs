use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use std::io;

use zirbana_docker_tests::{Network, SystemContainer, mount_disk, unique_name};
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::launch_systems;
use zirbana_volumes::Export;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WITHIN: Duration = Duration::from_mins(2);

pub(super) const MOUNTPOINT: &str = "/mnt/shared";

const DISKS: &str = "/srv/disks";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Computer {
    pub(super) machine: Machine,
    pub(super) system: SystemContainer,
}

impl Computer {
    pub(super) const fn address(&self) -> IpAddr { IpAddr::V4(self.system.address) }

    pub(super) fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["sh", "-ec", script], "") }

    // --- [DISKS]

    pub(super) async fn format(&self, disk: &str) -> Result<(), Box<dyn Error>> {
        self.machine.ensure_program("mkfs.ext4", "e2fsprogs", WITHIN).await?;
        self.sh(&format!("truncate -s 64M {DISKS}/{disk} && mkfs.ext4 -q {DISKS}/{disk}"))?;
        self.attach(disk)?;
        Ok(())
    }

    pub(super) fn attach(&self, disk: &str) -> io::Result<()> {
        mount_disk(&self.system.container, &format!("{DISKS}/{disk}"), &format!("/mnt/{disk}"))?;
        self.sh(&format!("mkdir -p /mnt/{disk}/files")).map(drop)
    }

    // --- [MOUNTS]

    pub(super) async fn mount(&self, export: &Export) -> Result<(), MachineError> {
        const MOUNT: &str = r#"mkdir -p "$3" && exec timeout 20 mount -t nfs4 -o "$1" "$2" "$3""#;
        let options = export.options(const { NonZero::new(4).unwrap() }).collect::<Vec<_>>().join(",");
        self.machine.exec(shell(MOUNT).args([options, export.source().to_string(), MOUNTPOINT.to_owned()])).await.map(drop)
    }

    pub(super) fn unmount(&self) -> io::Result<String> { self.sh("umount --all --force --lazy --types nfs4") }
}

pub(super) struct Computers<const COUNT: usize> {
    pub(super) all: [Computer; COUNT],
    pub(super) network: Network,
}

impl<const COUNT: usize> Computers<COUNT> {
    pub(super) async fn launch(hostnames: [&str; COUNT]) -> Result<Self, Box<dyn Error>> {
        const ROOT: &str = "--volume=/system";
        let (network, disks) = (Network::create()?, format!("--volume={}:{DISKS}", unique_name("disks")?));
        let systems = launch_systems(&network, hostnames, &[disks, ROOT.to_owned()]).await?;
        Ok(Self { all: systems.map(|(system, client)| Computer { machine: client.into(), system }), network })
    }

    pub(super) fn service_address(&self) -> Result<Ipv4Addr, Box<dyn Error>> { Ok(self.network.subnet().hosts().next_back().ok_or("the network has no addresses")?) }
}

impl<const COUNT: usize> Drop for Computers<COUNT> {
    fn drop(&mut self) {
        self.all.iter().for_each(|computer| drop(computer.unmount()));
        self.all.iter().for_each(|computer| drop(computer.sh("systemctl stop nfs-server")));
    }
}
