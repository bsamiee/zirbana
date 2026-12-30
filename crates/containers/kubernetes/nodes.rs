use core::{net::IpAddr, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{self, NodeCondition, NodeSystemInfo, Pod, Taint};
use kube::api::{DeleteParams, EvictParams, ListParams, Patch, PatchParams, Preconditions};
use kube::core::Status;
use kube::{Api, ResourceExt};
use serde_json::json;
use tokio::time::{Instant, sleep};

use crate::client::Cluster;
use crate::errors::KubernetesError;
use crate::objects::instant;
use crate::obstacles::is_ended;

// --- [VALUES] --------------------------------------------------------------------------

const OUT_OF_SERVICE: &str = "node.kubernetes.io/out-of-service";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NODES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    NotReady { reason: String, since: Option<Timestamp> },
    Silent { since: Option<Timestamp> },
}

impl Readiness {
    fn of(conditions: &[NodeCondition]) -> Self {
        let Some(condition) = conditions.iter().find(|condition| condition.type_ == "Ready") else { return Self::Silent { since: None } };
        let since = condition.last_transition_time.as_ref().map(instant);
        match condition.status.as_str() {
            "True" => Self::Ready,
            "False" => Self::NotReady { reason: condition.message.clone().or_else(|| condition.reason.clone()).unwrap_or_default(), since },
            _ => Self::Silent { since },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub name: String,
    pub uid: String,
    pub readiness: Readiness,
    pub is_schedulable: bool,
    pub is_out_of_service: bool,
    pub internal_addresses: Vec<IpAddr>,
    pub external_addresses: Vec<IpAddr>,
    pub system: NodeSystemInfo,
    pub conditions: Vec<NodeCondition>,
}

impl From<v1::Node> for Node {
    fn from(node: v1::Node) -> Self {
        let (name, uid) = (node.name_any(), node.uid().unwrap_or_default());
        let (spec, status) = (node.spec.unwrap_or_default(), node.status.unwrap_or_default());
        let addresses = |kind: &str| status.addresses.iter().flatten().filter(|address| address.type_ == kind).filter_map(|address| address.address.parse().ok()).collect();
        let (internal_addresses, external_addresses) = (addresses("InternalIP"), addresses("ExternalIP"));
        let conditions = status.conditions.unwrap_or_default();
        Self {
            name,
            uid,
            readiness: Readiness::of(&conditions),
            is_schedulable: spec.unschedulable != Some(true),
            is_out_of_service: spec.taints.iter().flatten().any(|taint| taint.key == OUT_OF_SERVICE),
            internal_addresses,
            external_addresses,
            system: status.node_info.unwrap_or_default(),
            conditions,
        }
    }
}

// --- [OCCUPANTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum Loss {
    #[display("data in an `emptyDir` volume")]
    LocalData,
    #[display("the progress of a run that ends by itself")]
    Progress,
    #[display("the pod itself, as no controller replaces it")]
    Unmanaged,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Occupancy {
    #[display("runs")]
    Running,
    #[display("is ending")]
    Terminating,
    #[display("has to stay for now: {_0}")]
    Postponed(String),
    #[display("cannot be evicted: {_0}")]
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("pod `{name}` in `{namespace}` {occupancy}{}{}", if losses.is_empty() { "" } else { ", and its eviction loses " }, losses.iter().format(" and "))]
pub struct Occupant {
    pub namespace: String,
    pub name: String,
    pub uid: String,
    pub losses: BTreeSet<Loss>,
    pub occupancy: Occupancy,
}

impl Occupant {
    fn of(pod: &Pod) -> Option<Self> {
        let controller = pod.owner_references().iter().find(|owner| owner.controller == Some(true));
        let is_bound = pod.annotations().contains_key("kubernetes.io/config.mirror") || controller.is_some_and(|controller| controller.kind == "DaemonSet");
        let has_local_data = pod.spec.iter().flat_map(|spec| spec.volumes.iter().flatten()).any(|volume| volume.empty_dir.is_some());
        let losses = match pod.spec.as_ref().and_then(|spec| spec.restart_policy.as_deref()) {
            Some("Never" | "OnFailure") => BTreeSet::from([Loss::Progress]),
            _ => has_local_data.then_some(Loss::LocalData).into_iter().chain(controller.is_none().then_some(Loss::Unmanaged)).collect(),
        };
        let occupancy = if pod.metadata.deletion_timestamp.is_some() { Occupancy::Terminating } else { Occupancy::Running };
        (!is_bound && !is_ended(pod)).then(|| Self { namespace: pod.namespace().unwrap_or_default(), name: pod.name_any(), uid: pod.uid().unwrap_or_default(), losses, occupancy })
    }

    fn may_leave(&self) -> bool {
        match self.occupancy {
            Occupancy::Terminating | Occupancy::Postponed(_) => true,
            Occupancy::Running => self.losses.contains(&Loss::Progress),
            Occupancy::Refused(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drain {
    pub within: Duration = Duration::from_mins(10),
    pub accepts: BTreeSet<Loss> = BTreeSet::new(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NODES]

impl Cluster {
    pub async fn nodes(&self) -> Result<Vec<Node>, KubernetesError> { Ok(self.members().list(&ListParams::default()).await?.items.into_iter().map(Node::from).collect()) }

    pub async fn node(&self, name: &str) -> Result<Option<Node>, KubernetesError> { Ok(self.members().get_opt(name).await?.map(Node::from)) }

    pub async fn remove_node(&self, name: &str, uid: &str) -> Result<(), KubernetesError> {
        let params = DeleteParams { preconditions: Some(Preconditions { uid: Some(uid.to_owned()), resource_version: None }), ..DeleteParams::default() };
        match self.members().delete_opt(name, &params).await {
            Err(kube::Error::Api(refusal)) if refusal.is_conflict() => Ok(()),
            deleted => Ok(deleted.map(drop)?),
        }
    }

    fn members(&self) -> Api<v1::Node> { Api::all(self.api().clone()) }
}

// --- [SCHEDULING]

impl Cluster {
    pub async fn cordon(&self, node: &str) -> Result<(), KubernetesError> { Ok(self.members().cordon(node).await.map(drop)?) }

    pub async fn uncordon(&self, node: &str) -> Result<(), KubernetesError> { Ok(self.members().uncordon(node).await.map(drop)?) }

    pub async fn take_out_of_service(&self, node: &str) -> Result<(), KubernetesError> {
        let taint = Taint { key: OUT_OF_SERVICE.to_owned(), value: Some("nodeshutdown".to_owned()), effect: "NoExecute".to_owned(), time_added: None };
        self.revise_taints(node, |taints| (!taints.iter().any(|taint| taint.key == OUT_OF_SERVICE)).then(|| taints.iter().chain([&taint]).cloned().collect())).await
    }

    pub async fn return_to_service(&self, node: &str) -> Result<(), KubernetesError> {
        self.revise_taints(node, |taints| taints.iter().any(|taint| taint.key == OUT_OF_SERVICE).then(|| taints.iter().filter(|taint| taint.key != OUT_OF_SERVICE).cloned().collect())).await
    }

    async fn revise_taints(&self, node: &str, revise: impl Fn(&[Taint]) -> Option<Vec<Taint>>) -> Result<(), KubernetesError> {
        loop {
            let current = self.members().get(node).await?;
            let Some(taints) = revise(&current.spec.and_then(|spec| spec.taints).unwrap_or_default()) else { break Ok(()) };
            let change = json!({ "metadata": { "resourceVersion": current.metadata.resource_version }, "spec": { "taints": taints } });
            match self.members().patch(node, &PatchParams::default(), &Patch::Merge(change)).await {
                Err(kube::Error::Api(refusal)) if refusal.is_conflict() => (),
                revised => break Ok(revised.map(drop)?),
            }
        }
    }
}

// --- [EVICTION]

impl Cluster {
    pub async fn occupants(&self, node: &str) -> Result<Vec<Occupant>, KubernetesError> {
        let pods = Api::<Pod>::all(self.api().clone()).list(&ListParams::default().fields(&format!("spec.nodeName={node}"))).await?;
        Ok(pods.iter().filter_map(Occupant::of).collect())
    }

    pub async fn drain(&self, node: &str, Drain { within, accepts }: &Drain) -> Result<Vec<Occupant>, KubernetesError> {
        const PAUSE: Duration = Duration::from_secs(1);
        let begun = Instant::now();
        self.cordon(node).await?;
        loop {
            let evictions = self.occupants(node).await?.into_iter().map(async |occupant| match occupant.occupancy {
                Occupancy::Running if occupant.losses.is_subset(accepts) => self.evict(occupant).await,
                Occupancy::Running | Occupancy::Terminating | Occupancy::Postponed(_) | Occupancy::Refused(_) => Ok(occupant),
            });
            let occupants = join_all(evictions).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            if !occupants.iter().any(Occupant::may_leave) || begun.elapsed() >= *within {
                break Ok(occupants);
            }
            sleep(PAUSE).await;
        }
    }

    async fn evict(&self, occupant: Occupant) -> Result<Occupant, KubernetesError> {
        let preconditions = Preconditions { uid: Some(occupant.uid.clone()), resource_version: None };
        let params = EvictParams { delete_options: Some(DeleteParams { preconditions: Some(preconditions), ..DeleteParams::default() }), ..EvictParams::default() };
        let evicted = Api::<Pod>::namespaced(self.api().clone(), &occupant.namespace).evict(&occupant.name, &params).await.map_err(KubernetesError::from);
        let occupancy = match evicted {
            Ok(refusal) if refusal.is_failure() => Occupancy::Refused(refusal.message),
            Ok(_) => Occupancy::Terminating,
            Err(failure) => match failure.status() {
                Some(status) if status.is_not_found() || cause(status, "NamespaceTerminating").is_some() => Occupancy::Terminating,
                Some(status) => match cause(status, "DisruptionBudget") {
                    Some(budget) => Occupancy::Postponed(budget.to_owned()),
                    None if failure.is_transient() => Occupancy::Postponed(status.message.clone()),
                    None => Occupancy::Refused(status.message.clone()),
                },
                None => return Err(failure),
            },
        };
        Ok(Occupant { occupancy, ..occupant })
    }
}

fn cause<'status>(status: &'status Status, reason: &str) -> Option<&'status str> {
    status.details.iter().flat_map(|details| &details.causes).find(|cause| cause.reason == reason).map(|cause| cause.message.as_str())
}
