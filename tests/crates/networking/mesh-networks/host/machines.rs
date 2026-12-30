use core::error::Error;
use core::net::Ipv4Addr;
use std::io;

use zirbana_docker_tests::{Network, SystemContainer};
use zirbana_machine::Machine;
use zirbana_ssh_tests::launch_systems;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Computer {
    pub(super) machine: Machine,
    pub(super) system: SystemContainer,
}

impl Computer {
    pub(super) async fn launch<const COUNT: usize>(hostnames: [&str; COUNT]) -> Result<[Self; COUNT], Box<dyn Error>> {
        let systems = launch_systems(&Network::create()?, hostnames, &[]).await?;
        Ok(systems.map(|(system, client)| Self { machine: client.into(), system }))
    }

    pub(super) fn hostname(&self) -> &str { &self.system.hostname }

    pub(super) fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["bash", "-ec", script], "") }

    pub(super) fn reaches(&self, address: Ipv4Addr) -> bool { self.sh(&format!("timeout 8 bash -c 'read -r banner </dev/tcp/{address}/22'")).is_ok() }
}
