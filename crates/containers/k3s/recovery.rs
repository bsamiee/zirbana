use std::collections::BTreeSet;

use futures::future::join_all;
use itertools::Itertools;
use k8s_openapi::api::core::v1::PersistentVolume;
use kube::ResourceExt;
use tokio::time::timeout;
use zirbana_machine::files::Content;

use crate::configuration::{NodeName, Phase, Role, Token};
use crate::errors::K3sError;
use crate::members::{self, BINARY, Host, SNAPSHOTS, TOMBSTONE};
use crate::observation::list;
use crate::planning::Members;
use crate::snapshots::{self, Recovery, Snapshot, Stage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("`{name}`{}", claim.iter().format_with("", |(namespace, claim), output| output(&format_args!(" (claim `{claim}` in `{namespace}`)"))))]
pub struct Volume {
    pub name: String,
    pub claim: Option<(String, String)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SNAPSHOTS]

impl Members<'_> {
    pub async fn snapshots(&self, recorded: &[Snapshot]) -> Result<Vec<Snapshot>, K3sError> {
        let listing = timeout(self.policy.answer, async { snapshots::list(&self.connect().await?).await });
        if let Ok(Ok(snapshots)) = listing.await {
            return Ok(snapshots);
        }
        let disks = join_all(self.machines.iter().map(async |(node, server)| snapshots::on_disk(node, &server.current().await?, "*").await)).await;
        Ok(snapshots::joined(disks.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().chain(recorded.iter().cloned())))
    }

    pub async fn take_snapshot(&self, name: &str) -> Result<Snapshot, K3sError> {
        let observation = self.observe().await?;
        let mut voters = observation.nodes.iter().filter(|(_, status)| status.votes());
        let (node, server) = voters.find_map(|(node, _)| self.machines.get_key_value(node)).ok_or(K3sError::NoServer)?;
        let server = server.current().await?.root();
        server.exec([BINARY, "etcd-snapshot", "save", "--name", name]).await?;
        let taken = snapshots::on_disk(node, &server, &format!("{name}-{node}-*")).await?.pop();
        taken.ok_or_else(|| K3sError::OutOfReach { host: server.host().into_owned(), name: name.to_owned() })
    }

    pub async fn expire_snapshots(&self, is_needed: impl Fn(&Snapshot) -> bool) -> Result<Vec<Snapshot>, K3sError> {
        let cluster = self.connect().await?;
        let snapshots = snapshots::list(&cluster).await?;
        let newest = snapshots.iter().rfind(|snapshot| snapshot.is_complete()).map(|snapshot| &snapshot.name);
        let unneeded = snapshots.iter().filter(|snapshot| Some(&snapshot.name) != newest && !is_needed(snapshot)).map(|snapshot| snapshot.name.as_str()).collect::<Vec<_>>();
        let deleting = self.machines.iter().filter(|(node, _)| !unneeded.is_empty() && self.topology.role(node) == Some(Role::Server)).map(async |(_, server)| {
            let command = [BINARY, "etcd-snapshot", "delete"].into_iter().chain(unneeded.iter().copied());
            Ok::<_, K3sError>(server.current().await?.root().exec(command).await.map(drop)?)
        });
        join_all(deleting).await.into_iter().collect::<Result<(), _>>()?;
        let left = snapshots::list(&cluster).await?.into_iter().map(|snapshot| snapshot.name).collect::<BTreeSet<_>>();
        Ok(snapshots.into_iter().filter(|snapshot| !left.contains(&snapshot.name)).collect())
    }
}

// --- [RESTORATION]

impl Members<'_> {
    pub async fn volumes(&self) -> Result<Vec<Volume>, K3sError> {
        let volumes = list::<PersistentVolume>(&self.connect().await?).await?.into_iter().map(|volume| {
            let name = volume.name_any();
            Volume { name, claim: volume.spec.and_then(|spec| spec.claim_ref).and_then(|claim| claim.namespace.zip(claim.name)) }
        });
        Ok(volumes.collect())
    }

    pub(crate) async fn halt(&self, first: &NodeName, Recovery { snapshot, stage }: &Recovery) -> Result<Token, K3sError> {
        let token = self.verify(first, &snapshot.name).await?;
        let halted = self.each(async |_, machine| members::halt(&machine, self.policy.grace).await).await;
        if halted.is_err() && *stage == Stage::Asked {
            drop(self.each(async |_, machine| members::begin(&machine, self.policy.answer).await).await);
        }
        halted.map(|()| token.clone())
    }

    pub(crate) async fn restore(&self, first: &NodeName, snapshot: &str, token: &Token) -> Result<(), K3sError> {
        let (machine, _) = self.install(first, token, &Phase::Voting).await?;
        let (machine, limit) = (machine.root(), self.policy.start.as_secs().max(1).to_string());
        machine.place([(TOMBSTONE, Content::Absent)]).await?;
        machine.exec(["timeout", &limit, BINARY, "server", "--cluster-reset", "--etcd-s3=false", &format!("--cluster-reset-restore-path={SNAPSHOTS}/{snapshot}")]).await?;
        let is_restored = Host::observe(&machine).await?.is_some_and(|host| host.is_reset());
        is_restored.ok_or_else(|| K3sError::Damaged { host: machine.host().into_owned(), name: snapshot.to_owned() })?;
        self.each(async |node, machine| if node == first { Ok(()) } else { members::clear(&machine).await }).await
    }

    async fn verify(&self, node: &NodeName, snapshot: &str) -> Result<&Token, K3sError> {
        let server = self.reach(node).await?;
        let read = async || Ok::<_, K3sError>(snapshots::on_disk(node, &server, snapshot).await?.pop());
        let copy = match (read().await?, &self.topology.cluster.snapshots) {
            (copy, Some(storage)) if copy.as_ref().is_none_or(|copy| copy.token.is_none()) => {
                storage.fetch(&server, snapshot, self.policy.start).await?;
                read().await?
            }
            (copy, _) => copy,
        };
        let (host, name) = (|| server.host().into_owned(), || snapshot.to_owned());
        let key = copy.ok_or_else(|| K3sError::OutOfReach { host: host(), name: name() })?.token.ok_or_else(|| K3sError::Damaged { host: host(), name: name() })?;
        self.tokens.opening(&key).ok_or_else(|| K3sError::UnknownToken { name: name(), token: key.clone() })
    }
}
