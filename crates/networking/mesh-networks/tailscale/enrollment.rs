use core::net::{Ipv4Addr, Ipv6Addr};
use core::ops::ControlFlow;
use std::collections::BTreeSet;

use async_trait::async_trait;
use hex_literal::hex;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use secrecy::SecretString;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Identity, MutationBatch, Owner, ProviderError, Refusal, Scope, Supplier};
use zirbana_filesystem::Download;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::{Repository, Software};
use zirbana_machine::{Machine, MachineError};

use super::Tailnet;
use crate::control_plane::clients::Client;
use crate::control_plane::{ControlPlane, Login};
use crate::mesh::{Detachment, Enrollment, MeshError, Prerequisite, Presence};
use crate::peers::Peer;

// --- [VALUES] --------------------------------------------------------------------------

const CLIENT: Client = Client {
    software: Software { name: "tailscale", packages: &["tailscale"], .. },
    repository,
    unit: "tailscaled.service",
    status: &["tailscale", "status", "--json", "--peers=false"],
    state: "/var/lib/tailscale",
    remains: &[],
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENT]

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
    async fn current(machine: &Machine) -> Result<Option<Self>, MachineError> {
        let reply = local_api(machine, "GET", "current").await?;
        machine.decode("account of Tailscale", &reply).map(|account: Self| Some(account).filter(|account| !account.id.is_empty()))
    }

    async fn partition(machine: &Machine, requests: &BTreeSet<Uuid>) -> Result<(Vec<Self>, Vec<Self>), MachineError> {
        match CLIENT.report::<IgnoredAny>(machine).await? {
            ControlFlow::Break(Presence::Absent) => return Ok((Vec::new(), Vec::new())),
            ControlFlow::Break(_) => machine.root().exec(["systemctl", "start", "--", CLIENT.unit]).await.map(drop)?,
            ControlFlow::Continue(_) => (),
        }
        let reply = local_api(machine, "GET", "").await?;
        let accounts = machine.decode::<Vec<Self>>("accounts of Tailscale", &reply)?;
        Ok(accounts.into_iter().partition(|account| account.request().is_some_and(|request| requests.contains(&request))))
    }

    async fn delete(&self, machine: &Machine) -> Result<(), MachineError> { local_api(machine, "DELETE", &self.id).await.map(drop) }

    fn request(&self) -> Option<Uuid> { self.name.parse().ok() }
}

// --- [ENROLLMENT]

#[async_trait]
impl ControlPlane for Tailnet {
    const CLIENT: Client = CLIENT;

    fn ranges(_: BTreeSet<IpNet>) -> BTreeSet<IpNet> {
        const V4: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10);
        const V6: Ipv6Net = Ipv6Net::new_assert(Ipv6Addr::new(0xFD7A, 0x115C, 0xA1E0, 0, 0, 0, 0, 0), 48);
        BTreeSet::from([V4.into(), V6.into()])
    }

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

    async fn identify(&self, machine: &Machine) -> Result<Login, MeshError> {
        let Report { backend_state } = match CLIENT.report::<Report>(machine).await? {
            ControlFlow::Break(presence) => return Ok(ControlFlow::Break(presence)),
            ControlFlow::Continue(report) => report,
        };
        let account = Account::current(machine).await?.filter(|_| backend_state != BackendState::NeedsLogin);
        let Some(account) = account else { return Ok(ControlFlow::Break(Presence::Absent)) };
        let device = self.devices().await?.into_iter().find(|device| device.node_id == account.node_id && !device.is_external);
        match (device.map(|device| device.into_observation(Timestamp::now())), account.request()) {
            (None, Some(_)) => Ok(ControlFlow::Break(Presence::Absent)),
            (None, None) => Ok(ControlFlow::Break(Presence::Elsewhere { network: format!("the tailnet {}", account.network_profile.domain_name) })),
            (Some(device), _) if backend_state == BackendState::Stopped => {
                let supplier: &dyn Supplier<Peer> = self;
                Ok(ControlFlow::Break(Presence::Detached { member: Some(supplier.record(&device, device.owning_request()).await?), reason: Detachment::Stopped }))
            }
            (Some(device), _) => Ok(ControlFlow::Continue(device)),
        }
    }

    async fn issue_key(&self, enrollment: &Enrollment<'_>) -> Result<SecretString, ProviderError> {
        #[derive(Deserialize)]
        struct Key {
            key: SecretString,
        }
        let device = json!({ "ephemeral": false, "preauthorized": true, "reusable": false, "tags": self.tags });
        let body = json!({ "description": hostname(enrollment), "expirySeconds": enrollment.within.as_secs().max(1), "capabilities": { "devices": { "create": device } } });
        let Key { key } = self.api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await?;
        Ok(key)
    }

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>, key: &SecretString) -> Result<(), MeshError> {
        let Enrollment { request, within, .. } = *enrollment;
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
            format!("--hostname={}", hostname(enrollment)),
            format!("--timeout={}s", within.as_secs().max(1)),
        ];
        Ok(Client::log_in(machine, command, key).await?)
    }

    async fn resume(&self, machine: &Machine) -> Result<(), MachineError> { machine.root().exec(["tailscale", "up"]).await.map(drop) }

    async fn configure(&self, machine: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError> {
        machine.root().exec(["tailscale", "set", "--auto-update=false"]).await?;
        let (devices, path, name) = (self.devices().await?, ["device", member.id.as_str()], label(enrollment.name).collect::<String>());
        let device = devices.iter().find(|device| device.node_id == member.id).ok_or_else(|| self.provider().refuse(&member.id, Refusal::Absent))?;
        let tags = device.tags.iter().flatten().cloned().collect::<BTreeSet<_>>();
        if !self.tags.is_subset(&tags) {
            self.api.submit(Method::POST, path.into_iter().chain(["tags"]), Some(&json!({ "tags": &tags | &self.tags }))).await?;
        }
        if !devices.iter().any(|device| device.label().eq_ignore_ascii_case(&name)) {
            self.api.submit(Method::POST, path.into_iter().chain(["name"]), Some(&json!({ "name": name }))).await?;
        }
        Ok(())
    }

    async fn enrolled(&self, request: Uuid) -> Result<Vec<String>, ProviderError> {
        let devices = self.devices().await?.into_iter();
        Ok(devices.filter(|device| device.request() == Some(request)).map(|device| device.node_id).collect())
    }

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, _: bool) -> Result<(), MeshError> {
        let (own, others) = Account::partition(machine, requests).await?;
        for account in &own {
            account.delete(machine).await?;
        }
        match others.as_slice() {
            [] => Ok(CLIENT.clear(machine).await?),
            _ => Ok(()),
        }
    }

    async fn discard(&self, request: Uuid) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct Keys {
            keys: Vec<Credential>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Credential {
            id: String,
            key_type: String,
            #[serde(default)]
            description: String,
        }
        let suffix = Owner::name("", request);
        let Keys { keys } = self.api.get(["tailnet", &self.name, "keys"], &[("all", "true")]).await?;
        let issued = keys.iter().filter(|key| key.key_type == "auth" && key.description.ends_with(&suffix));
        let revocations = issued.map(async |key| self.api.delete(["tailnet", &self.name, "keys", &key.id]).await.map(|()| None));
        MutationBatch::default().then(revocations).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
