use core::net::IpAddr;
use std::collections::BTreeMap;

use zirbana::backups::Backups;
use zirbana::cluster::Distribution;
use zirbana::quantities::Cpus;
use zirbana::reference::{Id, Kind, RecordedName};
use zirbana_k3s::configuration::{NodeName, Reserved};
use zirbana_k3s::snapshots::{Recovery, Snapshot};
use zirbana_placement::scheduling;
use zirbana_provisioning::outputs::Secret;

use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored]
pub struct Cluster {
    pub distribution: Distribution,
    pub namespace: Option<RecordedName> = None,
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, Reserved> = BTreeMap::new(),
    pub backup: Option<String> = None,
}

impl Cluster {
    pub(crate) fn new(declared: &zirbana::cluster::Cluster, placed: &BTreeMap<Id<{ Kind::Machine }>, scheduling::Reserved>, policy: Option<&Backups>) -> Self {
        let members = declared.members().filter_map(|member| Some((member.clone(), reserved(placed.get(member)?))));
        let saved = policy.filter(|_| declared.k3s().is_some());
        Self {
            distribution: declared.distribution.clone(),
            namespace: declared.namespace.clone().map(RecordedName),
            reserved: members.filter(|(_, reserved)| *reserved != Reserved::default()).collect(),
            backup: saved.map(|Backups { store, schedule, .. }| schedule.map_or_else(|| store.to_string(), |schedule| format!("{store}, every {}", schedule.every))),
        }
    }
}

#[stored]
pub struct ClusterDetails {
    pub server: String,
    pub namespace: String,
    pub uid: String,
    pub k3s: Option<K3sDetails> = None,
}

#[stored(Default)]
pub struct K3sDetails {
    pub members: BTreeMap<Id<{ Kind::Machine }>, Member>,
    pub snapshots: Vec<Snapshot>,
    pub recovery: Option<Recovery> = None,
}

#[stored]
pub struct Member {
    pub address: IpAddr,
    pub reserved: Reserved = Reserved { .. },
}

#[stored(Default)]
pub struct ClusterIdentity {
    pub tokens: Vec<Secret> = Vec::new(),
    pub nodes: BTreeMap<Id<{ Kind::Machine }>, NodeName> = BTreeMap::new(),
}

zirbana::Rewrite! { Infrastructure: NodeName, Recovery, Reserved, Snapshot }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reserved(scheduling::Reserved { compute, .. }: &scheduling::Reserved) -> Reserved {
    Reserved { memory: compute.memory.map(|size| size.0), millicpus: compute.cpus.map(Cpus::thousandths) }
}
