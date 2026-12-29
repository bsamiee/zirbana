use core::fmt;
use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::values::View;
use zirbana_docker::{Docker, Project};
use zirbana_object_storage::tenants::{Tenancy, TenantChange};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::backup::{Snapshot as DatabaseSnapshot, VerifiedRestore};
use zirbana_postgres::docker::rehearse;
use zirbana_registry::Client;
use zirbana_valkey::container::Dataset;

use super::data::{Captured, Contents, Data, Database, bucket_error, declared, sources};
use super::{ArchiveId, Archives, Selector, archive_id, refused, volumes};
use crate::DeploymentError;
use crate::definition::target::{Target, placement};
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::{ServiceTarget, object_storage};
use crate::state::{Snapshot, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Rehearsal {
    pub data: Data,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    pub restored: Restored,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[schemars(rename = "Rehearsed")]
pub enum Restored {
    Postgres { source: DatabaseSnapshot, restored: VerifiedRestore },
    KeyValue { source: Dataset, keys: u64 },
    Files { bytes: u64 },
}

impl fmt::Display for Rehearsal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { data, archive, version, machine, restored } = self;
        let place = fmt::from_fn(|line| {
            archive.iter().try_for_each(|archive| write!(line, " from archive {}", archive_id(*archive, version.as_deref())))?;
            line.write_str(if matches!(restored, Restored::Files { .. }) { " in temporary storage" } else { " in an isolated server" })?;
            machine.iter().try_for_each(|machine| write!(line, " on {machine}"))
        });
        match restored {
            Restored::Postgres { source, restored: VerifiedRestore { relations, rows, large_objects, changed } } => {
                writeln!(
                    out,
                    "Restored `{data}` as captured on cluster {} at {}{place}. It holds {relations} relations, {rows} rows and {large_objects} large objects. \
                     Rows, large objects, sequences and locale match the source, and PostgreSQL consistency checks passed.",
                    source.system, source.captured
                )?;
                changed.iter().try_for_each(|difference| writeln!(out, "{difference}"))
            }
            Restored::KeyValue { source: Dataset { engine, captured, .. }, keys } => writeln!(
                out,
                "Restored `{data}` as captured on {engine} at {captured}{place}. \
                 The checksum of the copy matches, and the server loaded {keys} keys. Their number at the source is unknown, as apps went on writing."
            ),
            Restored::Files { bytes } => writeln!(out, "Restored {data}{place}. Verified {bytes} archive bytes"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVES]

pub(crate) async fn verify(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    selector: &Selector,
    (selected, scratch): (&ArchiveId, Uuid),
    machine: Option<&Name>,
) -> Result<Rehearsal, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let operator = &archives.operator;
    let state = run.bounded(async || operator.state().await).await?;
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let data = sources(declared(&instances, volumes(archives.named))).into_keys().find(|data| selector.selects(data));
    let data = match (data, selector) {
        (Some(data), _) => data,
        (None, Selector::Database(database)) => Data::Database(database.clone()),
        (None, Selector::Resource(owner)) => return Err(refused(owner, "choose a declared volume or self-hosted bucket")),
    };
    let repository = run.bounded(async || archives.repository().await).await?;
    let reading = run.bounded(async || {
        data.covered(&state).ok_or_else(|| refused(&data, "another resource owns its data or archive history"))?;
        let archive = selected.find(repository, data.subject(&state), || DeploymentError::NoArchive(Box::new(data.clone()))).await?;
        let (contents, file) = archives.read(&data, &archive).await?;
        Ok::<_, DeploymentError>((Captured { at: archive.captured, contents, file }, archive))
    });
    let (captured, archive) = reading.await?;
    let restoring = async |state: &Snapshot| {
        let on = match &data {
            Data::Database(_) | Data::Keys { .. } | Data::Volume(_) => machine,
            Data::Bucket { .. } => {
                let serving = data.machine(state)?;
                machine.is_none_or(|machine| machine == serving).ok_or_else(|| refused(&data, "rehearse the bucket on its own server"))?;
                Some(serving)
            }
        };
        let docker = run.bounded(async || operator.docker(on, state).await).await?;
        Ok::<_, DeploymentError>((restore(run, operator, state, &docker, (&data, &captured), scratch).await?, on.cloned()))
    };
    let command = format!("backup test {data}");
    let (restored, on) = match &data {
        Data::Database(_) | Data::Keys { .. } => restoring(&state).await?,
        Data::Bucket { owner, .. } | Data::Volume(owner) => {
            let reads = data.server(&state).into_iter().chain([owner.clone()]).collect::<Vec<_>>();
            let scope = zirbana_state::Scope::default().reading(reads.iter().map(claimed));
            operator.claimed(run, scope, &command, async |claim| restoring(&claim.state()).await).await?
        }
    };
    let recording = operator.claimed(run, zirbana_state::Scope::default().reading([Address::from(Segment::Backup)]), command, async |claim| {
        run.bounded(async || {
            claim.admit().await?;
            Ok(repository.record_rehearsal(&archive).await?)
        })
        .await
    });
    recording.await?;
    Ok(Rehearsal { data, archive: Some(archive.id), version: archive.version, machine: on, restored })
}

// --- [LIVE_DATA]

pub async fn recover(run: &Run, document: &Document, target: &Target, host: &Host, request: &Address) -> Result<Rehearsal, DeploymentError> {
    let environment = target.environment(document)?;
    let operator = Operator::connecting(run, document, environment, host).access(run).await?;
    run.bounded(async || {
        let (state, view) = (operator.state().await?, View { document, environment });
        let data = Data::Database(match environment {
            None => requested(view, &crate::definition::target::local_resources(document, &state.native())?.instances, request),
            Some(named) => requested(view, &placement(document, named, &state.native())?.resources.instances, request),
        }?);
        let capture = async |state: &Snapshot| {
            let machine = environment.map(|_| data.machine(state)).transpose()?;
            let docker = operator.docker(machine, state).await?;
            let captured = data.open(&docker, &operator.project, state, run.parallel).await?.capture(|_| false, drop).await?;
            Ok::<_, DeploymentError>((captured, machine.cloned(), docker))
        };
        let (captured, machine, docker) = match environment {
            Some(_) => {
                let servers = data.server(&state).into_iter().collect::<Vec<_>>();
                let scope = zirbana_state::Scope::default().reading(servers.iter().map(claimed));
                operator.claimed(run, scope, format_args!("backup test {request}"), async |claim| capture(&claim.state()).await).await?
            }
            None => capture(&state).await?,
        };
        let restored = restore(run, &operator, &state, &docker, (&data, &captured), Uuid::new_v4()).await?;
        Ok(Rehearsal { data, archive: None, version: None, machine, restored })
    })
    .await
}

fn requested<P: ServicePlacement>(view: View<'_>, instances: &[Instance<P>], request: &Address) -> Result<Database, DeploymentError> {
    let missing = || refused(request, "choose a deployed `postgres()` or `kv()` of an app");
    let [Segment::App(app), Segment::Database(key) | Segment::Kv(key)] = request.segments() else { return Err(missing()) };
    let app = view.document.app(app).ok_or_else(missing)?;
    match Bindings::new(instances).get(view, app, key)?.ok_or_else(missing)? {
        Binding::Service(binding) =>
            Database::of(binding.instance, binding.share).ok_or_else(|| Database { instance: binding.instance.name().clone(), name: binding.share.object().to_owned() }.unmanaged()),
        Binding::Endpoint(endpoint) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", endpoint.owner))),
        Binding::Granted(contract) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", contract.producer))),
        Binding::Process(_) => Err(missing()),
    }
}

// --- [ISOLATED_STORAGE]

async fn restore(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    docker: &Docker,
    (data, Captured { contents, file, .. }): (&Data, &Captured),
    scratch: Uuid,
) -> Result<Restored, DeploymentError> {
    let name = format!("rehearsal-{}", scratch.simple());
    let bytes = file.as_file().metadata()?.len();
    match (contents, data) {
        (Contents::Postgres(source), _) => {
            let rehearsing = run.bounded(async || {
                let image = image(docker, contents, &operator.registry()?).await?;
                Ok::<_, DeploymentError>(Box::pin(rehearse(docker, &NAMESPACE, &image, source, File::from_std(file.reopen()?))).await?)
            });
            Ok(Restored::Postgres { source: source.clone(), restored: rehearsing.await? })
        }
        (Contents::KeyValue(source), _) => {
            let rehearsing = run.bounded(async || {
                let image = image(docker, contents, &operator.registry()?).await?;
                Ok::<_, DeploymentError>(Box::pin(source.rehearse(docker, &NAMESPACE, &image, File::from_std(file.reopen()?))).await?)
            });
            Ok(Restored::KeyValue { source: source.clone(), keys: rehearsing.await? })
        }
        (Contents::Volume, _) => volume(run, docker, &operator.project, &name, file).await.map(|()| Restored::Files { bytes }),
        (Contents::Bucket(_), Data::Bucket { instance, .. }) => {
            let service = ServiceTarget { docker, project: &operator.project, stored: state.services.stored(instance)?, bound: run.parallel };
            bucket(run, service, &name, file.path()).await.map(|()| Restored::Files { bytes })
        }
        (Contents::Keys | Contents::Bucket(_), _) => Err(refused(data, "the archive holds another kind of data")),
    }
}

pub(super) async fn image(docker: &Docker, contents: &Contents, registry: &Client) -> Result<String, DeploymentError> {
    let reference = contents.image().ok_or_else(|| refused("the archive", "it names no image to load it with"))??;
    let platform = docker.daemon().await?.platform;
    let image = match docker.image(&reference.to_string(), Some(&platform)).await? {
        Some(image) => image,
        None => docker.acquire(&registry.resolve(&reference).await?.0, Some(&platform)).await?,
    };
    Ok(image.id.to_string())
}

async fn volume(run: &Run, docker: &Docker, project: &Project, name: &str, file: &NamedTempFile) -> Result<(), DeploymentError> {
    let volume = run.bounded(async || docker.named_volume(project, project.container_name(name), name, None).await.map_err(DeploymentError::from)).await?;
    let restored = run.bounded(async || Ok::<_, DeploymentError>(docker.extract_volume(project, &volume, file.reopen()?).await?)).await;
    DeploymentError::cleaned(restored, docker.remove_observed_volume(&volume).await.map_err(DeploymentError::from))
}

async fn bucket(run: &Run, service: ServiceTarget<'_>, name: &str, archive: &Path) -> Result<(), DeploymentError> {
    object_storage::connected(service, async |server| {
        let create = BTreeMap::from([(Tenancy::from(name), vec![TenantChange::CreateBucket])]);
        run.bounded(async || DeploymentError::all(server.apply(&create, run.parallel).await.into_values().map(|(_, failure)| failure.into()))).await?;
        let store = server.storage();
        let restoring = run.bounded(async || {
            let plan = store.plan_bucket_restore(name, archive, run.parallel).await.map_err(bucket_error)?;
            store.restore_bucket(name, archive, &plan, run.parallel).await.map(drop).map_err(bucket_error)
        });
        let restored = restoring.await;
        let removed = async {
            store.empty(name).await?;
            Ok(store.delete_bucket(name).await?)
        }
        .await;
        DeploymentError::cleaned(restored, removed)
    })
    .await
}
