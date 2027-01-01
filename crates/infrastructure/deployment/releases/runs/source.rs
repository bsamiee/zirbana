use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::{io, sync::Arc};

use futures::future::{OptionFuture, join_all, join3};
use serde::{Deserialize, Serialize};
use serde_with::{Bytes, serde_as};
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana_build::{ArchivedTree, WorkingTree};
use zirbana_filesystem::existing;
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure, Value, unless_held};

use super::{Record, RunState};
use crate::DeploymentError;
use crate::host::{Host, Sql};
use crate::operator::{Claimed, Context, Operator};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Archive {
    tree: ArchivedTree,
    sql: Sql,
    #[serde_as(as = "BTreeMap<_, Bytes>")]
    programs: BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Retained {
    document: Document,
    archive: Option<Blob>,
}

pub(crate) struct Deployed {
    pub(crate) document: Document,
    pub(crate) host: Host,
    pub(crate) revision: Uuid,
    running: BTreeMap<Id<{ Kind::App }>, Uuid>,
    waiting: BTreeMap<Address, Uuid>,
    _folder: Option<TempDir>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub(super) async fn unpacked(&self, runs: &Partition, archive: Option<&Blob>) -> Result<(Self, Option<TempDir>), DeploymentError> {
        let Some(archive) = archive else { return Ok((self.clone(), None)) };
        let bytes = runs.open(archive).await?;
        let Archive { tree, sql, programs } = spawn_blocking(move || ciborium::from_reader(bytes.as_slice())).await.map_err(io::Error::other)?.map_err(io::Error::other)?;
        let folder = tree.materialize().await?;
        let placing = programs.into_iter().map(async |(path, bytes)| {
            let path = folder.path().join(path);
            fs_err::tokio::create_dir_all(path.parent().unwrap_or(folder.path())).await?;
            fs_err::tokio::write(path, bytes).await
        });
        join_all(placing).await.into_iter().collect::<io::Result<()>>()?;
        let host = Self { sql: Some(Arc::new(sql)), retained: Some(archive.clone()), ..self.staged(folder.path().to_path_buf()) };
        Ok((host, Some(folder)))
    }
}

impl Context<'_> {
    pub(super) async fn capture<V: Value>(&self, claim: &Claim<Uuid, V>, id: Uuid) -> Result<Option<Blob>, DeploymentError> {
        if self.environment.is_local() {
            return Ok(None);
        }
        let source = async { WorkingTree::read(&self.host.root, None).await?.archive().await };
        let (tree, sql, programs) = join3(source, Sql::capture(self.host, self.apps(), |_| true), programs(&self.host.root, self.environment)).await;
        let archive = Archive { tree: tree?, sql, programs: programs? };
        let packing = spawn_blocking(move || {
            let mut bytes = Vec::new();
            ciborium::into_writer(&archive, &mut bytes).map_err(io::Error::other)?;
            Ok::<_, io::Error>(bytes)
        });
        Ok(Some(claim.attach(&id, packing.await.map_err(io::Error::other)??).await?))
    }

    pub(crate) async fn forget_inputs(&self) {
        if let Err(error) = Box::pin(self.forget_former()).await {
            tracing::warn!(environment = %self.name(), %error, "inputs of former runs stay in the store until the next one ends");
        }
    }

    async fn forget_former(&self) -> Result<(), DeploymentError> {
        let runs = self.partition().await?.child("runs");
        let recorded = runs.inspect::<Uuid, Record>().await?.state;
        let documents = runs.child("releases").documents::<Retained>().await?;
        let state = self.state().await?;
        let releases = state.releases.whole().into_iter().chain(state.releases.unfinished().map(|(_, release)| release)).map(|release| release.revision.id).collect::<BTreeSet<_>>();
        let documents = documents.into_iter().filter_map(|(release, document)| Some((release.parse::<Uuid>().ok()?, document)));
        let (current, former): (BTreeMap<_, _>, BTreeMap<_, _>) = documents.partition(|(release, _)| releases.contains(release));
        let retained = DeploymentError::settled::<_, Vec<_>>(current.values().map(async |document| Ok(document.read().await?))).await?;
        let needed = retained.into_iter().flatten().filter_map(|retained| retained.archive).collect::<BTreeSet<_>>();

        let is_whole = |record: &&Record| matches!(record.state, RunState::Succeeded { .. }) && record.deploys.as_ref().is_some_and(BTreeSet::is_empty);
        let released = recorded.iter().map(|(_, record)| record).filter(is_whole).map(|record| record.submitted).chain(state.releases.last_whole().map(|whole| whole.at)).max();
        let is_over = |record: &Record| match record.state {
            _ if record.archive.as_ref().is_some_and(|archive| needed.contains(archive)) => false,
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling => false,
            RunState::Succeeded { .. } => true,
            RunState::Failed { .. } | RunState::Cancelled { .. } => released.is_some_and(|released| released > record.submitted),
        };
        let over = recorded.iter().filter(|(_, record)| is_over(record)).map(|(id, record)| (*id, record.at)).collect::<BTreeMap<_, _>>();
        let ids = over.keys().chain(former.keys()).copied().collect::<BTreeSet<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let holder = self.run.claimant("forget the inputs of former runs");
        let Some(claim) = unless_held(runs.claim::<Uuid, Record>(Scope::write(ids.clone()), &holder).await)? else { return Ok(()) };
        let forgetting = claim.during(async |claim| {
            for id in ids {
                let record = claim.found().get(&id);
                if record.map(|record| record.at) == over.get(&id).copied() {
                    claim.retain_attached(&id, &needed).await?;
                    if let Some(record) = record {
                        runs.child(&id.to_string()).document("report").write(record).await?;
                        claim.set(id, None).await?;
                    }
                    OptionFuture::from(former.get(&id).map(zirbana_state::Document::remove)).await.transpose()?;
                }
            }
            Ok(())
        });
        forgetting.await
    }
}

impl Operator<'_> {
    pub(crate) async fn deployment(&self, main: &Partition, state: &Snapshot, cached: &mut Option<Arc<Deployed>>) -> Result<Option<Arc<Deployed>>, DeploymentError> {
        let Some(revision) = state.operated().map(|release| release.revision.id) else {
            *cached = None;
            return Ok(None);
        };
        let (running, waiting) = (state.running(), state.waiting.iter().map(|(app, version)| (app.clone(), version.request.id)).collect::<BTreeMap<_, _>>());
        if cached.as_ref().is_none_or(|deployed| (deployed.revision, &deployed.running, &deployed.waiting) != (revision, &running, &waiting)) {
            let missing = || StateFailure::conflict(main, format!("has no retained inputs for release {revision}. Apply {} from its intended checkout", self.name()));
            let retained = retained(main, revision).read().await?.ok_or_else(missing)?;
            let (host, folder) = self.host.unpacked(&main.child("runs"), retained.archive.as_ref()).await?;
            *cached = Some(Arc::new(Deployed { document: self.running_document(retained, state)?, host, revision, running, waiting, _folder: folder }));
        }
        Ok(cached.clone())
    }

    pub(crate) async fn require_readable_runs(&self, main: &Partition, state: &Snapshot) -> Result<(), DeploymentError> {
        main.child("runs").inspect::<Uuid, Record>().await?;
        let reading = OptionFuture::from(state.operated().map(async |release| retained(main, release.revision.id).read().await)).await.transpose()?.flatten();
        reading.map(|retained| self.running_document(retained, state)).transpose().map(drop)
    }

    fn running_document(&self, Retained { document, .. }: Retained, state: &Snapshot) -> Result<Document, DeploymentError> { self.with_document(&self.reopened(document))?.recorded_document(state) }
}

impl Claimed<'_> {
    pub(crate) async fn retain_deployment(&self, revision: Uuid, delivers: bool) -> Result<(), DeploymentError> {
        if self.host.retained.is_none() && !delivers {
            return Ok(());
        }
        let main = self.partition().await?;
        main.location().await?;
        let retained = retained(&main, revision);
        if retained.read().await?.is_some() {
            return Ok(());
        }
        let archive = match self.host.retained.clone() {
            None => {
                let (runs, holder) = (main.child("runs"), self.run.claimant("retain deployed context"));
                let capturing = async |claim: &Claim<Uuid, Record>| self.run.bounded(async || self.capture(claim, revision).await).await;
                runs.claim(Scope::write([revision]), &holder).await?.during(capturing).await?
            }
            archive => archive,
        };
        self.claim.require_current().await?;
        Ok(retained.write(&Retained { document: self.document.clone(), archive }).await?)
    }
}

async fn programs(root: &Path, environment: &Environment) -> Result<BTreeMap<PathBuf, Vec<u8>>, DeploymentError> {
    let uploads = environment.daemons.iter().filter_map(|daemon| Some((daemon, daemon.binary.as_ref().filter(|path| path.is_relative())?)));
    let reading = uploads.map(async |(daemon, path)| {
        let is_inside = path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        is_inside.ok_or_else(|| Site::from(&daemon.id).key("binary").refuse("leads out of the project, and a run in a named environment takes its inputs from the project alone"))?;
        let bytes = existing(fs_err::tokio::read(root.join(path)).await).map_err(|error| DeploymentError::from(error).at(&daemon.id))?;
        Ok::<_, DeploymentError>(bytes.map(|bytes| (path.clone(), bytes)))
    });
    Ok(DeploymentError::settled::<_, Vec<_>>(reading).await?.into_iter().flatten().collect())
}

fn retained(main: &Partition, revision: Uuid) -> zirbana_state::Document<Retained> { main.child("runs").child("releases").document(&revision.to_string()) }
