use core::fmt::{self, Display, Formatter};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_k3s::snapshots::Snapshot;

use super::k3s::K3sCluster;
use crate::DeploymentError;
use crate::host::boxed;
use crate::operator::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterReport {
    pub environment: Name,
    pub clusters: BTreeMap<Id<{ Kind::Cluster }>, ClusterStatus>,
}

impl Display for ClusterReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        writeln!(out, "Clusters of {}", self.environment)?;
        self.clusters.iter().try_for_each(|(cluster, ClusterStatus { members, snapshots })| {
            writeln!(out, "  {cluster}{}", if members.is_empty() { " is not installed yet" } else { "" })?;
            members.iter().try_for_each(|(machine, MemberStatus { release, votes })| {
                let release = release.as_deref().unwrap_or("does not answer or never started K3s");
                writeln!(out, "    {machine}: {release}{}", if *votes { ", votes" } else { "" })
            })?;
            snapshots.iter().try_for_each(|snapshot| writeln!(out, "    snapshot {snapshot}"))
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterStatus {
    pub members: BTreeMap<Id<{ Kind::Machine }>, MemberStatus>,
    pub snapshots: Vec<TakenSnapshot>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemberStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    pub votes: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{name}, taken {taken}{}", if *is_complete { "" } else { ", which failed" })]
pub struct TakenSnapshot {
    pub name: String,
    #[schemars(with = "String")]
    pub taken: Timestamp,
    pub is_complete: bool,
}

impl From<Snapshot> for TakenSnapshot {
    fn from(snapshot: Snapshot) -> Self {
        let is_complete = snapshot.is_complete();
        Self { name: snapshot.name, taken: snapshot.taken, is_complete }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub cluster: Id<{ Kind::Cluster }>,
    pub snapshot: String,
    pub next: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    pub applied: bool,
}

impl Display for Recovery {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { cluster, snapshot, next, volumes, applied } = self;
        match (applied, volumes.as_slice()) {
            (false, _) => writeln!(out, "{cluster} {next}. Nothing was changed. `--apply` does it"),
            (true, []) => writeln!(out, "{cluster} is back at {snapshot}"),
            (true, volumes) => writeln!(out, "{cluster} is back at {snapshot}. Restore the data of these volumes separately: {}", volumes.iter().format(", ")),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{cluster} {}", if *applied { "has another token on every member" } else { "would get another token, and K3s restarts on its members in turn. `--apply` does it" })]
pub struct Rotation {
    pub cluster: Id<{ Kind::Cluster }>,
    pub applied: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn clusters(&self) -> Result<ClusterReport, DeploymentError> {
        let state = self.state().await?;
        let installed = self.environment.clusters.iter().filter(|cluster| cluster.k3s().is_some()).map(async |cluster| {
            let status = match boxed(|| K3sCluster::recorded(self, &cluster.id, &state)).await? {
                Some(installed) => ClusterStatus { members: installed.observe().await?, snapshots: installed.snapshots().await?.into_iter().map(TakenSnapshot::from).collect() },
                None => ClusterStatus::default(),
            };
            Ok((cluster.id.clone(), status))
        });
        Ok(ClusterReport { environment: self.name().clone(), clusters: Box::pin(DeploymentError::settled(installed)).await? })
    }
}
