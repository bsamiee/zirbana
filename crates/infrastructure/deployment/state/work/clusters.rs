use core::net::IpAddr;
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::backups::Backups;
use zirbana::cluster::Distribution;
use zirbana::reference::{Id, Kind, RecordedName};
use zirbana_k3s::configuration::TokenHash;
use zirbana_k3s::recovery::Stage;
use zirbana_k3s::snapshots::Snapshot;
use zirbana_placement::scheduling::Reserved;
use zirbana_provisioning::outputs::Secret;

use super::{Infrastructure, Rewrite};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cluster {
    pub distribution: Distribution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<RecordedName>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

impl Cluster {
    pub(crate) fn reserving(self, reserved: &BTreeMap<Id<{ Kind::Machine }>, Reserved>) -> Self {
        let members = if let Distribution::K3s(k3s) = &self.distribution { Some(k3s.members()) } else { None };
        let reserved = members.into_iter().flatten().filter_map(|member| Some((member.clone(), amounts(reserved.get(member)?))));
        let reserved = reserved.filter(|(_, amounts)| !amounts.is_empty()).collect();
        Self { reserved, ..self }
    }

    pub(crate) fn saving(self, policy: Option<&Backups>) -> Self {
        let policy = policy.filter(|_| matches!(self.distribution, Distribution::K3s(_)));
        let backup = policy.map(|Backups { store, schedule, .. }| schedule.map_or_else(|| store.to_string(), |schedule| format!("{store}, every {}", schedule.every)));
        Self { backup, ..self }
    }

    pub(crate) const fn is_read(&self) -> bool { matches!(self, Self { distribution: Distribution::Kubernetes(_), namespace: Some(_), .. }) }
}

impl From<&zirbana::cluster::Cluster> for Cluster {
    fn from(declared: &zirbana::cluster::Cluster) -> Self {
        Self { distribution: declared.distribution.clone(), namespace: declared.namespace.clone().map(RecordedName), reserved: BTreeMap::new(), backup: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClusterDetails {
    pub server: String,
    pub namespace: String,
    pub uid: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<Id<{ Kind::Machine }>, Member>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Stage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshots: Vec<Snapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Member {
    pub address: IpAddr,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reserved: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pods: Vec<IpNet>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClusterTokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<TokenHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub former: Option<TokenHash>,
    pub known: BTreeMap<TokenHash, Secret>,
}

zirbana::Rewrite! { Infrastructure: Snapshot, Stage }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn amounts(Reserved { compute, .. }: &Reserved) -> String {
    let cpu = compute.cpus.map(|cpus| format!("cpu={}", f64::from(cpus)));
    let memory = compute.memory.map(|size| format!("memory={}", size.0));
    cpu.into_iter().chain(memory).join(",")
}
