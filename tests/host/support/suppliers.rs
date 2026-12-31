use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use serde::Deserialize;
use tokio::task::spawn_blocking;
use zirbana::decoding::read;
use zirbana_docker_tests::{Launch, Network, Outage, SystemContainer, Volume};

use super::deployment::Deployment;

// --- [MODULES] -------------------------------------------------------------------------

mod digitalocean;
mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Change {
    Start,
    Stop,
    Cut,
}

#[derive(Debug, Clone)]
struct Servers<Id> {
    network: Network,
    options: Arc<[String]>,
    systems: Arc<Mutex<BTreeMap<Id, SystemContainer>>>,
}

impl<Id: Clone + Ord + Send + 'static> Servers<Id> {
    fn new<const MACHINES: usize>(shop: &Deployment<MACHINES>, systems: impl IntoIterator<Item = (Id, SystemContainer)>) -> Self {
        Self { network: shop.network.clone(), options: shop.options.as_slice().into(), systems: Arc::new(Mutex::new(systems.into_iter().collect())) }
    }

    fn get(&self, id: &Id) -> Option<SystemContainer> { self.systems.lock().get(id).cloned() }

    fn all(&self) -> BTreeMap<Id, SystemContainer> { self.systems.lock().clone() }

    async fn order(&self, id: Id, hostname: String, user_data: &str) -> Result<SystemContainer, Box<dyn Error + Send + Sync>> {
        const SIGN_IN: &str = r#"useradd --create-home --shell /bin/bash --password '*' "$1"
            echo "$1 ALL=(ALL) NOPASSWD:ALL" >"/etc/sudoers.d/$1"
            install -D --mode=600 --owner="$1" /dev/stdin "/home/$1/.ssh/authorized_keys""#;
        let UserData { users: [User { name: user, ssh_authorized_keys: [key] }] } = read(user_data.trim_start_matches("#cloud-config\n").as_bytes())?;
        let (network, options) = (self.network.clone(), Arc::clone(&self.options));
        let booting = spawn_blocking(move || {
            let system = SystemContainer::boot(&network, Launch { hostname: &hostname, authorized_key: "", options: &options, volume: Some(Volume::Images) })?;
            system.exec(&["sh", "-ec", SIGN_IN, "sh", &user], &key).inspect_err(|_| drop(system.remove()))?;
            Ok::<_, io::Error>(system)
        });
        let system = booting.await??;
        self.systems.lock().insert(id, system.clone());
        Ok(system)
    }

    async fn change(&self, id: &Id, change: Change) -> io::Result<()> {
        let system = self.get(id).ok_or(io::ErrorKind::NotFound)?;
        let changing = spawn_blocking(move || match change {
            Change::Start => system.power_on(),
            Change::Stop => system.stop(),
            Change::Cut => system.interrupt(Outage::PowerLoss).map(drop),
        });
        changing.await.map_err(io::Error::other)?
    }

    async fn readdress(&self, id: &Id) -> io::Result<()> {
        let (system, network) = (self.get(id).ok_or(io::ErrorKind::NotFound)?, self.network.clone());
        let system = spawn_blocking(move || system.readdressed(&network)).await.map_err(io::Error::other)??;
        self.systems.lock().insert(id.clone(), system);
        Ok(())
    }

    async fn remove(&self, id: &Id) -> io::Result<()> {
        let system = self.get(id).ok_or(io::ErrorKind::NotFound)?;
        spawn_blocking(move || system.remove()).await.map_err(io::Error::other)??;
        self.systems.lock().remove(id);
        Ok(())
    }

    async fn observe(&self) -> io::Result<Vec<(Id, SystemContainer, bool)>> {
        let systems = self.all();
        let observing = spawn_blocking(move || {
            let observed = systems.into_iter().map(|(id, system)| system.is_running().map(|is_running| (id, system, is_running)));
            observed.collect()
        });
        observing.await.map_err(io::Error::other)?
    }
}

#[derive(Deserialize)]
struct UserData {
    users: [User; 1],
}

#[derive(Deserialize)]
struct User {
    name: String,
    ssh_authorized_keys: [String; 1],
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::digitalocean::DigitalOcean;
pub(crate) use self::incus::Incus;
