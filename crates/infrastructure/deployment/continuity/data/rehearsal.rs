use std::{collections::BTreeMap, path::Path};

use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana_backup::Archive;
use zirbana_object_storage::tenants::{Tenancy, TenantChange};

use super::restoration::open;
use super::{Contents, Data, bucket_error, refused};
use crate::DeploymentError;
use crate::continuity::{Archives, repository};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::placement;
use crate::requests::backups::ArchiveId;
use crate::services::{ServiceTarget, object_storage};
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn verify(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    owner: &Address,
    selected: ArchiveId,
    machine: Option<&Name>,
) -> Result<(Archive, Option<Name>), DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let operator = &archives.operator;
    let state = operator.state().await?;
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let source = super::subjects(&instances, archives.named.volumes.iter().map(|volume| (&volume.id).into()))
        .find(|source| source.owner() == owner)
        .ok_or_else(|| refused(owner, "choose a declared volume or self-hosted bucket"))?;
    let server = source.server(&state);
    let reads = core::iter::once(owner).chain(server.as_ref()).map(crate::state::claimed);
    let scope = zirbana_state::Scope::default().reading(reads);
    operator
        .claimed(run, scope, format_args!("backup test {owner}"), async |claim| {
            let held = claim.state();
            let on = match &source {
                Data::Volume(_) => machine,
                Data::Bucket { instance, .. } => {
                    let on = operator.machine_of(instance, &held)?;
                    (machine.is_none() || on == machine).then_some(on).ok_or_else(|| refused(owner, "rehearse the bucket on its own server"))?
                }
            };
            let repository = archives.repository().await?;
            let archive = super::restoration::select(repository, &held, owner, selected).await?;
            Box::pin(rehearse(run, operator, &held, &source, (repository, &archive), on, Uuid::new_v4())).await?;
            Ok((archive, on.cloned()))
        })
        .await
}

pub(crate) async fn restore(run: &Run, operator: &Operator<'_>, state: &Snapshot, source: &Data, archive: &Archive, on: Option<&Name>, scratch: Uuid) -> Result<(), DeploymentError> {
    let policy = operator.environment.and_then(|environment| environment.backup.as_ref()).ok_or_else(|| refused(source.owner(), "no backup destination is configured"))?;
    let repository = repository(&operator.document.backend, &operator.name(), &policy.store, operator.supplier_accounts().await?).await?;
    Box::pin(rehearse(run, operator, state, source, (&repository, archive), on, scratch)).await
}

async fn rehearse(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    source: &Data,
    (repository, archive): (&zirbana_backup::Repository, &Archive),
    on: Option<&Name>,
    scratch: Uuid,
) -> Result<(), DeploymentError> {
    (source.covered(state) && archive.subject == super::subject(&super::archived_owner(state, source.owner())))
        .then_some(())
        .ok_or_else(|| refused(source.owner(), "the archive belongs to another resource"))?;
    let (contents, file) = open(repository, source, archive).await?;
    let name = format!("rehearsal-{}", scratch.simple());
    match (source, contents) {
        (Data::Volume(_), Contents::Volume) => {
            let docker = operator.docker(on, state).await?;
            let project = &operator.project;
            let held = docker.named_volume(project, project.container_name(&name), &name, None).await?;
            let restored = async { Ok(docker.extract_volume(project, &held, file.reopen()?).await?) }.await;
            DeploymentError::cleaned(restored, docker.remove_observed_volume(&held).await.map_err(DeploymentError::from))?;
        }
        (Data::Bucket { instance, .. }, Contents::Bucket(_)) => {
            let machine = operator.machine_of(instance, state)?;
            let docker = operator.docker(machine, state).await?;
            let service = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(instance)?, bound: run.parallel };
            bucket(service, &name, file.path(), run).await?;
        }
        _ => return Err(refused(source.owner(), "the archive holds another resource kind")),
    }
    Ok(repository.rehearsed(archive).await?)
}

async fn bucket(service: ServiceTarget<'_>, name: &str, archive: &Path, run: &Run) -> Result<(), DeploymentError> {
    object_storage::connected(service, async |server| {
        let create = BTreeMap::from([(Tenancy::from(name), vec![TenantChange::CreateBucket])]);
        if let Some((_, failure)) = server.apply(&create, run.parallel).await.into_values().next() {
            return Err(failure.into());
        }
        let store = server.storage();
        let restored = async {
            let plan = store.plan_bucket_restore(name, archive, run.parallel).await.map_err(bucket_error)?;
            store.restore_bucket(name, archive, &plan, run.parallel).await.map(drop).map_err(bucket_error)
        }
        .await;
        let removed = async {
            store.empty(name).await?;
            Ok(store.delete_bucket(name).await?)
        }
        .await;
        DeploymentError::cleaned(restored, removed)
    })
    .await
}
