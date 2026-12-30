use core::{net::IpAddr, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use hex_literal::hex;
use ipnet::IpNet;
use reqwest::{Method, Url};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, MutationBatch, Owner, ProviderError, Scope};
use zirbana_filesystem::Download;
use zirbana_machine::Machine;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::{PackageManager, Repository, Software};

use super::{Group, PeerDetails, Reference};
use crate::control_plane::clients::Client;
use crate::control_plane::{ControlPlane, Login, settled_login};
use crate::mesh::{Detachment, Enrollment, MeshError, Prerequisite, Presence};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENT]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    daemon_status: DaemonStatus,
    management: Management,
    #[serde(default)]
    netbird_ip: String,
    #[serde(default)]
    fqdn: String,
}

#[derive(Clone, Copy, Deserialize)]
enum DaemonStatus {
    #[serde(alias = "LoginFailed", alias = "SessionExpired")]
    NeedsLogin,
    Idle,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Management {
    url: String,
}

impl Report {
    fn address(&self) -> Option<IpAddr> { self.netbird_ip.parse::<IpNet>().map(|network| network.addr()).or_else(|_| self.netbird_ip.parse()).ok() }

    fn is_managed_by(&self, endpoint: &Url) -> bool { Url::parse(&self.management.url).is_ok_and(|management| management.origin() == endpoint.origin()) }

    fn is_of(&self, peer: &PeerDetails) -> bool { peer.owner().is_some() || peer.dns_label.trim_end_matches('.') == self.fqdn.trim_end_matches('.') }
}

// --- [ENROLLMENT]

#[async_trait]
impl ControlPlane for super::Client {
    const CLIENT: Client = Client {
        software: Software { name: "netbird", packages: &["netbird"], .. },
        repository,
        unit: "netbird.service",
        status: &["netbird", "status", "--json"],
        state: "/var/lib/netbird",
        remains: &["/etc/netbird", "/var/log/netbird"],
    };

    fn ranges(assigned: BTreeSet<IpNet>) -> BTreeSet<IpNet> { assigned.iter().map(IpNet::trunc).collect() }

    async fn missing(&self) -> Result<BTreeSet<Prerequisite>, ProviderError> {
        let groups = self.groups().await?;
        Ok(self.groups.iter().filter(|name| !groups.iter().any(|group| group.name == **name)).cloned().map(Prerequisite::Group).collect())
    }

    async fn identify(&self, machine: &Machine) -> Result<Login, MeshError> {
        let report = match Self::CLIENT.report::<Report>(machine).await? {
            ControlFlow::Break(presence) => return Ok(ControlFlow::Break(presence)),
            ControlFlow::Continue(report) => report,
        };
        let detached = |reason| Ok(ControlFlow::Break(Presence::Detached { member: None, reason }));
        let address = match (report.daemon_status, report.address()) {
            (DaemonStatus::NeedsLogin, _) => return Ok(ControlFlow::Break(Presence::Absent)),
            (DaemonStatus::Other, None) => return detached(Detachment::Starting),
            _ if !report.is_managed_by(&self.endpoint) => return Ok(ControlFlow::Break(Presence::Elsewhere { network: format!("the network of {}", report.management.url) })),
            (DaemonStatus::Idle, _) => return detached(Detachment::Stopped),
            (DaemonStatus::Other, Some(address)) => address,
        };
        let peers = self.api.get::<Vec<PeerDetails>>(["peers"], &[("ip", &address.to_string())]).await?;
        match peers.into_iter().find(|peer| peer.is_at(address) && report.is_of(peer)) {
            Some(peer) => Ok(ControlFlow::Continue(peer.into_observation(None))),
            None => detached(Detachment::Unlisted),
        }
    }

    async fn issue_key(&self, enrollment: &Enrollment<'_>) -> Result<SecretString, ProviderError> {
        const SHORTEST: Duration = Duration::from_hours(24);
        #[derive(Deserialize)]
        struct SetupKey {
            key: SecretString,
        }
        let name = Owner::name(enrollment.name, enrollment.request);
        let groups = self.groups().await?;
        let ids = groups.iter().map(|group| (group.name.as_str(), group.id.as_str())).collect::<BTreeMap<_, _>>();
        let assigned = self.groups.iter().map(|group| ids.get(group.as_str()).copied().ok_or_else(|| self.provider().refuse(format_args!("the group {group}"), "nobody made it. Add it in NetBird")));
        let assigned = assigned.collect::<Result<Vec<_>, _>>()?;
        let own = match groups.iter().find(|group| group.owner() == Some(enrollment.request)) {
            Some(group) => group.id.clone(),
            None => self.api.write::<Reference>(Method::POST, ["groups"], &json!({ "name": name })).await?.id,
        };
        let groups = assigned.into_iter().chain([own.as_str()]).collect::<Vec<_>>();
        let body = json!({ "name": name, "type": "one-off", "expires_in": enrollment.within.max(SHORTEST).as_secs(), "auto_groups": groups, "usage_limit": 1, "ephemeral": false });
        let SetupKey { key } = self.api.write(Method::POST, ["setup-keys"], &body).await?;
        Ok(key)
    }

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>, key: &SecretString) -> Result<(), MeshError> {
        let command = [
            "netbird".to_owned(),
            "up".to_owned(),
            "--setup-key-file=/dev/stdin".to_owned(),
            format!("--management-url={}", self.endpoint.origin().ascii_serialization()),
            format!("--hostname={}", enrollment.name),
        ];
        Ok(Client::log_in(machine, command.into_iter().chain(self.port.map(|port| format!("--wireguard-port={port}"))), key).await?)
    }

    async fn configure(&self, _: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError> {
        let groups = self.assign(&member.id).await?;
        let enrolled = groups.iter().filter(|group| group.owner() == Some(enrollment.request)).flat_map(|group| &group.peers);
        let former = enrolled.filter(|peer| peer.id != member.id).map(async |peer| self.api.delete(["peers", &peer.id]).await.map(|()| None));
        Ok(MutationBatch::default().then(former).await.map(drop)?)
    }

    async fn enrolled(&self, request: Uuid) -> Result<Vec<String>, ProviderError> {
        let own = self.groups().await?.into_iter().filter(|group| group.owner() == Some(request));
        Ok(own.flat_map(|group| group.peers).map(|peer| peer.id).collect())
    }

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, is_member: bool) -> Result<(), MeshError> {
        const RECONNECTION: Duration = Duration::from_mins(1);
        let is_enrolled = is_member || self.groups().await?.iter().filter_map(Group::owner).any(|owner| requests.contains(&owner));
        if !is_enrolled {
            return Ok(());
        }
        let login = match self.identify(machine).await? {
            ended @ ControlFlow::Break(Presence::Detached { member: None, reason: Detachment::Unlisted }) => Ok(ended),
            ControlFlow::Break(_) | ControlFlow::Continue(_) => settled_login(self, machine, Deadline::after(RECONNECTION)).await,
        };
        match login {
            Ok(ControlFlow::Continue(_) | ControlFlow::Break(Presence::Elsewhere { .. })) => Ok(()),
            Ok(ControlFlow::Break(_)) | Err(MeshError::Detached { .. }) => Ok(Self::CLIENT.clear(machine).await?),
            Err(error) => Err(error),
        }
    }

    async fn discard(&self, request: Uuid) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct SetupKey {
            id: String,
            name: String,
        }
        let suffix = Owner::name("", request);
        let keys = self.api.get::<Vec<SetupKey>>(["setup-keys"], &[]).await?;
        let issued = keys.iter().filter(|key| key.name.ends_with(&suffix));
        let batch = MutationBatch::default().then(issued.map(async |key| self.api.delete(["setup-keys", &key.id]).await.map(|()| None))).await?;
        let groups = self.groups().await?;
        let unused = groups.iter().filter(|group| group.owner() == Some(request) && group.peers.is_empty());
        batch.then(unused.map(async |group| self.api.delete(["groups", &group.id]).await.map(|()| None))).await.map(drop)
    }
}

impl super::Client {
    async fn groups(&self) -> Result<Vec<Group>, ProviderError> { self.api.get(["groups"], &[]).await }

    async fn assign(&self, member: &str) -> Result<Vec<Group>, ProviderError> {
        let _assignment = self.assignment.lock().await;
        let groups = self.groups().await?;
        for id in groups.iter().filter(|group| self.groups.contains(&group.name) && !group.has(member)).map(|group| &group.id) {
            let Group { name, peers, resources, .. } = self.api.get::<Group>(["groups", id], &[]).await?;
            let peers = peers.iter().map(|peer| peer.id.as_str()).chain([member]).collect::<Vec<_>>();
            self.api.submit(Method::PUT, ["groups", id], Some(&json!({ "name": name, "peers": peers, "resources": resources }))).await?;
        }
        Ok(groups)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn repository(distribution: &Distribution) -> Option<Repository> {
    const APT_KEY: Download<'static> = Download { url: "https://pkgs.netbird.io/debian/public.key", sha256: hex!("6bd434c07e7c3a71211de79ca287e93b45deadedc4b74f1a2e83e11abe6e0bf5") };
    const DNF_KEY: Download<'static> = Download { url: "https://pkgs.netbird.io/yum/repodata/repomd.xml.key", sha256: hex!("62a19f1371ef014bd9e47fcd4b4c6d62476b7b6e22d530ad64b57c645fc11f5d") };
    match distribution.package_manager()? {
        PackageManager::Apt => Some(Repository::Apt { uri: "https://pkgs.netbird.io/debian".to_owned(), suite: "stable".to_owned(), components: vec!["main".to_owned()], key: APT_KEY }),
        PackageManager::Dnf => Some(Repository::Dnf { base_url: "https://pkgs.netbird.io/yum/".to_owned(), key: DNF_KEY }),
        PackageManager::Apk | PackageManager::Pacman | PackageManager::Zypper => None,
    }
}
