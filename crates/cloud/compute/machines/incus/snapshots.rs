use core::future::ready;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Native, Project, Row, snapshots};
use zirbana_accounts::{Comparison, Difference, Guarantees, Idempotency, Kind, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Submission, SyncStatus};

use super::devices::Properties;
use super::{Instance, PROVIDER};
use crate::machines::{Machine, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceSnapshot {
    pub instance: String,
    pub instance_owner: Option<Owner>,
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

impl SnapshotRequest<'_> {
    fn id(&self, owner: Uuid) -> String { format!("{}/{}", self.machine.identity.id, Owner::name("snapshot", owner)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restore {
    Disk,
    Instance,
    Running,
}

impl Resource for InstanceSnapshot {
    type Request<'input> = SnapshotRequest<'input>;
    type Change<'input> = Restore;

    const KIND: &'static str = "instance snapshot";

    fn compare(snapshot: &Observation<Self>, change: &Restore, _: Provider, (): ()) -> Comparison {
        let status = match change {
            Restore::Running if !snapshot.observed.stateful => SyncStatus::Refused(Refusal::Unsupported("the snapshot lacks the requested runtime state")),
            Restore::Disk | Restore::Instance | Restore::Running => SyncStatus::OutOfSync,
        };
        Comparison::of(status, Difference::new("restored", change, ()))
    }
}

#[derive(Deserialize)]
struct Snapshot {
    created_at: Timestamp,
    expires_at: Option<Timestamp>,
    #[serde(default)]
    stateful: bool,
    config: Option<Properties>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for InstanceSnapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["instances", "snapshots"], query: &[] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        let answered = |row: Row| ready(PROVIDER.decode::<Instance>(&row.native).and_then(|instance| instance.identified(&row.id)).map(|_| row));
        snapshots(<Machine as Kind<Project>>::rows(project, None).and_then(answered).boxed())
    }

    fn id(_: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(request.id(owner))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let snapshot = PROVIDER.decode::<Snapshot>(native)?;
        let (instance, name) = id.split_once('/').ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?;
        let observed = Self {
            instance: instance.to_owned(),
            instance_owner: snapshot.config.as_ref().and_then(Properties::owner),
            created_at: snapshot.created_at,
            expires_at: snapshot.expires_at.filter(|at| *at > Timestamp::UNIX_EPOCH),
            stateful: snapshot.stateful,
        };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, format!("{id}@{}", snapshot.created_at), Owner::named("snapshot", name), true, observed) })
    }

    async fn find_order(project: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { project.ordered(&request.id(owner)).await }

    async fn create(project: &Project, request: SnapshotRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &request.machine.identity.id;
        request.expires_at.is_none_or(|at| at > Timestamp::now()).ok_or_else(|| PROVIDER.refuse(id, "its snapshot would expire before it is taken"))?;
        let body = async {
            let (instance, _) = project.current::<_, Instance>(request.machine).await?;
            let holds_state = instance.power() == PowerState::Running && instance.expanded_config.as_ref().is_some_and(|config| config.is_on("migration.stateful"));
            (!request.stateful || holds_state)
                .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a stateful snapshot needs a running instance with `migration.stateful`, which is set while it is stopped")))?;
            Ok::<_, ProviderError>(json!({ "name": Owner::name("snapshot", owner), "stateful": request.stateful, "expires_at": request.expires_at }))
        };
        project.order::<Self>(request.id(owner), body).await
    }

    async fn apply(project: &Project, snapshot: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, name) = (&snapshot.identity.id, &snapshot.observed.instance);
        let path = ["instances", name];
        let (instance, etag) = project.client.versioned::<Instance>(&path, &[]).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Absent))?;
        (instance.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(name, Refusal::State("restoring a snapshot requires a stopped instance")))?;
        (*change == Restore::Disk || instance.settings.config.as_ref().and_then(Properties::owner) == snapshot.observed.instance_owner)
            .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its configuration names an earlier owner of the instance. Restore the disk alone")))?;
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
        project.client.submit(Method::PUT, &path, Some(etag), Some(json!({ "restore": id, "disk_only": *change == Restore::Disk, "stateful": *change == Restore::Running }))).await
    }
}
