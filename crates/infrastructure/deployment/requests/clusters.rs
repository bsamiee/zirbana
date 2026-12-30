use core::fmt::{self, Display, Formatter};
use core::iter;
use std::collections::BTreeMap;

use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zirbana::cluster::Cluster;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_k3s::snapshots;
use zirbana_state::Scope;

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::accounts::credentials::token_variable;
use crate::clusters::k3s::{self, Installed};
use crate::definition::target;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Operation for Status {
    type Answer<'answer> = Single<ClusterReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
            let state = operator.state().await?;
            let read = stream::iter(named.clusters.iter().filter(|cluster| cluster.k3s().is_some())).then(async |cluster| {
                if !k3s::is_installed(&state, cluster) {
                    return Ok::<_, DeploymentError>((cluster.id.clone(), ClusterStatus { members: BTreeMap::new(), snapshots: Vec::new() }));
                }
                let installed = Installed::open(&operator, cluster, &state).await?;
                let members = installed.observe().await?.into_iter().map(|(machine, (release, votes))| (machine, MemberStatus { release, votes }));
                let snapshots = installed.snapshots().await?.iter().map(TakenSnapshot::from).collect();
                Ok::<_, DeploymentError>((cluster.id.clone(), ClusterStatus { members: members.collect(), snapshots }))
            });
            let clusters = Box::pin(read.try_collect::<BTreeMap<_, _>>()).await?;
            reply.send(&ClusterReport { environment: environment.clone(), clusters })
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The cluster, such as own")]
    pub cluster: Name,
}

impl Operation for Snapshot {
    type Answer<'answer> = Single<TakenSnapshot>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, cluster } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let (operator, cluster) = (Operator::connecting(run, document, Some(named), host).access(run).await?, selected(named, &cluster)?);
            let taking = async |claim: &Claim| {
                let state = claim.state();
                let installed = Installed::open(&operator, cluster, &state).await?;
                Box::pin(installed.take_snapshot(claim, cluster.id.name().as_ref())).await
            };
            let taken = Box::pin(operator.claimed(run, Scope::write([Address::from(&cluster.id)]), format_args!("save {}", cluster.id), taking)).await?;
            reply.send(&TakenSnapshot::from(&taken))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Recover {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The cluster, such as own")]
    pub cluster: Name,
    #[arg(help = "The snapshot to go back to, as `zirbana cluster status` names it")]
    pub snapshot: String,
    #[arg(long, help = "End K3s on every member and replace the state of the cluster")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for Recover {
    type Answer<'answer> = Single<Recovery>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, cluster, snapshot, apply } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let (operator, cluster) = (Operator::connecting(run, document, Some(named), host).access(run).await?, selected(named, &cluster)?);
            let state = operator.state().await?;
            let stage = Box::pin(async { Installed::open(&operator, cluster, &state).await?.stage(&snapshot).await }).await?;
            let next = stage.to_string();
            let volumes = if apply {
                let former = operator.supplier_accounts().await?.credentials.names.get(token_variable(&cluster.id).as_ref()).cloned();
                let recovering = async |claim: &Claim| {
                    let state = claim.state();
                    let installed = Installed::open(&operator, cluster, &state).await?;
                    let stage = installed.stage(&snapshot).await?;
                    Box::pin(installed.recover(&operator, claim, stage, former.as_ref().map(ExposeSecret::expose_secret))).await
                };
                Box::pin(operator.claimed(run, whole(cluster), format_args!("recover {}", cluster.id), recovering)).await?
            } else {
                Vec::new()
            };
            reply.send(&Recovery { cluster: cluster.id.clone(), snapshot: snapshot.clone(), next, volumes, applied: apply })
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rotate {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The cluster, such as own")]
    pub cluster: Name,
    #[arg(long, help = "Draw another token and restart K3s on the members, one at a time")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for Rotate {
    type Answer<'answer> = Single<Rotation>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, cluster, apply } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let (operator, cluster) = (Operator::connecting(run, document, Some(named), host).access(run).await?, selected(named, &cluster)?);
            if apply {
                let rotating = async |claim: &Claim| Box::pin(k3s::rotate(&operator, claim, cluster)).await;
                Box::pin(operator.claimed(run, whole(cluster), format_args!("rotate {}", cluster.id), rotating)).await?;
            }
            reply.send(&Rotation { cluster: cluster.id.clone(), applied: apply })
        })
        .await
    }
}

fn whole(cluster: &Cluster) -> Scope { Scope::write(iter::once(Address::from(&cluster.id)).chain(cluster.members().map(Address::from))) }

fn selected<'environment>(environment: &'environment Environment, name: &Name) -> Result<&'environment Cluster, DeploymentError> {
    let held = || environment.clusters.iter().map(|cluster| cluster.id.name().clone()).collect();
    environment.clusters.iter().find(|cluster| cluster.id.name() == name).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::Cluster, name: name.clone(), held: held() })
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterReport {
    pub environment: Name,
    pub clusters: BTreeMap<Id<{ Kind::Cluster }>, ClusterStatus>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterStatus {
    pub members: BTreeMap<Id<{ Kind::Machine }>, MemberStatus>,
    pub snapshots: Vec<TakenSnapshot>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemberStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    pub votes: bool,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{name}, taken {taken}{}", if *is_complete { "" } else { ", which failed" })]
pub struct TakenSnapshot {
    pub name: String,
    #[schemars(with = "String")]
    pub taken: Timestamp,
    pub is_complete: bool,
}

impl From<&snapshots::Snapshot> for TakenSnapshot {
    fn from(snapshot: &snapshots::Snapshot) -> Self { Self { name: snapshot.name.clone(), taken: snapshot.taken, is_complete: snapshot.complete().next().is_some() } }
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

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub cluster: Id<{ Kind::Cluster }>,
    pub snapshot: String,
    pub next: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    pub applied: bool,
}

impl Display for Recovery {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { cluster, snapshot, next, volumes, applied } = self;
        match (applied, volumes.as_slice()) {
            (false, _) => writeln!(
                out,
                "{cluster} would go back to {snapshot}. First: {next}. All members end K3s and its pods, and everything the cluster learned since then is lost. Nothing was changed. `--apply` does it"
            ),
            (true, []) => writeln!(out, "{cluster} is back at {snapshot}"),
            (true, volumes) => writeln!(out, "{cluster} is back at {snapshot}. Restore the data of these volumes separately: {}", volumes.iter().format(", ")),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{cluster} {}", if *applied { "has another token on every member" } else { "would get another token, and K3s restarts on its members in turn. `--apply` does it" })]
pub struct Rotation {
    pub cluster: Id<{ Kind::Cluster }>,
    pub applied: bool,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    cluster status: Read Status, "Show the members of each cluster the engine installed, their release and their snapshots";
    cluster snapshot: Create Snapshot, "Take a snapshot of a cluster's state on one of its servers";
    cluster rotate: Change Rotate, "Show what another token for a cluster changes, or draw one and give it to every member";
    cluster recover: Replace Recover, "Show what a cluster's return to a snapshot does, or carry it out";
}
