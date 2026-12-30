use core::iter;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicU32, Ordering};
use std::path::PathBuf;
use std::sync::Arc;
use std::{env, io};

use ipnet::Ipv4Net;
use itertools::Itertools;
use tempfile::TempDir;
use uuid::Uuid;

use crate::reaper::{docker, unique_name};

// --- [VALUES] --------------------------------------------------------------------------

const DOCKER_SOCKET: &str = "docker.sock";

const ENGINE_SOCKET: &str = "engine.sock";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[derive(Debug, Clone)]
pub struct Network {
    name: Arc<str>,
    subnet: Ipv4Net,
    assigned: Arc<AtomicU32>,
}

impl Network {
    pub fn create() -> io::Result<Self> { Self::numbered(10) }

    pub fn public() -> io::Result<Self> { Self::numbered(11) }

    fn numbered(first: u8) -> io::Result<Self> {
        let name = unique_name("network")?;
        let create = || {
            let [second, third, ..] = *Uuid::new_v4().as_bytes();
            let subnet = Ipv4Net::new_assert(Ipv4Addr::new(first, second | 0x80, third, 0), 24);
            docker(&["network", "create", "--label=zirbana-tests", "--subnet", &subnet.to_string(), &name], "").map(|_| subnet)
        };
        let subnet = create().or_else(|_| create())?;
        Ok(Self { name: name.into(), subnet, assigned: Arc::new(AtomicU32::new(1)) })
    }

    pub fn open(name: &str) -> io::Result<Self> {
        let subnet = docker(&["network", "inspect", "--format", "{{(index .IPAM.Config 0).Subnet}}", name], "")?.parse::<Ipv4Net>().map_err(io::Error::other)?;
        let (quarter, (random, ..)) = (subnet.hostmask().to_bits() / 4, Uuid::new_v4().as_fields());
        Ok(Self { name: name.into(), subnet, assigned: Arc::new(AtomicU32::new(quarter + random % (2 * quarter))) })
    }

    #[must_use]
    pub const fn subnet(&self) -> Ipv4Net { self.subnet }

    #[must_use]
    pub fn gateway(&self) -> Ipv4Addr { self.address(1) }

    #[must_use]
    pub fn place(&self) -> (Ipv4Addr, [String; 2]) {
        let address = self.next_address();
        (address, [format!("--network={}", self.name), format!("--ip={address}")])
    }

    pub fn join(&self, container: &str) -> io::Result<Endpoint> {
        let address = self.next_address();
        docker(&["network", "connect", "--ip", &address.to_string(), &self.name, container], "")?;
        Ok(Endpoint { address, network: Arc::clone(&self.name), container: container.to_owned() })
    }

    fn next_address(&self) -> Ipv4Addr { self.address(self.assigned.fetch_add(1, Ordering::Relaxed) + 1) }

    fn address(&self, host: u32) -> Ipv4Addr { Ipv4Addr::from_bits(self.subnet.network().to_bits() + host) }
}

#[must_use]
#[derive(Debug)]
pub struct Endpoint {
    pub address: Ipv4Addr,
    network: Arc<str>,
    container: String,
}

impl Drop for Endpoint {
    fn drop(&mut self) { drop(docker(&["network", "disconnect", "--force", &self.network, &self.container], "")); }
}

// --- [SYSTEMS]

#[derive(Debug, Clone, Copy)]
pub struct Launch<'case> {
    pub hostname: &'case str,
    pub authorized_key: &'case str,
    pub options: &'case [String] = &[],
}

#[derive(Debug, Clone)]
pub struct SystemContainer {
    pub hostname: String,
    pub container: String,
    pub address: Ipv4Addr,
    network: Arc<str>,
    placeholder: Arc<str>,
    sockets: Arc<TempDir>,
}

impl SystemContainer {
    pub fn launch<const COUNT: usize>(network: &Network, systems: [Launch<'_>; COUNT]) -> io::Result<[Self; COUNT]> {
        let booting = systems.try_map(|system| Self::boot(network, system))?;
        booting.iter().try_for_each(Self::wait_running)?;
        Ok(booting)
    }

    pub fn boot(network: &Network, Launch { hostname, authorized_key, options }: Launch<'_>) -> io::Result<Self> {
        const OPTIONS: [&str; 6] = ["--privileged", "--cgroupns=private", "--restart=unless-stopped", "--tmpfs=/run", "--tmpfs=/run/lock", "--env=container=docker"];
        const DISKS: [&str; 3] = ["--volume=/var/lib/containerd", "--volume=/var/lib/docker", "--volume=/var/lib/rancher"];
        const PREPARED: [(&str, &str); 2] = [("ZIRBANA_TESTS_IMAGES", "/srv/images"), ("ZIRBANA_TESTS_CLUSTERS", "/srv/clusters")];
        let image = env::var("ZIRBANA_TESTS_MACHINE").map_err(|_| io::Error::other("no machine is prepared. `cargo nextest run --profile host` prepares the machines of a run"))?;
        let prepared = PREPARED.into_iter().filter_map(|(name, path)| Some(format!("--volume={}:{path}:ro", env::var(name).ok()?))).collect::<Vec<_>>();
        let (name, (address, placement), sockets) = (unique_name(hostname)?, network.place(), TempDir::new_in("/tmp")?);
        fs_err::os::unix::fs::symlink(ENGINE_SOCKET, sockets.path().join(DOCKER_SOCKET))?;
        let identity = [format!("--name={name}"), format!("--hostname={hostname}"), format!("--env=AUTHORIZED_KEY={authorized_key}"), format!("--volume={}:/srv/docker", sockets.path().display())];
        let options = iter::chain(OPTIONS, DISKS).chain(identity.iter().chain(&prepared).chain(&placement).chain(options).map(String::as_str));
        docker(&["run", "--detach"].into_iter().chain(options).chain([image.as_str()]).collect::<Vec<_>>(), "")?;
        Ok(Self { hostname: hostname.to_owned(), container: name, address, network: Arc::clone(&network.name), placeholder: unique_name("silent")?.into(), sockets: sockets.into() })
    }

    pub fn remove(&self) -> io::Result<()> { docker(&["rm", "--force", "--volumes", &self.container, &self.placeholder], "").map(drop) }

    pub fn wait_running(&self) -> io::Result<()> {
        const RUNNING: &str = r#"
            timeout 30 sh -c 'until [ -S /run/systemd/private ]; do sleep 0.02; done'
            timeout 60 systemctl is-system-running --wait >&2 && exit
            systemctl list-jobs --no-pager >&2
            for unit in $(systemctl list-units --failed --plain --no-legend | cut -d ' ' -f 1); do journalctl --no-pager --boot --lines 20 --unit "$unit" >&2; done
            exit 1"#;
        self.exec(&["sh", "-c", RUNNING], "").map(drop)
    }

    pub fn exec(&self, command: &[&str], input: &str) -> io::Result<String> { docker(&[&["exec", "--interactive", self.container.as_str()], command].concat(), input) }

    // --- [DOCKER]

    #[must_use]
    pub fn engine_socket(&self) -> PathBuf { self.sockets.path().join(ENGINE_SOCKET) }

    #[must_use]
    pub fn docker_socket(&self) -> PathBuf { self.sockets.path().join(DOCKER_SOCKET) }

    // --- [ADDRESSES]

    pub fn readdressed(self, network: &Network) -> io::Result<Self> {
        let address = network.next_address();
        docker(&["network", "disconnect", "--force", &self.network, &self.container], "")?;
        docker(&["network", "connect", "--ip", &address.to_string(), &self.network, &self.container], "")?;
        Ok(Self { address, ..self })
    }

    // --- [POWER]

    pub fn is_running(&self) -> io::Result<bool> { docker(&["container", "inspect", "--format", "{{.State.Running}}", &self.container], "").map(|answer| answer == "true") }

    pub fn power_on(&self) -> io::Result<()> {
        docker(&["rm", "--force", &self.placeholder], "")?;
        docker(&["start", &self.container], "").map(drop)
    }

    pub fn start(&self) -> io::Result<()> { self.power_on().and_then(|()| self.wait_running()) }

    pub fn stop(&self) -> io::Result<()> { self.silenced(&["stop", "--timeout=60", &self.container]) }

    fn silenced(&self, end: &[&str]) -> io::Result<()> {
        const SILENCE: &str = "table inet silence { chain incoming { type filter hook prerouting priority raw; policy drop; }; }";
        let image = docker(&["container", "inspect", "--format", "{{.Config.Image}}", &self.container], "")?;
        docker(&["rm", "--force", &self.placeholder], "")?;
        docker(&["run", "--detach", "--cap-add=NET_ADMIN", "--network=none", "--name", &self.placeholder, "--entrypoint=tail", &image, "-f", "/dev/null"], "")?;
        docker(&["exec", &self.placeholder, "nft", SILENCE], "")?;
        docker(&["network", "disconnect", "none", &self.placeholder], "")?;
        docker(end, "")?;
        docker(&["network", "connect", "--ip", &self.address.to_string(), &self.network, &self.placeholder], "").map(drop)
    }

    pub fn reboot(&self) -> io::Result<()> {
        docker(&["restart", "--timeout=60", &self.container], "")?;
        self.wait_running()
    }

    pub fn interrupt(&self, outage: Outage) -> io::Result<Interruption> {
        const PARTITION: &str = r#"mkdir -p /etc/partitions && cat >"/etc/partitions/$1" && nft --file "/etc/partitions/$1""#;
        let table = format!("partition_{}", Uuid::new_v4().simple());
        let (begun, end) = match outage {
            Outage::PowerLoss => (self.silenced(&["kill", &self.container]), End::Start),
            Outage::Freeze => (docker(&["pause", &self.container], "").map(drop), End::Thaw),
            Outage::Partition(peers) => (self.exec(&["sh", "-ec", PARTITION, "sh", &table], &partition(&table, &peers)).map(drop), End::Rejoin { table }),
        };
        begun.map(|()| Interruption { system: self.clone(), end })
    }
}

#[derive(Debug, Clone)]
pub enum Outage {
    PowerLoss,
    Freeze,
    Partition(Vec<Ipv4Net>),
}

#[derive(Debug)]
enum End {
    Start,
    Thaw,
    Rejoin { table: String },
}

#[must_use]
#[derive(Debug)]
pub struct Interruption {
    system: SystemContainer,
    end: End,
}

impl Interruption {
    pub fn end(self) -> io::Result<()> {
        let Self { system, end } = self;
        match end {
            End::Start => system.start(),
            End::Thaw => docker(&["unpause", &system.container], "").map(drop),
            End::Rejoin { table } => system.exec(&["sh", "-ec", r#"rm "/etc/partitions/$1" && nft destroy table inet "$1""#, "sh", &table], "").map(drop),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn mount_disk(container: &str, disk: &str, path: &str) -> io::Result<()> {
    const MOUNT: &str = r#"
        for index in $(seq 0 255); do test -b "/dev/loop$index" || mknod "/dev/loop$index" b 7 "$index"; done
        timeout 30 sh -c 'while losetup --associated "$0" | grep -q .; do sleep 0.1; done' "$1"
        mkdir -p "$2"
        mount -o loop "$1" "$2""#;
    docker(&["exec", container, "sh", "-ec", MOUNT, "sh", disk, path], "").map(drop)
}

fn partition(table: &str, peers: &[Ipv4Net]) -> String {
    let drops = |field: &str| peers.iter().map(|peer| format!("ip {field} {peer} drop;")).join(" ");
    format!(
        "table inet {table} {{
            chain incoming {{ type filter hook prerouting priority raw; {} }}
            chain outgoing {{ type filter hook postrouting priority 300; {} }}
        }}",
        drops("saddr"),
        drops("daddr")
    )
}
