use core::fmt;
use std::error::Report;

use bollard::models::{Mount, MountType};
use futures::FutureExt;
use futures::future::{OptionFuture, join};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::duplex;
use tokio_util::io::SyncIoBridge;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::values::View;
use zirbana_backup::{Fetched, Selection};
use zirbana_docker::Docker;
use zirbana_object_storage::BucketArchive;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::backup::{Snapshot as DatabaseSnapshot, VerifiedRestore};
use zirbana_postgres::docker::{RecoveryEnd, rehearse};
use zirbana_postgres::pgbackrest;
use zirbana_registry::Client;
use zirbana_valkey::container::Dataset;
use zirbana_volumes::Summary;

use super::data::{Captured, Contents, bucket_error, declared, sources, summary};
use super::{ArchiveError, Archives, Selector, archiving, refused, volumes};
use crate::DeploymentError;
use crate::containers::volumes::holding;
use crate::definition::target::{Target, placement};
use crate::errors::both;
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::{ServiceTarget, object_storage};
use crate::state::work::continuity::{Data, Database};
use crate::state::{Snapshot, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, JsonSchema)]
pub struct Rehearsal {
    pub data: Data,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    #[serde(flatten)]
    pub trial: zirbana_backup::Rehearsal<Restored>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[schemars(rename = "Rehearsed")]
pub enum Restored {
    Postgres { source: DatabaseSnapshot, restored: VerifiedRestore },
    Recovered { end: RecoveryEnd },
    KeyValue { source: Dataset, keys: u64 },
    Bucket(BucketArchive),
    Volume(Summary),
}

impl fmt::Display for Rehearsal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { data, machine, trial: zirbana_backup::Rehearsal { name, instant, took, checked, .. } } = self;
        write!(out, "Restored `{data}` from `{name}` as of {instant}")?;
        machine.iter().try_for_each(|machine| write!(out, " on {machine}"))?;
        write!(out, " in {took:#}. ")?;
        match checked {
            Restored::Postgres { source, restored: VerifiedRestore { relations, rows, large_objects, changed, excluded } } => {
                writeln!(
                    out,
                    "An isolated server holds {relations} relations, {rows} rows and {large_objects} large objects of cluster {}. \
                     Rows, large objects, sequences and locale match the source, and PostgreSQL consistency checks passed.",
                    source.system
                )?;
                excluded.iter().try_for_each(|extension| writeln!(out, "The copy comes without {extension}"))?;
                changed.iter().try_for_each(|difference| writeln!(out, "{difference}"))
            }
            Restored::Recovered { end } => writeln!(out, "A server apart, on the disk of the original, replayed the log to {end}. PostgreSQL consistency checks of the database passed."),
            Restored::KeyValue { source: Dataset { engine, .. }, keys } =>
                writeln!(out, "The checksum of the copy matches, and an isolated server with {engine} loaded {keys} keys. Their number at the source is unknown, as apps went on writing."),
            Restored::Bucket(BucketArchive { objects, bytes }) =>
                writeln!(out, "A temporary bucket on its server held {objects} objects with {bytes} bytes. Their contents and properties match the archive."),
            Restored::Volume(Summary { files, bytes, uncovered, .. }) => {
                writeln!(out, "A temporary volume held {files} files with {bytes} bytes. Their paths, permissions and contents match those of the capture. Owners and attributes are not compared.")?;
                let left = Some(uncovered).filter(|uncovered| **uncovered > 0);
                left.into_iter().try_for_each(|uncovered| writeln!(out, "The archive also has {uncovered} pipes or devices, which are not compared either."))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVES]

pub(crate) async fn verify(run: &Run, document: &Document, environment: &Name, host: &Host, selector: &Selector, selection: &Selection, machine: Option<&Name>) -> Result<Rehearsal, DeploymentError> {
    let archives = Archives::holding(run, document, environment, host, Some((selector, selection))).await?;
    let operator = &archives.operator;
    let state = run.bounded(async || operator.state().await).await?;
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let data = sources(declared(&instances, volumes(archives.named))).into_keys().find(|data| selector.selects(data));
    let data = match (data, selector) {
        (Some(data), _) => data,
        (None, Selector::Database(database)) => database.clone().into(),
        (None, Selector::Resource(owner)) => return Err(refused(owner, "choose a declared volume or self-hosted bucket")),
    };
    let repository = run.bounded(async || archives.repository().await).await?;
    let fetching = run.bounded(async || {
        data.covered(&state).ok_or_else(|| refused(&data, "another resource owns its data or archive history"))?;
        let archive = repository.select(&data.subject(&state), selection).await?.ok_or_else(|| ArchiveError::Missing(Box::new(data.clone())))?;
        let contents = archive.read_description::<Contents>()?;
        contents.require(&data)?;
        Ok::<_, DeploymentError>((contents, repository.fetch(&archive, NamedTempFile::new()?).await?))
    });
    let (contents, fetched) = fetching.await?;
    let restoring = async |state: &Snapshot, fetched: Fetched| {
        let on = match &data {
            Data::Database(_) | Data::KeyValue(_) | Data::Keys { .. } | Data::Volume(_) => machine,
            Data::Bucket { .. } => {
                let serving = data.machine(state)?;
                machine.is_none_or(|machine| machine == serving).ok_or_else(|| refused(&data, "rehearse the bucket on its own server"))?;
                Some(serving)
            }
        };
        let docker = run.bounded(async || operator.docker(on, state).await).await?;
        let (rehearsal, proof) = fetched.rehearse(async |file| Box::pin(restore(run, operator, state, &docker, (&data, &contents, &file))).await).await?;
        Ok::<_, DeploymentError>((rehearsal, proof, on.cloned()))
    };
    let command = format!("backup test {data}");
    let (trial, proof, machine) = match &data {
        Data::Database(_) | Data::KeyValue(_) | Data::Keys { .. } => restoring(&state, fetched).await?,
        Data::Bucket { owner, .. } | Data::Volume(owner) => {
            let reads = data.server(&state).into_iter().chain([owner.clone()]).collect::<Vec<_>>();
            let temporary = matches!(data, Data::Bucket { .. }).then(|| owner.operation());
            let scope = zirbana_state::Scope::write(temporary).reading(reads.iter().map(claimed));
            operator.claimed(run, scope, &command, async |claim| restoring(&claim.state(), fetched).await).await?
        }
    };
    let recording = operator.claimed(run, zirbana_state::Scope::default().reading([Address::from(Segment::Backup)]), command, async |claim| {
        run.bounded(async || {
            claim.admit().await?;
            Ok(repository.record_rehearsal(proof).await?)
        })
        .await
    });
    recording.await?;
    Ok(Rehearsal { data, machine, trial })
}

// --- [INSTANTS]

pub(crate) async fn replay(run: &Run, document: &Document, environment: &Name, host: &Host, database: Database, (at, timeline): (Timestamp, Option<u32>)) -> Result<Rehearsal, DeploymentError> {
    let (archives, data) = (Archives::open(run, document, environment, host).await?, Data::from(database));
    let Data::Database(database) = &data else { return Err(refused(&data, "returns to an instant only where it is a PostgreSQL database")) };
    let server = (&*database.instance, Some(database.name.as_str()));
    let (machine, zirbana_backup::Rehearsal { name, took, checked: end, .. }) = replayed(run, &archives, server, pgbackrest::Target::Instant { at, timeline }).await?;
    let trial = zirbana_backup::Rehearsal { subject: database.subject(), name, instant: at, took, checked: Restored::Recovered { end } };
    Ok(Rehearsal { data, machine: Some(machine), trial })
}

pub(crate) async fn replay_newest(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name) -> Result<zirbana_backup::Rehearsal<RecoveryEnd>, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let (_, rehearsed) = replayed(run, &archives, (instance, None), pgbackrest::Target::Newest).await?;
    Ok(zirbana_backup::Rehearsal { instant: rehearsed.checked.committed.unwrap_or(rehearsed.instant), ..rehearsed })
}

async fn replayed(
    run: &Run,
    archives: &Archives<'_>,
    (instance, database): (&Name, Option<&str>),
    target: pgbackrest::Target,
) -> Result<(Name, zirbana_backup::Rehearsal<RecoveryEnd>), DeploymentError> {
    let (operator, named) = (&archives.operator, archives.named);
    let state = run.bounded(async || operator.state().await).await?;
    let (archiving, recovery) = archiving::recovery(run, operator, named, &state, instance, target).await?;
    let stored = state.writer(instance)?;
    let machine = stored.machine.ok_or_else(|| refused(instance, "stands on no machine of this environment"))?.name();
    let docker = run.bounded(async || operator.docker(Some(machine), &state).await).await?;
    let server = ServiceTarget { docker: &docker, project: &operator.project, stored, bound: run.parallel };
    let restoring = Box::pin(archiving::rehearse(run, operator, named, (server, database), (&archiving, &recovery)));
    let rehearsal = zirbana_backup::Rehearsal::timed(archiving::subject(instance.as_ref()), recovery.backup().label.clone(), recovery.backup().completed, restoring).await?;
    Ok((machine.clone(), rehearsal))
}

// --- [LIVE_DATA]

pub async fn recover(run: &Run, document: &Document, target: &Target, host: &Host, request: &Address) -> Result<Rehearsal, DeploymentError> {
    let environment = target.environment(document)?;
    let operator = Operator::connecting(run, document, environment, host).access(run).await?;
    run.bounded(async || {
        let (state, view) = (operator.state().await?, View { document, environment });
        let data = match environment {
            None => requested(view, &crate::definition::target::local_resources(document, &state.native())?.instances, request),
            Some(named) => requested(view, &placement(document, named, &state.native())?.resources.instances, request),
        }?;
        let capture = async |state: &Snapshot| {
            let machine = environment.map(|_| data.machine(state)).transpose()?;
            let docker = operator.docker(machine, state).await?;
            let captured = data.open((&docker, &operator.project, operator.home()), state, run.parallel).await?.capture(|_| false, drop).await?;
            Ok::<_, DeploymentError>((captured, machine.cloned(), docker))
        };
        let (Captured { at, contents, file }, machine, docker) = match environment {
            Some(_) => {
                let servers = data.server(&state).into_iter().collect::<Vec<_>>();
                let scope = zirbana_state::Scope::default().reading(servers.iter().map(claimed));
                operator.claimed(run, scope, format_args!("backup test {request}"), async |claim| capture(&claim.state()).await).await?
            }
            None => capture(&state).await?,
        };
        let restoring = Box::pin(restore(run, &operator, &state, &docker, (&data, &contents, &file)));
        let trial = zirbana_backup::Rehearsal::timed(data.subject(&state), request.to_string(), at, restoring).await?;
        Ok(Rehearsal { data, machine, trial })
    })
    .await
}

fn requested<P: ServicePlacement>(view: View<'_>, instances: &[Instance<P>], request: &Address) -> Result<Data, DeploymentError> {
    let missing = || refused(request, "choose a deployed `postgres()` or `kv()` of an app");
    let [Segment::App(app), Segment::Database(key) | Segment::Kv(key)] = request.segments() else { return Err(missing()) };
    let app = view.document.app(app).ok_or_else(missing)?;
    match Bindings::new(instances).get(view, app, key)?.ok_or_else(missing)? {
        Binding::Service(binding) =>
            Data::of(binding.instance, binding.share).ok_or_else(|| Database { instance: binding.instance.name().clone().into(), name: binding.share.object().to_owned() }.unmanaged()),
        Binding::Endpoint(endpoint) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", endpoint.owner))),
        Binding::Granted(contract) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", contract.producer))),
        Binding::Process(_) => Err(missing()),
    }
}

// --- [ISOLATED_STORAGE]

async fn restore(run: &Run, operator: &Operator<'_>, state: &Snapshot, docker: &Docker, (data, contents, file): (&Data, &Contents, &NamedTempFile)) -> Result<Restored, DeploymentError> {
    match (contents, data) {
        (Contents::Postgres(source), _) => {
            let rehearsing = run.bounded(async || {
                let registry = operator.registry()?;
                let image = image(docker, contents, (&registry, operator.repository())).await?;
                Ok::<_, DeploymentError>(Box::pin(rehearse(docker, &NAMESPACE, &image, File::from_std(file.reopen()?))).await?)
            });
            Ok(Restored::Postgres { source: source.clone(), restored: rehearsing.await? })
        }
        (Contents::KeyValue(source), _) => {
            let rehearsing = run.bounded(async || {
                let registry = operator.registry()?;
                let image = image(docker, contents, (&registry, operator.repository())).await?;
                Ok::<_, DeploymentError>(Box::pin(source.rehearse(docker, &NAMESPACE, &image, File::from_std(file.reopen()?))).await?)
            });
            Ok(Restored::KeyValue { source: source.clone(), keys: rehearsing.await? })
        }
        (Contents::Volume(captured), _) => {
            let returned = run.bounded(async || unpacked(docker, File::from_std(file.reopen()?)).await).await?;
            let differs = || {
                format!(
                    "came back from its archive as {} files with {} bytes, and other paths, permissions or contents than the {} files with {} bytes of the capture",
                    returned.files, returned.bytes, captured.files, captured.bytes
                )
            };
            (returned == *captured).then_some(Restored::Volume(returned)).ok_or_else(|| refused(data, differs()))
        }
        (Contents::Bucket(_), Data::Bucket { instance, owner, .. }) => {
            let service = ServiceTarget { docker, project: &operator.project, stored: state.writer(instance)?, bound: run.parallel };
            let rehearsing = object_storage::connected(service, async |server| {
                let name = format!("rehearsal-{}", Uuid::new_v5(&Uuid::NAMESPACE_OID, owner.to_string().as_bytes()).simple());
                server.rehearse(&name, file.path(), run.parallel, run.interrupted().map(drop)).await.map_err(bucket_error)
            });
            match rehearsing.await? {
                Some(archive) => Ok(Restored::Bucket(archive)),
                None => Err(run.ended(run.interrupted().await)),
            }
        }
        (Contents::Keys | Contents::Bucket(_), _) => Err(refused(data, "the archive holds another kind of data")),
    }
}

async fn unpacked(docker: &Docker, archive: File) -> Result<Summary, DeploymentError> {
    const ROOT: &str = "/volume";
    const BUFFER: usize = 1 << 16;
    let helper = holding(docker, Mount { typ: Some(MountType::VOLUME), target: Some(ROOT.to_owned()), ..Mount::default() }).await?;
    let (mut input, output) = duplex(BUFFER);
    let unpacking = helper.scoped(async move |helper| {
        docker.upload_archive(helper.id(), ROOT, archive).await?;
        docker.download_archive(helper.id(), &format!("{ROOT}/."), &mut input).await
    });
    let (unpacked, returned) = join(unpacking, summary(SyncIoBridge::new(output))).await;
    both(returned, unpacked.map_err(DeploymentError::from)).map(|(returned, _)| returned)
}

pub(super) async fn image(docker: &Docker, contents: &Contents, (registry, kept): (&Client, Option<&Reference>)) -> Result<String, DeploymentError> {
    let reference = contents.image().ok_or_else(|| refused("the archive", "it names no image to load it with"))??;
    let platform = docker.daemon().await?.platform;
    let image = match docker.image(&reference.to_string(), Some(&platform)).await? {
        Some(image) => image,
        None => {
            let copying = kept.zip(reference.digest()).map(async |(repository, digest)| match registry.find(&repository.clone_with_digest(digest.to_owned())).await? {
                Some(copy) => Ok::<_, DeploymentError>(Some(docker.acquire(&copy, Some(&platform)).await?)),
                None => Ok(None),
            });
            let copied = OptionFuture::from(copying).await.transpose().unwrap_or_else(|failure| {
                tracing::warn!(error = %Report::new(failure), image = %reference, "could not take the copy in the registry of the environment");
                None
            });
            match copied.flatten() {
                Some(image) => image,
                None => docker.acquire(&registry.resolve(&reference).await?.image, Some(&platform)).await?,
            }
        }
    };
    Ok(image.id.to_string())
}
