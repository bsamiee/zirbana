#![feature(default_field_values)]

use core::error::Error;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;

use nonempty_collections::{NEVec, nev};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey};
use serde_json::json;
use zirbana_docker_tests::{Launch, Network, SystemContainer, Volume};
use zirbana_k3s::configuration::{Cluster, InvalidToken, Node, NodeName, ObjectStorage, Tokens};
use zirbana_k3s::membership::Topology;
use zirbana_k3s::release::{Release, Version};
use zirbana_k3s::{Members, Policy};
use zirbana_kubernetes::nodes::{Drain, Loss};
use zirbana_machine::Machine;
use zirbana_registry::PinnedImage;
use zirbana_ssh::authentication::public_key;
use zirbana_ssh::{Client, ClientConfig, host_keys::HostKeys};

// --- [VALUES] --------------------------------------------------------------------------

pub const OLDER: Version = Version { major: 1, minor: 36, patch: 8, revision: 1 };
pub const NEWER: Version = Version { major: 1, minor: 37, patch: 4, revision: 1 };

pub const MODULES: &str = r#"for module in br_netfilter wireguard; do test -d "/sys/module/$module" || ip link show "$module" 2>/dev/null || :; done"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Hosts {
    pub network: Network,
    pub machines: BTreeMap<NodeName, Machine>,
    systems: BTreeMap<NodeName, SystemContainer>,
    login: PrivateKey,
    releases: &'static [Version],
}

impl Hosts {
    pub async fn launch<const COUNT: usize>(names: [&str; COUNT], releases: &'static [Version]) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let mut hosts = Self { network: Network::create()?, machines: BTreeMap::new(), systems: BTreeMap::new(), login, releases };
        hosts.add(names).await?;
        Ok(hosts)
    }

    pub async fn add<const COUNT: usize>(&mut self, names: [&str; COUNT]) -> Result<(), Box<dyn Error + Send + Sync>> {
        let authorized_key = self.login.public_key().to_openssh()?;
        for system in SystemContainer::launch(&self.network, names.map(|hostname| Launch { hostname, authorized_key: &authorized_key, volume: Some(Volume::K3s), .. }))? {
            let name = NodeName::from(system.hostname.as_str());
            system.exec(&["bash", "-ec", MODULES], "")?;
            self.machines.insert(name.clone(), self.connect(&system).await?);
            self.systems.insert(name.clone(), system);
            self.provide_releases(&name.to_string())?;
        }
        Ok(())
    }

    pub async fn replace(&mut self, name: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.system(name)?.remove()?;
        self.add([name]).await
    }

    pub fn provide_releases(&self, name: &str) -> io::Result<()> {
        const RELEASES: &str = r#"
images=/var/lib/rancher/k3s/agent/images
mkdir -p "$images"
touch "$images/.cache.json"
for release; do
    folder=/srv/releases/$release
    mkdir -p "$folder"
    cd "$folder"
    ln -sf "$(find "/srv/clusters/$release" -name 'k3s*' ! -name '*images*')" .
    ln -sf "/srv/clusters/$release/"*images* "$images/$release.tar.zst"
    sha256sum k3s* >"sha256sum-$(dpkg --print-architecture).txt"
done"#;
        let releases = self.releases.iter().map(ToString::to_string).collect::<Vec<_>>();
        self.system(name)?.exec(&["bash", "-ec", RELEASES, "bash"].into_iter().chain(releases.iter().map(String::as_str)).collect::<Vec<_>>(), "").map(drop)
    }

    async fn connect(&self, system: &SystemContainer) -> Result<Machine, Box<dyn Error + Send + Sync>> {
        let host_key = system.exec(&["cut", "-d ", "-f1,2", "/etc/ssh/ssh_host_ed25519_key.pub"], "")?;
        let trust = HostKeys { keys: vec![public_key(&host_key)?], .. };
        let (timeout, keepalive) = (Duration::from_secs(5), Some(Duration::from_secs(3)));
        Ok(Client::open(ClientConfig { host: system.address.to_string().into(), user: "root".into(), auth: self.login.clone().into(), trust, timeout, keepalive, .. }).await?.into())
    }

    // --- [ACCESS]

    pub fn system(&self, name: &str) -> io::Result<&SystemContainer> { self.systems.get(&NodeName::from(name)).ok_or_else(|| io::Error::other(format!("no host `{name}`"))) }
    pub fn machine(&self, name: &str) -> io::Result<&Machine> { self.machines.get(&NodeName::from(name)).ok_or_else(|| io::Error::other(format!("no host `{name}`"))) }
    pub fn sh(&self, name: &str, script: &str) -> io::Result<String> { self.system(name)?.exec(&["bash", "-ec", script], "") }

    pub fn busybox(&self, name: &str) -> Result<PinnedImage, Box<dyn Error + Send + Sync>> {
        let images = self.sh(name, "k3s ctr --namespace=k8s.io images list --quiet 'name~=busybox@'")?;
        Ok(images.lines().next().ok_or("K3s brought no BusyBox")?.parse()?)
    }

    pub async fn kubeconfig(&self, server: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
        let (topology, policy) = (self.topology_without(&["metrics-server", "servicelb", "traefik"], &[server], NEWER, None)?, policy());
        converge(Members { topology: &topology, tokens: &tokens("first")?, machines: &self.machines, policy: &policy, .. }).await?;
        Ok(self.sh(server, "k3s kubectl config view --raw --output=json")?.replace("127.0.0.1", &self.system(server)?.address.to_string()))
    }

    // --- [DECLARATION]

    pub fn topology(&self, servers: &[&str], version: Version, snapshots: Option<&ObjectStorage>) -> Result<Topology, Box<dyn Error + Send + Sync>> {
        self.topology_without(&["local-storage", "metrics-server", "servicelb", "traefik"], servers, version, snapshots)
    }

    fn topology_without(&self, components: &[&str], servers: &[&str], version: Version, snapshots: Option<&ObjectStorage>) -> Result<Topology, Box<dyn Error + Send + Sync>> {
        const DOWNLOADS: &str = "file:///srv/releases";
        let nodes = servers.iter().map(|&name| Ok(Node { name: name.into(), addresses: nev![self.system(name)?.address.into()], .. })).collect::<io::Result<Vec<_>>>()?;
        let settings = [("disable".to_owned(), json!(components)), ("kube-controller-manager-arg".to_owned(), json!(["node-monitor-grace-period=15s", "node-monitor-period=2s"]))];
        let cluster = Cluster { pods: nev!["10.42.0.0/16".parse()?], services: nev!["10.43.0.0/16".parse()?], snapshots: snapshots.cloned(), settings: settings.into(), .. };
        Ok(Topology::new(cluster, Release { version, downloads: Cow::Borrowed(DOWNLOADS) }, NEVec::try_from_vec(nodes).ok_or("a cluster needs a server")?, Vec::new())?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn policy() -> Policy {
    let drain = Drain { within: Duration::from_mins(2), accepts: [Loss::LocalData].into() };
    Policy { answer: Duration::from_secs(10), start: Duration::from_mins(3), grace: Duration::from_secs(2), drain, .. }
}

pub fn tokens(declared: &str) -> Result<Tokens, InvalidToken> { Ok(Tokens { declared: declared.parse()?, .. }) }

pub async fn converge(members: Members<'_>) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (mut convergence, mut actions) = (members.converge(Duration::from_mins(5)), Vec::new());
    while let Some(action) = convergence.next().await?.map_err(|reason| format!("the cluster waits, as {reason}, after {actions:#?}"))? {
        actions.push(action.to_string());
    }
    Ok(())
}
