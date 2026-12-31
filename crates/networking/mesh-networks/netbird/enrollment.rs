use core::{net::IpAddr, time::Duration};
use std::collections::BTreeSet;

use async_trait::async_trait;
use hex_literal::hex;
use ipnet::IpNet;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Identity, Kind, Mutations, Observation, Operation, Owner, ProviderError};
use zirbana_filesystem::Download;
use zirbana_machine::Machine;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::{PackageManager, Repository, Software};

use super::{Group, PROVIDER, PeerDetails, Reference};
use crate::control_plane::{Client, ControlPlane, EnrollmentKey};
use crate::mesh::{Detachment, Enrollment, MeshError, Prerequisite};
use crate::peers::Peer;

// --- [TYPES] ---------------------------------------------------------------------------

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

    fn is_of(&self, peer: &PeerDetails) -> bool { peer.owner().is_some() || peer.dns_label.trim_end_matches('.') == self.fqdn.trim_end_matches('.') }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

    async fn missing(&self) -> Result<BTreeSet<Prerequisite>, ProviderError> {
        let known = self.groups().await?.into_iter().map(|group| group.name).collect();
        Ok(self.groups.difference(&known).cloned().map(Prerequisite::Group).collect())
    }

    async fn identify(&self, machine: &Machine) -> Result<Observation<Peer>, MeshError> {
        let report = Self::CLIENT.report::<Report>(machine).await?;
        let (endpoint, server, detached) = (self.api.url([])?, &report.management.url, |reason| MeshError::detached(machine.host(), None, reason));
        let is_own = server.is_empty() || Url::parse(server).is_ok_and(|url| url.origin() == endpoint.origin());
        let address = match (report.daemon_status, report.address()) {
            (DaemonStatus::NeedsLogin, _) => Err(detached(Detachment::Absent)),
            _ if !is_own => Err(detached(Detachment::Elsewhere(format!("the network of {server}")))),
            (DaemonStatus::Idle, _) => Err(detached(Detachment::Stopped)),
            (DaemonStatus::Other, address) => address.ok_or_else(|| detached(Detachment::Starting)),
        }?;
        let peers = self.api.get::<Vec<PeerDetails>>(["peers"], &[("ip", &address.to_string())]).await?;
        let peer = peers.into_iter().find(|peer| (peer.ip == address || peer.ipv6 == Some(address)) && report.is_of(peer));
        Ok(<Peer as Kind<Self>>::observe(self, peer.ok_or_else(|| detached(Detachment::Unlisted))?, &None)?)
    }

    async fn log_in(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<(), MeshError> {
        const SHORTEST: Duration = Duration::from_hours(24);
        let name = Owner::name(enrollment.name, enrollment.request);
        let groups = self.groups().await?;
        let assigned = self.groups.iter().map(|name| {
            let group = groups.iter().find(|group| group.name == *name).ok_or_else(|| PROVIDER.refuse(format_args!("the group {name}"), "nobody made it. Add it in NetBird"))?;
            Ok(group.id.clone())
        });
        let assigned = assigned.collect::<Result<Vec<_>, ProviderError>>()?;
        let own = match groups.into_iter().find(|group| group.owner() == Some(enrollment.request)) {
            Some(group) => group.id,
            None => self.api.write::<Reference>(Method::POST, ["groups"], &json!({ "name": name })).await?.id,
        };
        let groups = assigned.into_iter().chain([own]).collect::<Vec<_>>();
        let body = json!({ "name": name, "type": "one-off", "expires_in": enrollment.within.max(SHORTEST).as_secs(), "auto_groups": groups, "usage_limit": 1, "ephemeral": false });
        let key = self.api.write::<EnrollmentKey>(Method::POST, ["setup-keys"], &body).await?;
        let options = [
            "netbird".to_owned(),
            "up".to_owned(),
            "--setup-key-file=/dev/stdin".to_owned(),
            format!("--management-url={}", self.api.url([])?.origin().ascii_serialization()),
            format!("--hostname={}", enrollment.name),
        ];
        Client::log_in(machine, options.into_iter().chain(self.port.map(|port| format!("--wireguard-port={port}"))), key).await
    }

    async fn configure(&self, _: &Machine, enrollment: &Enrollment<'_>, member: &Identity) -> Result<(), MeshError> {
        let groups = self.assign(&member.id).await?;
        let enrolled = groups.iter().filter(|group| group.owner() == Some(enrollment.request)).flat_map(|group| &group.peers);
        let former = enrolled.filter(|peer| peer.id != member.id).map(|peer| self.api.delete(["peers", &peer.id]));
        Ok(Mutations::new().then(former).await.map(drop)?)
    }

    async fn take_over(&self, _: &Machine, owner: Uuid, request: Uuid) -> Result<(), MeshError> {
        for group in self.groups().await?.iter().filter(|group| group.owner() == Some(owner)) {
            let name = group.name.replace(&owner.simple().to_string(), &request.simple().to_string());
            self.replace(group, &name, None).await?;
        }
        Ok(())
    }

    async fn log_out(&self, machine: &Machine, requests: &BTreeSet<Uuid>, is_member: bool) -> Result<bool, MeshError> {
        if !(is_member || self.groups().await?.iter().filter_map(Group::owner).any(|owner| requests.contains(&owner))) {
            return Ok(false);
        }
        match self.identify(machine).await {
            Ok(_) | Err(MeshError::Detached { reason: Detachment::Elsewhere(_), .. }) => Ok(false),
            Err(MeshError::Detached { .. }) => Ok(true),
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
        let unused = async {
            let groups = self.groups().await?;
            let unused = groups.iter().filter(|group| group.owner() == Some(request) && group.peers.is_empty());
            Mutations::new().then(unused.map(|group| self.api.delete(["groups", &group.id]))).await
        };
        Mutations::new().then(issued.map(|key| self.api.delete(["setup-keys", &key.id]))).then([unused]).await.map(drop)
    }
}

impl super::Client {
    async fn groups(&self) -> Result<Vec<Group>, ProviderError> { self.api.get(["groups"], &[]).await }

    async fn assign(&self, member: &str) -> Result<Vec<Group>, ProviderError> {
        let _assignment = self.assignment.lock().await;
        let groups = self.groups().await?;
        for id in groups.iter().filter(|group| self.groups.contains(&group.name) && !group.peers.iter().any(|peer| peer.id == member)).map(|group| &group.id) {
            let group = self.api.get::<Group>(["groups", id], &[]).await?;
            self.replace(&group, &group.name, Some(member)).await?;
        }
        Ok(groups)
    }

    async fn replace(&self, Group { id, peers, resources, .. }: &Group, name: &str, member: Option<&str>) -> Result<Operation, ProviderError> {
        let peers = peers.iter().map(|peer| peer.id.as_str()).chain(member).collect::<Vec<_>>();
        self.api.submit(Method::PUT, ["groups", id], Some(&json!({ "name": name, "peers": peers, "resources": resources }))).await
    }
}

fn repository(distribution: &Distribution) -> Option<Repository> {
    const APT_KEY: Download<'static> = Download { url: "https://pkgs.netbird.io/debian/public.key", sha256: hex!("6bd434c07e7c3a71211de79ca287e93b45deadedc4b74f1a2e83e11abe6e0bf5") };
    const DNF_KEY: Download<'static> = Download { url: "https://pkgs.netbird.io/yum/repodata/repomd.xml.key", sha256: hex!("62a19f1371ef014bd9e47fcd4b4c6d62476b7b6e22d530ad64b57c645fc11f5d") };
    match distribution.package_manager()? {
        PackageManager::Apt => Some(Repository::Apt { uri: "https://pkgs.netbird.io/debian".to_owned(), suite: "stable".to_owned(), components: vec!["main".to_owned()], key: APT_KEY }),
        PackageManager::Dnf => Some(Repository::Dnf { base_url: "https://pkgs.netbird.io/yum/".to_owned(), key: DNF_KEY }),
        PackageManager::Apk | PackageManager::Pacman | PackageManager::Zypper => None,
    }
}
