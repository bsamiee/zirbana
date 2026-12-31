use core::fmt;
use std::error::Report;

use futures::FutureExt;
use futures::future::join;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::duplex;
use tokio_util::io::SyncIoBridge;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::values::View;
use zirbana_backup::Selection;
use zirbana_docker::{Docker, ProjectClient};
use zirbana_object_storage::BucketArchive;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::backup::{self, VerifiedRestore};
use zirbana_postgres::docker::{RecoveryEnd, rehearse};
use zirbana_postgres::pgbackrest;
use zirbana_registry::Client;
use zirbana_state::Scope;
use zirbana_valkey::container::Dataset;
use zirbana_volumes::Summary;

use super::data::{Captured, Contents, bucket_error, declared, sources, summary};
use super::{ArchiveError, Archives, archiving, refused, volumes};
use crate::DeploymentError;
use crate::definition::target::placement;
use crate::errors::both;
use crate::operator::{Context, Operator};
use crate::services::{ServiceTarget, object_storage};
use crate::state::work::continuity::{Data, Database, Selector};
use crate::state::{Snapshot, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Rehearsal {
    pub data: Data,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    #[serde(flatten)]
    pub trial: zirbana_backup::Rehearsal<Restored>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[schemars(rename = "Rehearsed")]
pub enum Restored {
    Postgres { source: backup::Snapshot, restored: VerifiedRestore },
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

impl Operator<'_> {
    pub(crate) async fn rehearse(&self, selector: &Selector, selection: &Selection, machine: Option<&Name>) -> Result<Rehearsal, DeploymentError> {
        let (archives, state) = (Archives::holding(self, Some((selector, selection))).await?, self.state().await?);
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
        let data = sources(declared(&instances, volumes(self.environment))).into_keys().find(|data| selector.selects(data));
        let data = match (data, selector) {
            (Some(data), _) => data,
            (None, Selector::Database(database)) => database.clone().into(),
            (None, Selector::Resource(owner)) => return Err(refused(owner, "choose a declared volume or self-hosted bucket")),
        };
        let fetching = self.run.bounded(async || {
            let repository = archives.repository().await?;
            data.covered(&state).ok_or_else(|| refused(&data, "another resource owns its data or archive history"))?;
            let archive = repository.select(&data.subject(&state), selection).await?.ok_or_else(|| ArchiveError::Missing(Box::new(data.clone())))?;
            let contents = archive.read_description::<Contents>()?;
            contents.require(&data)?;
            Ok::<_, DeploymentError>((repository, contents, repository.fetch(&archive, NamedTempFile::new()?).await?))
        });
        let (repository, contents, fetched) = fetching.await?;
        let command = format!("backup test {data}");
        let scope = match &data {
            Data::Database(_) | Data::KeyValue(_) | Data::Keys { .. } => Scope::default(),
            Data::Volume(owner) => Scope::default().reading([claimed(owner)]),
            Data::Bucket { owner, .. } => Scope::write([owner.operation()]).reading(data.server(&state).iter().chain([owner]).map(claimed)),
        };
        let restoring = self.claimed(scope, &command, async |claimed| {
            let state = claimed.state();
            let on = match &data {
                Data::Database(_) | Data::KeyValue(_) | Data::Keys { .. } | Data::Volume(_) => machine,
                Data::Bucket { .. } => {
                    let serving = data.machine(&state)?;
                    machine.is_none_or(|machine| machine == serving).ok_or_else(|| refused(&data, "rehearse the bucket on its own server"))?;
                    Some(serving)
                }
            };
            let docker = self.run.bounded(async || Context::docker(self, on, &state).await).await?;
            let (trial, proof) = fetched.rehearse(async |file| Box::pin(self.restore_apart(&state, &docker, &data, &contents, &file)).await).await?;
            Ok((trial, proof, on.cloned()))
        });
        let (trial, proof, machine) = restoring.await?;
        let recording = self.claimed(Scope::default().reading([Address::from(Segment::Backup)]), command, async |claimed| {
            let recording = self.run.bounded(async || {
                claimed.claim.admit().await?;
                Ok(repository.record_rehearsal(proof).await?)
            });
            recording.await
        });
        recording.await?;
        Ok(Rehearsal { data, machine, trial })
    }
}

// --- [INSTANTS]

impl Operator<'_> {
    pub(crate) async fn rehearse_instant(&self, selector: &Selector, at: Timestamp, timeline: Option<u32>) -> Result<Rehearsal, DeploymentError> {
        let data = if let Selector::Database(database) = selector { Some(Data::from(database.clone())) } else { None };
        let Some(data @ Data::Database(database)) = &data else { return Err(refused(selector, "returns to an instant only where it is a PostgreSQL database")) };
        let (machine, zirbana_backup::Rehearsal { name, took, checked: end, .. }) =
            self.rehearse_recovery(&database.instance, Some(&database.name), pgbackrest::Target::Instant { at, timeline }).await?;
        let trial = zirbana_backup::Rehearsal { subject: database.subject(), name, instant: at, took, checked: Restored::Recovered { end } };
        Ok(Rehearsal { data: data.clone(), machine: Some(machine), trial })
    }

    pub(crate) async fn rehearse_server(&self, instance: &Name) -> Result<zirbana_backup::Rehearsal<RecoveryEnd>, DeploymentError> {
        let (_, rehearsed) = self.rehearse_recovery(instance, None, pgbackrest::Target::Newest).await?;
        Ok(zirbana_backup::Rehearsal { instant: rehearsed.checked.committed.unwrap_or(rehearsed.instant), ..rehearsed })
    }

    async fn rehearse_recovery(&self, instance: &Name, database: Option<&str>, target: pgbackrest::Target) -> Result<(Name, zirbana_backup::Rehearsal<RecoveryEnd>), DeploymentError> {
        let state = self.state().await?;
        let (archiving, recovery) = self.recovery(&state, instance, target).await?;
        let stored = state.writer(instance)?;
        let machine = stored.machine.ok_or_else(|| refused(instance, "stands on no machine of this environment"))?.name();
        let docker = self.run.bounded(async || Context::docker(self, Some(machine), &state).await).await?;
        let server = ServiceTarget { docker: &docker, stored };
        let restoring = Box::pin(self.replay(server, database, &archiving, &recovery));
        let rehearsal = zirbana_backup::Rehearsal::timed(archiving::subject(instance.as_ref()), recovery.backup().label.clone(), recovery.backup().completed, restoring).await?;
        Ok((machine.clone(), rehearsal))
    }
}

// --- [LIVE_DATA]

impl Context<'_> {
    pub async fn rehearse_live(&self, request: &Address) -> Result<Rehearsal, DeploymentError> {
        let rehearsing = self.run.bounded(async || {
            let state = self.state().await?;
            let data = match self.environment {
                None => requested(self.view, &crate::definition::target::local_resources(self.document, &state.native())?.instances, request),
                Some(environment) => requested(self.view, &placement(self.document, environment, &state.native())?.resources.instances, request),
            }?;
            let capture = async |state: &Snapshot| {
                let machine = self.environment.map(|_| data.machine(state)).transpose()?;
                let docker = self.docker(machine, state).await?;
                let captured = data.open(&docker, self.home(), state).await?.capture(|_| false, drop).await?;
                Ok::<_, DeploymentError>((captured, machine.cloned(), docker))
            };
            let (Captured { at, contents, file }, machine, docker) = match self.environment {
                Some(_) => {
                    let scope = Scope::default().reading(data.server(&state).iter().map(claimed));
                    self.claimed(scope, format_args!("backup test {request}"), async |claimed| capture(&claimed.state()).await).await?
                }
                None => capture(&state).await?,
            };
            let restoring = Box::pin(self.restore_apart(&state, &docker, &data, &contents, &file));
            let trial = zirbana_backup::Rehearsal::timed(data.subject(&state), request.to_string(), at, restoring).await?;
            Ok(Rehearsal { data, machine, trial })
        });
        rehearsing.await
    }
}

fn requested<P: ServicePlacement>(view: View<'_>, instances: &[Instance<P>], request: &Address) -> Result<Data, DeploymentError> {
    let missing = || refused(request, "choose a deployed `postgres()` or `kv()` of an app");
    let [Segment::App(app), Segment::Database(key) | Segment::Kv(key)] = request.segments() else { return Err(missing()) };
    let app = view.document.apps.find(app).ok_or_else(missing)?;
    match Bindings::new(instances).get(view, app, key)?.ok_or_else(missing)? {
        Binding::Service(binding) =>
            Data::of(binding.instance, binding.share).ok_or_else(|| Database { instance: binding.instance.name().clone().into(), name: binding.share.object().to_owned() }.unmanaged()),
        Binding::Endpoint(endpoint) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", endpoint.owner))),
        Binding::Granted(contract) => Err(refused(request, format_args!("its data belongs to `{}`, who archives it", contract.producer))),
        Binding::Process(_) => Err(missing()),
    }
}

// --- [ISOLATED_STORAGE]

impl Context<'_> {
    async fn restore_apart(&self, state: &Snapshot, docker: &ProjectClient, data: &Data, contents: &Contents, file: &NamedTempFile) -> Result<Restored, DeploymentError> {
        let run = self.run;
        if let (Contents::Bucket(_), Data::Bucket { instance, owner, .. }) = (contents, data) {
            let service = ServiceTarget { docker, stored: state.writer(instance)? };
            let rehearsing = object_storage::connected(service, async |server| {
                let name = format!("rehearsal-{}", Uuid::new_v5(&Uuid::NAMESPACE_OID, owner.to_string().as_bytes()).simple());
                server.rehearse(&name, file.path(), run.parallel, run.interrupted().map(drop)).await.map_err(bucket_error)
            });
            return match rehearsing.await? {
                Some(archive) => Ok(Restored::Bucket(archive)),
                None => Err(run.ended(run.interrupted().await)),
            };
        }
        let restoring = run.bounded(async || {
            let (image, archive) = (async || image(docker, contents, (&*self.registry()?, self.repository().map(AsRef::as_ref))).await, file.reopen()?);
            match contents {
                Contents::Postgres(source) => Ok(Restored::Postgres { source: source.clone(), restored: Box::pin(rehearse(docker, &image().await?, File::from_std(archive))).await? }),
                Contents::KeyValue(source) => Ok(Restored::KeyValue { source: source.clone(), keys: Box::pin(source.rehearse(docker, &image().await?, File::from_std(archive))).await? }),
                Contents::Volume(captured) => {
                    const BUFFER: usize = 1 << 16;
                    let (extracted, output) = duplex(BUFFER);
                    let (extracted, returned) = join(docker.rehearse_extraction(archive, extracted), summary(SyncIoBridge::new(output))).await;
                    let (returned, _) = both(returned, extracted.map_err(DeploymentError::from))?;
                    let differs = format_args!(
                        "came back from its archive as {} files with {} bytes, and other paths, permissions or contents than the {} files with {} bytes of the capture",
                        returned.files, returned.bytes, captured.files, captured.bytes
                    );
                    if returned == *captured { Ok(Restored::Volume(returned)) } else { Err(refused(data, differs)) }
                }
                Contents::Keys | Contents::Bucket(_) => Err(refused(data, "the archive holds another kind of data")),
            }
        });
        restoring.await
    }
}

pub(super) async fn image(docker: &Docker, contents: &Contents, (registry, kept): (&Client, Option<&Reference>)) -> Result<String, DeploymentError> {
    let reference = contents.image().ok_or_else(|| refused("the archive", "it names no image to load it with"))??;
    let platform = docker.daemon().await?.platform;
    if let Some(image) = docker.image(&reference.to_string(), Some(&platform)).await? {
        return Ok(image.id.to_string());
    }
    let copying = async {
        let Some((repository, digest)) = kept.zip(reference.digest()) else { return Ok(None) };
        let Some(copy) = registry.find(&repository.clone_with_digest(digest.to_owned())).await? else { return Ok(None) };
        Ok::<_, DeploymentError>(Some(docker.acquire(&copy, Some(&platform)).await?))
    };
    let copied = copying.await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), image = %reference, "could not take the copy in the registry of the environment");
        None
    });
    let image = match copied {
        Some(image) => image,
        None => docker.acquire(&registry.resolve(&reference).await?.image, Some(&platform)).await?,
    };
    Ok(image.id.to_string())
}
