use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use k8s_openapi::api::core::v1::{
    Event, NFSVolumeSource, ObjectReference, PersistentVolume, PersistentVolumeClaim, PersistentVolumeClaimSpec, PersistentVolumeClaimStatus, PersistentVolumeSpec, Pod, VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::ResourceExt;
use kube::api::{ListParams, Patch, PatchParams};
use nonempty_collections::NEVec;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::delete;
use crate::pods::{Reading, observed};
use crate::program::claims;
use crate::quotas::quantity;

// --- [VALUES] --------------------------------------------------------------------------

const STORAGE: &str = "storage";
const UNMEASURED: NonZero<u64> = NonZero::<u64>::MIN;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Claim {
    pub name: String,
    pub access: AccessMode,
    pub storage: Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display, derive_more::FromStr)]
#[expect(clippy::enum_variant_names, reason = "Kubernetes names the access modes of a volume so")]
pub enum AccessMode {
    ReadWriteOncePod,
    ReadWriteOnce,
    ReadWriteMany,
    ReadOnlyMany,
}

impl AccessMode {
    pub const fn is_shared(self) -> bool { matches!(self, Self::ReadWriteMany | Self::ReadOnlyMany) }

    pub(crate) fn widest(claim: &PersistentVolumeClaim) -> Self {
        let modes = claim.spec.iter().flat_map(|spec| spec.access_modes.iter().flatten());
        modes.filter_map(|mode| mode.parse().ok()).max().unwrap_or(Self::ReadWriteOnce)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Storage {
    Provisioned { class: Option<String>, bytes: NonZero<u64> },
    Nfs { server: String, path: String, options: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimStatus {
    pub uid: String,
    pub class: Option<String>,
    pub binding: Binding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    AwaitsConsumer,
    Pending(Option<String>),
    Bound { volume: String, bytes: Option<u64>, resize: Option<String> },
    Lost { volume: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn provide(&self, claim: &Claim) -> Result<ClaimStatus, KubernetesError> {
        let (volume, request) = self.declared(claim);
        if let Some(volume) = volume {
            let volume = self.apply(volume).await?;
            if volume.status.as_ref().and_then(|status| status.phase.as_deref()) == Some("Released") {
                let unclaimed = Patch::Merge(json!({ "spec": { "claimRef": { "uid": null, "resourceVersion": null } } }));
                self.objects::<PersistentVolume>().patch(&volume.name_any(), &PatchParams::default(), &unclaimed).await?;
            }
        }
        self.status(self.apply(request).await?).await
    }

    pub async fn claim(&self, name: &str) -> Result<Option<ClaimStatus>, KubernetesError> {
        OptionFuture::from(self.owned::<PersistentVolumeClaim>(name).await?.map(|claim| self.status(claim))).await.transpose()
    }

    pub async fn consumers(&self, claim: &str) -> Result<Vec<String>, KubernetesError> { Ok(self.mounting(claim, |pod| !pod.is_ended).await?.iter().map(ResourceExt::name_any).collect()) }

    pub async fn delete_claim(&self, name: &str, uid: &str, deadline: Instant) -> Result<(), KubernetesError> {
        if self.identified(name, uid).await?.is_some() {
            self.release(name, deadline).await?;
            vacant(name, &self.mounting(name, |pod| !pod.is_ended || pod.node.is_some()).await?)?;
            delete(&self.objects::<PersistentVolumeClaim>(), name, uid).await?;
            self.vacated(name, deadline, |_: &PersistentVolumeClaim| "the cluster has not let go of it yet".to_owned()).await?;
        }
        self.remove::<PersistentVolume>(&self.volume_name(name)).await.or_else(|failure| failure.denied().map(drop))
    }

    pub(crate) async fn mounting(&self, claim: &str, counts: impl Fn(Reading<'_>) -> bool) -> Result<Vec<Pod>, KubernetesError> {
        let mounts = |pod: &Pod| pod.spec.as_ref().is_some_and(|spec| claims(spec).any(|name| name == claim));
        Ok(self.objects::<Pod>().list(&ListParams::default()).await?.into_iter().filter(|pod| mounts(pod) && counts(pod.into())).collect())
    }

    pub(crate) async fn identified(&self, name: &str, uid: &str) -> Result<Option<PersistentVolumeClaim>, KubernetesError> {
        let claim = self.owned::<PersistentVolumeClaim>(name).await?;
        let is_same = claim.as_ref().is_none_or(|claim| claim.metadata.uid.as_deref() == Some(uid));
        is_same.then_some(claim).ok_or_else(|| KubernetesError::Replaced { object: ObjectName::of::<PersistentVolumeClaim>(name) })
    }

    pub(crate) fn declared(&self, Claim { name, access, storage }: &Claim) -> (Option<PersistentVolume>, PersistentVolumeClaim) {
        let access_modes = Some(vec![access.to_string()]);
        let metadata = |name: String| ObjectMeta { name: Some(name), ..ObjectMeta::default() };
        let (class, bytes, volume) = match storage {
            Storage::Provisioned { class, bytes } => (class.clone(), *bytes, None),
            Storage::Nfs { server, path, options } => {
                let spec = PersistentVolumeSpec {
                    access_modes: access_modes.clone(),
                    capacity: Some(size(UNMEASURED)),
                    claim_ref: Some(ObjectReference { name: Some(name.clone()), namespace: Some(self.name.clone()), ..ObjectReference::default() }),
                    mount_options: Some(options.clone()),
                    nfs: Some(NFSVolumeSource { path: path.clone(), read_only: Some(*access == AccessMode::ReadOnlyMany), server: server.clone() }),
                    persistent_volume_reclaim_policy: Some("Retain".to_owned()),
                    storage_class_name: Some(String::new()),
                    ..PersistentVolumeSpec::default()
                };
                (Some(String::new()), UNMEASURED, Some(PersistentVolume { metadata: metadata(self.volume_name(name)), spec: Some(spec), status: None }))
            }
        };
        let spec = PersistentVolumeClaimSpec {
            access_modes,
            resources: Some(VolumeResourceRequirements { limits: None, requests: Some(size(bytes)) }),
            storage_class_name: class,
            volume_name: volume.as_ref().map(ResourceExt::name_any),
            ..PersistentVolumeClaimSpec::default()
        };
        (volume, PersistentVolumeClaim { metadata: metadata(name.clone()), spec: Some(spec), status: None })
    }

    fn volume_name(&self, claim: &str) -> String { format!("{}.{claim}", self.name) }

    async fn status(&self, claim: PersistentVolumeClaim) -> Result<ClaimStatus, KubernetesError> {
        let uid = claim.metadata.uid.unwrap_or_default();
        let PersistentVolumeClaimSpec { storage_class_name: class, volume_name, .. } = claim.spec.unwrap_or_default();
        let PersistentVolumeClaimStatus { capacity, conditions, phase, .. } = claim.status.unwrap_or_default();
        let volume = volume_name.unwrap_or_default();
        let binding = match phase.as_deref() {
            Some("Bound") => {
                let capacity = capacity.as_ref().and_then(|capacity| capacity.get(STORAGE)).map(|Quantity(bytes)| quantity(bytes)).transpose()?;
                let resize = conditions.into_iter().flatten().find(|condition| condition.status == "True");
                Binding::Bound { volume, bytes: capacity.as_ref().and_then(ToPrimitive::to_u64), resize: resize.map(|condition| condition.message.unwrap_or(condition.type_)) }
            }
            Some("Lost") => Binding::Lost { volume },
            Some(_) | None => {
                let events = self.events(&format!("involvedObject.uid={uid}")).await?;
                match events.into_iter().max_by_key(observed) {
                    Some(Event { reason: Some(reason), .. }) if matches!(reason.as_str(), "WaitForFirstConsumer" | "WaitForPodScheduled") => Binding::AwaitsConsumer,
                    event => Binding::Pending(event.and_then(|event| event.message.or(event.reason))),
                }
            }
        };
        Ok(ClaimStatus { uid, class, binding })
    }
}

pub(crate) fn vacant(claim: &str, pods: &[Pod]) -> Result<(), KubernetesError> {
    NEVec::try_from_vec(pods.iter().map(ResourceExt::name_any).collect()).map_or(Ok(()), |pods| Err(KubernetesError::InUse { claim: claim.to_owned(), pods }))
}

fn size(bytes: NonZero<u64>) -> BTreeMap<String, Quantity> { [(STORAGE.to_owned(), Quantity(bytes.to_string()))].into() }
