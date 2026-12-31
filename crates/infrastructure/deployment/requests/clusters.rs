use zirbana::reference::{Id, Kind};

use super::{operations, request};
use crate::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct Snapshot {
    #[arg(help = "The cluster, such as cluster:own")]
    pub cluster: Id<{ Kind::Cluster }>,
}

#[request(environment)]
pub struct Rotate {
    #[arg(help = "The cluster, such as cluster:own")]
    pub cluster: Id<{ Kind::Cluster }>,
    #[arg(long, help = "Draw another token and restart K3s on the members, one at a time")]
    #[serde(default)]
    pub apply: bool,
}

#[request(environment)]
pub struct Recover {
    #[arg(help = "The cluster, such as cluster:own")]
    pub cluster: Id<{ Kind::Cluster }>,
    #[arg(help = "The snapshot to go back to, as `zirbana cluster status` names it")]
    pub snapshot: String,
    #[arg(long, help = "End K3s on every member and replace the state of the cluster")]
    #[serde(default)]
    pub apply: bool,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    cluster status: Read Status = Operator::clusters => ClusterReport, "Show the members of each cluster the engine installed, their release and their snapshots";
    cluster snapshot: Create Snapshot(cluster) = operator.snapshot_cluster(&cluster) => TakenSnapshot, "Take a snapshot of a cluster's state on one of its servers";
    cluster rotate: Change Rotate(cluster, apply) = operator.rotate_cluster(&cluster, apply) => Rotation, "Show what another token for a cluster changes, or draw one and give it to every member";
    cluster recover: Replace Recover(cluster, snapshot, apply) = operator.recover_cluster(&cluster, &snapshot, apply) => Recovery, "Show what a cluster's return to a snapshot does, or carry it out";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::clusters::reports::{ClusterReport, ClusterStatus, MemberStatus, Recovery, Rotation, TakenSnapshot};
