use core::net::{Ipv4Addr, Ipv6Addr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use hex_literal::hex;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use reqwest::{Method, StatusCode};
use secrecy::SecretString;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Identity, Kind, Mutations, Observation, Owner, ProviderError, Refusal, Supplier};
use zirbana_filesystem::Download;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::{Repository, Software};
use zirbana_machine::{Machine, MachineError};

use super::{PROVIDER, Tailnet};
use crate::control_plane::{Client, ControlPlane};
use crate::mesh::{Detachment, Enrollment, MeshError, Prerequisite};
use crate::peers::Peer;

// --- [VALUES] --------------------------------------------------------------------------

const CLIENT: Client = Client {
    software: Software { name: "tailscale", packages: &["tailscale"], .. },
    repository,
    unit: "tailscaled.service",
    resume: &["tailscale", "up"],
    status: &["tailscale", "status", "--json", "--peers=false"],
    state: "/var/lib/tailscale",
    remains: &[],
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Report {
    backend_state: BackendState,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum BackendState {
    NeedsLogin,
    Stopped,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Account {
    #[serde(rename = "ID")]
    id: String,
    name: String,
    #[serde(rename = "NodeID")]
    node_id: String,
    network_profile: NetworkProfile,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NetworkProfile {
    domain_name: String,
}

impl Account {
    async fn partition(machine: &Machine, requests: &BTreeSet<Uuid>) -> Result<(Vec<Self>, Vec<Self>), MeshError> {
        match CLIENT.report::<IgnoredAny>(machine).await {
            Ok(_) => (),
            Err(MeshError::Detached { reason: Detachment::Absent, .. }) => return Ok((Vec::new(), Vec::new())),
            Err(MeshError::Detached { .. }) => machine.root().exec(["systemctl", "start", "--", CLIENT.unit]).await.map(drop)?,
            Err(error) => return Err(error),
        }
        let accounts = machine.decode::<Vec<Self>>("accounts of Tailscale", &local_api(machine, "GET", "").await?)?;
        Ok(accounts.into_iter().partition(|account| account.request().is_some_and(|request| requests.contains(&request))))
    }

    async fn delete(&self, machine: &Machine) -> Result<(), MachineError> { local_api(machine, "DELETE", &self.id).await.map(drop) }

    fn request(&self) -> Option<Uuid> { self.name.parse().ok() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl ControlPlane for Tailnet {
    const CLIENT: Client = CLIENT;
    const RANGES: &'static [IpNet] = &[IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10)), IpNet::V6(Ipv6Net::new_assert(Ipv6Addr::new(0xFD7A, 0x115C, 0xA1E0, 0, 0, 0, 0, 0), 48))];

    async fn missing(&self) -> Result<BTreeSet<Prerequisite>, ProviderError> {
        let Some(_) = self.tags.first() else { return Ok(BTreeSet::from([Prerequisite::Tag])) };
        match self.policy().await {
            Err(error) if error.status() == Some(StatusCode::FORBIDDEN) => Ok(BTreeSet::new()),
            policy => {
                let owned = policy?.owned_tags();
                Ok(self.tags.difference(&owned).cloned().map(Prerequisite::TagOwner).collect())
            }
        }
    }

    async fn identify(&self, machine: &Machine) -> Result<Observation<Peer>, MeshError> {
        let Report { backend_state } = CLIENT.report(machine).await?;
        let account = machine.decode::<Account>("account of Tailscale", &local_api(machine, "GET", "current").await?)?;
        if backend_state == BackendState::NeedsLogin || account.id.is_empty() {
            return Err(MeshError::detached(machine.host(), None, Detachment::Absent));
        }
        let device = self.devices().await?.into_iter().find(|device| device.node_id == account.node_id && !device.is_external);
        let unlisted = || account.request().map_or_else(|| Detachment::Elsewhere(format!("the tailnet {}", account.network_profile.domain_name)), |_| Detachment::Absent);
        let peer = <Peer as Kind<Self>>::observe(self, device.ok_or_else(|| MeshError::detached(machine.host(), None, unlisted()))?, &())?;
        if backend_state == BackendState::Stopped {
            let supplier: &dyn Supplier<Peer> = self;
            return Err(MeshError::detached(machine.host(), Some(supplier.record(&peer, peer.owning_request()).await?), Detachment::Stopped));
        }
        Ok(peer)
    }

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<(), MeshError> {
        #[derive(Deserialize)]
        struct Key {
            key: SecretString,
        }
        let (request, seconds, hostname) = (enrollment.request, enrollment.within.as_secs().max(1), hostname(enrollment));
        let device = json!({ "ephemeral": false, "preauthorized": true, "reusable": false, "tags": self.tags });
        let body = json!({ "description": hostname, "expirySeconds": seconds, "capabilities": { "devices": { "create": device } } });
        let Key { key } = self.api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await?;
        let (former, _) = Account::partition(machine, &[request].into()).await?;
        for account in &former {
            self.api.delete(["device", &account.node_id]).await?;
            account.delete(machine).await?;
        }
        let command = [
            "tailscale".to_owned(),
            "login".to_owned(),
            "--auth-key=file:/dev/stdin".to_owned(),
            "--snat-subnet-routes=false".to_owned(),
            format!("--nickname={request}"),
            format!("--hostname={hostname}"),
            format!("--timeout={seconds}s"),
        ];
        Client::log_in(machine, command, &key).await
    }

    async fn configure(&self, machine: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError> {
        machine.root().exec(["tailscale", "set", "--auto-update=false"]).await?;
        let (devices, path, name) = (self.devices().await?, ["device", member.id.as_str()], label(enrollment.name).collect::<String>());
        let device = devices.iter().find(|device| device.node_id == member.id).ok_or_else(|| PROVIDER.refuse(&member.id, Refusal::Absent))?;
        let tags = device.tags.iter().flatten().cloned().collect::<BTreeSet<_>>();
        if !self.tags.is_subset(&tags) {
            self.api.submit(Method::POST, path.into_iter().chain(["tags"]), Some(&json!({ "tags": &tags | &self.tags }))).await?;
        }
        if !devices.iter().any(|device| device.label().eq_ignore_ascii_case(&name)) {
            self.api.submit(Method::POST, path.into_iter().chain(["name"]), Some(&json!({ "name": name }))).await?;
        }
        Ok(())
    }

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, _: bool) -> Result<bool, MeshError> {
        let (own, others) = Account::partition(machine, requests).await?;
        for account in &own {
            account.delete(machine).await?;
        }
        Ok(others.is_empty())
    }

    async fn discard(&self, request: Uuid) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct Keys {
            keys: Vec<Credential>,
        }
        #[derive(Deserialize)]
        struct Credential {
            id: String,
            #[serde(default)]
            description: String,
        }
        let suffix = Owner::name("", request);
        let Keys { keys } = self.api.get(["tailnet", &self.name, "keys"], &[("all", "true")]).await?;
        let issued = keys.iter().filter(|key| key.description.ends_with(&suffix));
        Mutations::new().then(issued.map(|key| self.api.delete(["tailnet", &self.name, "keys", &key.id]))).await.map(drop)
    }
}

fn label(name: &str) -> impl Iterator<Item = char> { name.chars().filter(|letter| letter.is_ascii_alphanumeric() || *letter == '-') }

fn hostname(enrollment: &Enrollment<'_>) -> String {
    const LONGEST_DESCRIPTION: usize = 50;
    let suffix = Owner::name("", enrollment.request);
    label(enrollment.name).take(LONGEST_DESCRIPTION - suffix.len()).chain(suffix.chars()).collect()
}

async fn local_api(machine: &Machine, method: &str, account: &str) -> Result<Vec<u8>, MachineError> {
    machine.root().exec(["tailscale", "debug", "localapi", method, &format!("/localapi/v0/profiles/{account}")]).await
}

fn repository(distribution: &Distribution) -> Option<Repository> {
    const PACKAGES: &str = "https://pkgs.tailscale.com/stable";
    const APT_KEY: Download<'static> =
        Download { url: "https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg", sha256: hex!("3e03dacf222698c60b8e2f990b809ca1b3e104de127767864284e6c228f1fb39") };
    const DNF_KEY: Download<'static> = Download { url: "https://pkgs.tailscale.com/stable/rhel/9/repo.gpg", sha256: hex!("53c6f7dfbd774839d9f37e6c5022ba952108aba9a0e556a56f292a9eb605d7cf") };
    let dnf = |path: &str| Repository::Dnf { base_url: format!("{PACKAGES}/{path}/$basearch"), key: DNF_KEY };
    let family = ["ubuntu", "debian", "fedora"].into_iter().find(|family| distribution.is_like(family))?;
    Some(match (family, distribution.id.as_str()) {
        ("fedora", id @ ("centos" | "rhel")) => dnf(&format!("{id}/{}", distribution.version.as_deref()?.split('.').next()?)),
        ("fedora", _) => dnf(family),
        _ => Repository::Apt { uri: format!("{PACKAGES}/{family}"), suite: distribution.codename.clone()?, components: vec!["main".to_owned()], key: APT_KEY },
    })
}
