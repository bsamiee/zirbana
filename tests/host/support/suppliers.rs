use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use serde::Deserialize;
use serde_json::Value;
use zirbana::decoding::read;
use zirbana_accounts_tests::Shelf;
use zirbana_docker_tests::{Launch, Network, SystemContainer, Volume};

use super::deployment::Deployment;
use super::machines::unblocked;

// --- [MODULES] -------------------------------------------------------------------------

mod digitalocean;
mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Servers {
    network: Network,
    options: Arc<[String]>,
    systems: Arc<Mutex<BTreeMap<String, SystemContainer>>>,
}

impl Servers {
    fn new<const MACHINES: usize>(shop: &Deployment<MACHINES>, systems: impl IntoIterator<Item = (String, SystemContainer)>) -> Self {
        Self { network: shop.network.clone(), options: shop.options.as_slice().into(), systems: Arc::new(Mutex::new(systems.into_iter().collect())) }
    }

    fn all(&self) -> BTreeMap<String, SystemContainer> { self.systems.lock().clone() }

    fn get(&self, id: &str) -> io::Result<SystemContainer> { self.systems.lock().get(id).cloned().ok_or_else(|| io::ErrorKind::NotFound.into()) }

    async fn order(&self, id: String, hostname: String, user_data: &str) -> Result<SystemContainer, Box<dyn Error + Send + Sync>> {
        const SIGN_IN: &str = r#"useradd --create-home --shell /bin/bash --password '*' "$1"
            echo "$1 ALL=(ALL) NOPASSWD:ALL" >"/etc/sudoers.d/$1"
            install -D --mode=600 --owner="$1" /dev/stdin "/home/$1/.ssh/authorized_keys"
            install -D --mode=600 "/home/$1/.ssh/authorized_keys" /root/.ssh/authorized_keys"#;
        let UserData { users: [User { name: user, ssh_authorized_keys: [key] }] } = read(user_data.trim_start_matches("#cloud-config\n").as_bytes())?;
        let (network, options) = (self.network.clone(), Arc::clone(&self.options));
        let booting = unblocked(move || {
            let system = SystemContainer::boot(&network, Launch { hostname: &hostname, authorized_key: "", options: &options, volume: Some(Volume::Images) })?;
            system.exec(&["sh", "-ec", SIGN_IN, "sh", &user], &key).inspect_err(|_| drop(system.remove()))?;
            Ok(system)
        });
        let system = booting.await?;
        self.systems.lock().insert(id, system.clone());
        Ok(system)
    }

    async fn remove(&self, id: &str) -> io::Result<()> {
        let removed = self.systems.lock().remove(id);
        unblocked(move || removed.iter().try_for_each(SystemContainer::remove)).await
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn text<'answer>(answer: &'answer Value, field: &str) -> &'answer str { answer.get(field).and_then(Value::as_str).unwrap_or_default() }

fn record(account: &Shelf, place: &str, fields: &Value) { account.change(|objects| _ = objects.edit(place, fields)); }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::digitalocean::DigitalOcean;
pub(crate) use self::incus::Incus;
