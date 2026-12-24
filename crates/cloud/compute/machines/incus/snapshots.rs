use std::collections::BTreeMap;

use jiff::Timestamp;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, ProviderError, Submission};

use super::{PROVIDER, Project, name_of, owner, refused};
use crate::machines::{MachineIdentity, PowerState};
use crate::resource::remove;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceSnapshot {
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub stateful: bool,
}

#[serde_as]
#[derive(Deserialize)]
struct Snapshot {
    name: String,
    created_at: Timestamp,
    expires_at: Option<Timestamp>,
    stateful: bool,
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
}

impl Snapshot {
    fn describe(&self, machine: MachineIdentity<'_>) -> Observation<InstanceSnapshot> {
        let allocation = self.name.strip_prefix("snapshot-").and_then(|id| id.parse().ok());
        let immutable = format!("{}/{}@{}", machine.immutable, self.name, self.created_at);
        Observation::new(&self.name, immutable, allocation, true, InstanceSnapshot { created_at: self.created_at, expires_at: self.expires_at, stateful: self.stateful })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    pub async fn read_instance_snapshot(&self, machine: MachineIdentity<'_>, lookup: Lookup<'_>) -> Result<Option<Observation<InstanceSnapshot>>, ProviderError> {
        self.identified(machine).await?;
        let label = name_of("snapshot", lookup);
        Ok(self.instance_snapshot(machine, &label).await?.map(|snapshot| snapshot.describe(machine)))
    }

    pub async fn create_instance_snapshot(&self, machine: MachineIdentity<'_>, allocation: Uuid, stateful: bool, expires_at: Option<Timestamp>) -> Result<Submission, ProviderError> {
        machine.owner.ok_or_else(|| refused(machine.id, "creating a snapshot requires the machine's recorded owner"))?;
        let held = self.identified(machine).await?;
        (!stateful || held.value.power() == PowerState::Running).ok_or_else(|| refused(machine.id, "a stateful snapshot needs a running instance"))?;
        let label = name_of("snapshot", Lookup::Owner(allocation));
        let body = json!({ "name": label, "stateful": stateful, "expires_at": expires_at });
        let operation = self.client.submit(Method::POST, &["instances", machine.id, "snapshots"], None, Some(&body)).await?;
        Ok(Submission::new(label, operation))
    }

    pub async fn restore_instance_snapshot(&self, machine: MachineIdentity<'_>, snapshot: &Identity, stateful: bool) -> Result<Submission, ProviderError> {
        machine.owner.ok_or_else(|| refused(machine.id, "restoring a snapshot requires the machine's recorded owner"))?;
        let held = self.identified(machine).await?;
        (held.value.power() == PowerState::Stopped).ok_or_else(|| refused(machine.id, "restoring a snapshot requires a stopped instance"))?;
        let saved_state = self.recorded_snapshot(machine, snapshot).await?;
        (!stateful || saved_state).ok_or_else(|| refused(&snapshot.id, "the snapshot lacks the requested runtime state"))?;
        let etag = held.etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, machine.id))?;
        let body = json!({ "restore": snapshot.id, "stateful": stateful });
        let operation = self.client.submit(Method::PUT, &["instances", machine.id], Some(etag), Some(&body)).await?;
        Ok(Submission::new(machine.id, operation))
    }

    pub async fn delete_instance_snapshot(&self, machine: MachineIdentity<'_>, snapshot: &Observation<InstanceSnapshot>) -> Result<Submission, ProviderError> {
        machine.owner.ok_or_else(|| refused(machine.id, "deleting a snapshot requires the machine's recorded owner"))?;
        self.identified(machine).await?;
        let id = &snapshot.identity.id;
        let found = self.instance_snapshot(machine, id).await?.map(|native| native.describe(machine));
        remove(snapshot, PROVIDER, found, async |_| self.client.submit(Method::DELETE, &["instances", machine.id, "snapshots", id], None, None::<&Value>).await).await
    }

    pub(crate) async fn recorded_snapshot(&self, machine: MachineIdentity<'_>, snapshot: &Identity) -> Result<bool, ProviderError> {
        let held = self.instance_snapshot(machine, &snapshot.id).await?.ok_or_else(|| refused(&snapshot.id, "it does not exist"))?;
        (held.describe(machine).identity == *snapshot).ok_or_else(|| refused(&snapshot.id, "it no longer has its recorded identity"))?;
        (owner(&held.config)? == machine.owner).then_some(held.stateful).ok_or_else(|| refused(&snapshot.id, "the snapshot has another machine owner"))
    }

    async fn instance_snapshot(&self, machine: MachineIdentity<'_>, label: &str) -> Result<Option<Snapshot>, ProviderError> {
        let found = self.client.find::<Snapshot>(&["instances", machine.id, "snapshots", label]).await?.map(|found| found.value);
        found.as_ref().is_none_or(|found| found.name == label).then_some(found).ok_or_else(|| refused(label, "Incus returned another instance snapshot"))
    }
}
