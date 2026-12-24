use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::Project;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Resource, Standing, Submission, Supplier};

use super::{PROVIDER, instances, native, unchanged};
use crate::machines::{Machine, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceSnapshot {
    pub instance: String,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub stateful: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SnapshotRequest<'input> {
    pub machine: &'input Observation<Machine>,
    pub stateful: bool,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StatefulRestore(pub bool);

impl Resource for InstanceSnapshot {
    type Request<'input> = SnapshotRequest<'input>;
    type Change<'input> = StatefulRestore;

    fn compare(found: &Observation<Self>, change: &StatefulRestore, _: Provider) -> Standing {
        if change.0 && !found.observed.stateful { Standing::Refused(Refusal::Unsupported("the snapshot lacks the requested runtime state")) } else { Standing::Differs }
    }
}

#[serde_as]
#[derive(Debug, Deserialize)]
pub(super) struct Native {
    name: String,
    created_at: Timestamp,
    #[serde(default)]
    expires_at: Option<Timestamp>,
    #[serde(default)]
    stateful: bool,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
}

impl Native {
    fn observe(self, instance: &str) -> Observation<InstanceSnapshot> {
        let owner = self.name.strip_prefix("snapshot-").and_then(|id| id.parse().ok()).map(Owner::Request);
        let id = format!("{instance}/{}", self.name);
        let origin = self.config.get("volatile.uuid").map_or(instance, String::as_str);
        let immutable = format!("{origin}/{}@{}", self.name, self.created_at);
        let expires_at = self.expires_at.filter(|at| *at > self.created_at);
        let observed = InstanceSnapshot { instance: instance.to_owned(), created_at: self.created_at, expires_at, stateful: self.stateful };
        Observation { name: Some(self.name), ..Observation::new(id, immutable, owner, true, observed) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<InstanceSnapshot> for Project {
    fn list(&self) -> Discovery<'_, InstanceSnapshot> {
        let held = instances(self).map_ok(|instance| {
            let name = instance.name;
            stream::iter(instance.snapshots.into_iter().map(move |snapshot| Ok(snapshot.observe(&name))))
        });
        held.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<InstanceSnapshot>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<InstanceSnapshot>::list(self)).await,
            Lookup::Id(id) => {
                let (instance, name) = parts(id)?;
                Ok(self.client.find::<Native>(&["instances", instance, "snapshots", name], &[]).await?.map(|found| found.value.observe(instance)))
            }
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: SnapshotRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, name) = (&request.machine.identity.id, Lookup::Owner(owner).name("snapshot"));
        let held = unchanged(self, request.machine).await?;
        (!request.stateful || held.value.power() == PowerState::Running).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a stateful snapshot needs a running instance")))?;
        let body = json!({ "name": name, "stateful": request.stateful, "expires_at": request.expires_at });
        let operation = self.client.submit(Method::POST, &["instances", id, "snapshots"], None, Some(&body)).await?;
        Ok(Submission::new(format!("{id}/{name}"), operation))
    }

    async fn apply(&self, found: &Observation<InstanceSnapshot>, change: &<InstanceSnapshot as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (instance, name) = parts(&found.identity.id)?;
        let held = native(self, instance).await?.ok_or_else(|| PROVIDER.refuse(instance, Refusal::Absent))?;
        (held.value.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("restoring a snapshot requires a stopped instance")))?;
        let etag = held.etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, instance))?;
        self.client.submit(Method::PUT, &["instances", instance], Some(etag), Some(&json!({ "restore": name, "stateful": change.0 }))).await
    }

    async fn delete(&self, found: &Observation<InstanceSnapshot>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (instance, name) = parts(&found.identity.id)?;
        self.client.submit(Method::DELETE, &["instances", instance, "snapshots", name], None, None::<&Value>).await
    }
}

fn parts(id: &str) -> Result<(&str, &str), ProviderError> { id.split_once('/').ok_or_else(|| PROVIDER.refuse(id, "a snapshot is named by its instance and its own name")) }
