use core::future::ready;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project, Row, snapshots};
use zirbana_accounts::{Kind, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Standing, Submission};

use super::{Instance, PROVIDER, Properties, finished, is_on, marked, order};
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

    fn compare(found: &Observation<Self>, change: &Restore, _: Provider) -> Standing {
        match change {
            Restore::Running if !found.observed.stateful => Standing::Refused(Refusal::Unsupported("the snapshot lacks the requested runtime state")),
            Restore::Disk | Restore::Instance | Restore::Running => Standing::Differs,
        }
    }
}

#[derive(Deserialize)]
struct Taken {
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
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        let answered = |holder: Row| ready(holder.native.pointer("/config/volatile.uuid").is_some().ok_or_else(|| ProviderError::incomplete(PROVIDER, &holder.id)).map(|()| holder));
        snapshots(<Machine as Kind<Project>>::rows(project, None).and_then(answered).boxed())
    }

    fn id(_: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(place(request, owner))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Taken>(native)?;
        let (instance, name) = id.split_once('/').unwrap_or_default();
        let immutable = format!("{id}@{}", taken.created_at);
        let expires_at = taken.expires_at.filter(|at| *at > Timestamp::UNIX_EPOCH);
        let observed = Self { instance: instance.to_owned(), instance_owner: marked(taken.config.as_ref()), created_at: taken.created_at, expires_at, stateful: taken.stateful };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, immutable, Owner::named("snapshot", name), true, observed) })
    }

    async fn recover(project: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { finished(project, &place(request, owner)).await }

    async fn create(project: &Project, request: SnapshotRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &request.machine.identity.id;
        request.expires_at.is_none_or(|at| at > Timestamp::now()).ok_or_else(|| PROVIDER.refuse(id, "its snapshot would expire before it is taken"))?;
        let body = async {
            let (held, _) = project.unchanged(request.machine, Instance::immutable).await?;
            let holds_state = held.power() == PowerState::Running && held.expanded_config.as_ref().is_some_and(|config| is_on(config, "migration.stateful"));
            (!request.stateful || holds_state)
                .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a stateful snapshot needs a running instance with `migration.stateful`, which is set while it is stopped")))?;
            Ok::<_, ProviderError>(json!({ "name": Owner::name("snapshot", owner), "stateful": request.stateful, "expires_at": request.expires_at }))
        };
        order::<Self>(project, place(&request, owner), body).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, instance) = (&found.identity.id, &found.observed.instance);
        let path = ["instances", instance];
        let (held, etag) = project.client.versioned::<Instance>(&path, &[]).await?.ok_or_else(|| PROVIDER.refuse(instance, Refusal::Absent))?;
        (held.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("restoring a snapshot requires a stopped instance")))?;
        (*change == Restore::Disk || marked(held.settings.config.as_ref()) == found.observed.instance_owner)
            .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its configuration names an earlier owner of the instance. Restore the disk alone")))?;
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, instance))?;
        project.client.submit(Method::PUT, &path, Some(etag), Some(json!({ "restore": id, "disk_only": *change == Restore::Disk, "stateful": *change == Restore::Running }))).await
    }
}

fn place(request: &SnapshotRequest<'_>, owner: Uuid) -> String { format!("{}/{}", request.machine.identity.id, Owner::name("snapshot", owner)) }
