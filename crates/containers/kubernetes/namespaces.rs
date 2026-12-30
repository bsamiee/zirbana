use core::ops::ControlFlow;

use futures::future::{join, join_all, join3, join4};
use itertools::{Either, Itertools};
use k8s_openapi::api::core::v1::{self, PersistentVolumeClaim, Pod, Service, ServiceAccount};
use kube::ResourceExt;
use kube::api::{ListParams, ObjectMeta};
use nonempty_collections::NEVec;
use tokio::time::Instant;

use crate::client::{Namespace, Owner};
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::Object;
use crate::proposal::Finding;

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

    pub async fn propose(&self) -> Result<Vec<Finding>, KubernetesError> {
        let named = |name: &str| ListParams::default().fields(&format!("metadata.name={name}"));
        let (own, account) = (named(&self.name), named(ACCOUNT));
        let answers =
            join4(self.rehearse(self.object()), self.rehearse_watch::<v1::Namespace>(&own), self.rehearse_watch::<ServiceAccount>(&account), self.rehearse_end::<v1::Namespace>(&self.name)).await;
        <[_; 4]>::from(answers).into_iter().flatten().map(Finding::of).collect()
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
        NEVec::try_from_vec(others).map_or(Ok(()), |objects| Err(KubernetesError::Shared { namespace: self.name.clone(), objects }))?;
        NEVec::try_from_vec(claims).map_or(Ok(()), |claims| Err(KubernetesError::Retained { namespace: self.name.clone(), claims }))?;
        let released = join_all(self.tasks().await?.into_iter().map(|(task, _)| task.remove())).await;
        released.into_iter().collect::<Result<(), _>>()?;
        self.remove::<v1::Namespace>(&self.name).await?;
        self.vacated(&self.name, deadline, remainder).await
    }

    pub async fn others(&self) -> Result<Vec<ObjectName>, KubernetesError> {
        let (pods, claims, services) = join3(self.contents::<Pod>(), self.contents::<PersistentVolumeClaim>(), self.contents::<Service>()).await;
        let ((_, pods), (_, claims), (_, services)) = (pods?, claims?, services?);
        Ok([pods, claims, services].concat())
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

const ACCOUNT: &str = "default";

fn remainder(namespace: &v1::Namespace) -> String {
    let conditions = namespace.status.iter().flat_map(|status| status.conditions.iter().flatten());
    conditions.filter(|condition| condition.status == "True").find_map(|condition| condition.message.clone()).unwrap_or_else(|| "its contents are still being removed".to_owned())
}
