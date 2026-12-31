use core::net::IpAddr;
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use zirbana::backups::Backups;
use zirbana::cluster::Distribution;
use zirbana::reference::{Id, Kind, RecordedName};
use zirbana_k3s::configuration::TokenHash;
use zirbana_k3s::recovery::Stage;
use zirbana_k3s::snapshots::Snapshot;
use zirbana_placement::scheduling::Reserved;
use zirbana_provisioning::outputs::Secret;

use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored]
pub struct Cluster {
    pub distribution: Distribution,
    pub namespace: Option<RecordedName> = None,
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, String> = BTreeMap::new(),
    pub backup: Option<String> = None,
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

#[stored]
pub struct ClusterDetails {
    pub server: String,
    pub namespace: String,
    pub uid: String,
    pub members: BTreeMap<Id<{ Kind::Machine }>, Member> = BTreeMap::new(),
    pub recovery: Option<Stage> = None,
    pub snapshots: Vec<Snapshot> = Vec::new(),
}

#[stored]
pub struct Member {
    pub address: IpAddr,
    pub reserved: String = String::new(),
    pub pods: Vec<IpNet> = Vec::new(),
}

#[stored(Default)]
pub struct ClusterTokens {
    pub current: Option<TokenHash> = None,
    pub former: Option<TokenHash> = None,
    pub known: BTreeMap<TokenHash, Secret> = BTreeMap::new(),
}

zirbana::Rewrite! { Infrastructure: Snapshot, Stage, TokenHash }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn amounts(Reserved { compute, .. }: &Reserved) -> String {
    let cpu = compute.cpus.map(|cpus| format!("cpu={}", f64::from(cpus)));
    let memory = compute.memory.map(|size| format!("memory={}", size.0));
    cpu.into_iter().chain(memory).join(",")
}
