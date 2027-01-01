use core::ops::ControlFlow;

use futures::FutureExt;
use futures::future::{join, join3};
use itertools::{Either, Itertools};
use k8s_openapi::api::core::v1::{self, PersistentVolumeClaim, Pod, Service, ServiceAccount};
use kube::ResourceExt;
use kube::api::{ListParams, ObjectMeta};
use nonempty_collections::NEVec;
use tokio::time::Instant;

use crate::client::{Namespace, Owner};
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::{Object, each};
use crate::proposal::Finding;

// --- [VALUES] --------------------------------------------------------------------------

const ACCOUNT: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceStatus {
    pub uid: String,
    pub owner: Option<Owner>,
    pub is_ending: bool,
}

impl From<v1::Namespace> for NamespaceStatus {
    fn from(namespace: v1::Namespace) -> Self { Self { uid: namespace.uid().unwrap_or_default(), owner: Owner::read(namespace.labels()), is_ending: namespace.metadata.deletion_timestamp.is_some() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn observe(&self) -> Result<Option<NamespaceStatus>, KubernetesError> { Ok(self.objects::<v1::Namespace>().get_opt(&self.name).await?.map(NamespaceStatus::from)) }

    pub async fn others(&self) -> Result<Vec<ObjectName>, KubernetesError> {
        let (pods, claims, services) = join3(self.contents::<Pod>(), self.contents::<PersistentVolumeClaim>(), self.contents::<Service>()).await;
        let ((_, pods), (_, claims), (_, services)) = (pods?, claims?, services?);
        Ok([pods, claims, services].concat())
    }

    pub async fn propose(&self) -> Result<Vec<Finding>, KubernetesError> {
        let named = |name: &str| ListParams::default().fields(&format!("metadata.name={name}"));
        let (own, account) = (named(&self.name), named(ACCOUNT));
        let lifecycle = [
            self.rehearse(self.object()).boxed(),
            self.rehearse_watch::<v1::Namespace>(&own).boxed(),
            self.rehearse_watch::<ServiceAccount>(&account).boxed(),
            self.rehearse_end::<v1::Namespace>(&self.name).boxed(),
        ];
        Finding::all(lifecycle).await
    }

    pub async fn create(&self, deadline: Instant) -> Result<(), KubernetesError> {
        self.vacated(&self.name, deadline, remainder).await?;
        self.apply(self.object()).await?;
        self.settle(ACCOUNT, deadline, |account: Option<ServiceAccount>| {
            account.map_or_else(|| ControlFlow::Continue("the cluster refuses every pod before it has made this account".to_owned()), |_| ControlFlow::Break(Ok(())))
        })
        .await
    }

    pub async fn terminate(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let (others, claims) = join(self.others(), self.contents::<PersistentVolumeClaim>()).await;
        let (others, (claims, _)) = (others?, claims?);
        NEVec::try_from_vec([others, claims].concat()).map_or(Ok(()), |objects| Err(KubernetesError::Occupied { namespace: self.name.clone(), objects }))?;
        each(self.tasks().await?, |(task, _)| task.remove()).await?;
        self.remove::<v1::Namespace>(&self.name).await?;
        self.vacated(&self.name, deadline, remainder).await
    }

    async fn contents<K: Object>(&self) -> Result<(Vec<ObjectName>, Vec<ObjectName>), KubernetesError> {
        let objects = self.objects::<K>().list(&ListParams::default()).await?;
        Ok(objects.iter().partition_map(|object| {
            let name = ObjectName::of::<K>(object.name_any());
            if self.owner.owns(Some(object.labels())) { Either::Left(name) } else { Either::Right(name) }
        }))
    }

    fn object(&self) -> v1::Namespace { v1::Namespace { metadata: ObjectMeta { name: Some(self.name.clone()), ..ObjectMeta::default() }, ..v1::Namespace::default() } }
}

fn remainder(namespace: &v1::Namespace) -> String {
    let conditions = namespace.status.iter().flat_map(|status| status.conditions.iter().flatten());
    conditions.filter(|condition| condition.status == "True").find_map(|condition| condition.message.clone()).unwrap_or_else(|| "its contents are still being removed".to_owned())
}
