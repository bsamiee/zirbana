use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::{io, sync::Arc};

use futures::future::{OptionFuture, join_all, join3};
use serde::{Deserialize, Serialize};
use serde_with::{Bytes, serde_as};
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::daemon::Binary;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana_build::{ArchivedTree, WorkingTree};
use zirbana_filesystem::existing;
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure, Value};

use super::{Record, RunState};
use crate::DeploymentError;
use crate::host::{Host, Sql};
use crate::operator::{Claimed, Context, Operator};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Archive {
    tree: ArchivedTree,
    sql: Sql,
    #[serde_as(as = "BTreeMap<_, Bytes>")]
    programs: BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Source {
    Local { folder: PathBuf },
    Portable { archive: Blob },
}

impl Source {
    pub(super) async fn capture<V: Value>(context: &Context<'_>, claim: &Claim<Uuid, V>, id: Uuid) -> Result<Self, DeploymentError> {
        let (host, named) = (context.host, context.environment);
        if named.is_local() {
            return Ok(Self::Local { folder: host.root.clone() });
        }
        let source = async { WorkingTree::read(&host.root, None).await?.archive().await };
        let (tree, sql, programs) = join3(source, Sql::capture(host, context.apps(), |_| true), programs(&host.root, named)).await;
        let archive = Archive { tree: tree?, sql, programs: programs? };
        let packing = spawn_blocking(move || {
            let mut bytes = Vec::new();
            ciborium::into_writer(&archive, &mut bytes).map_err(io::Error::other)?;
            Ok::<_, io::Error>(bytes)
        });
        Ok(Self::Portable { archive: claim.attach(&id, packing.await.map_err(io::Error::other)??).await? })
    }

    const fn archive(&self) -> Option<&Blob> {
        match self {
            Self::Local { .. } => None,
            Self::Portable { archive } => Some(archive),
        }
    }

    pub(super) async fn open(&self, runs: &Partition, host: &Host) -> Result<(Host, Option<TempDir>), DeploymentError> {
        match self {
            Self::Local { folder } => {
                (host.root == *folder).ok_or_else(|| DeploymentError::refused(folder.display(), "resume this local run from its original checkout"))?;
                Ok((host.clone(), None))
            }
            Self::Portable { archive } => {
                let bytes = runs.open(archive).await?;
                let Archive { tree, sql, programs } = spawn_blocking(move || ciborium::from_reader(bytes.as_slice())).await.map_err(io::Error::other)?.map_err(io::Error::other)?;
                let folder = tree.materialize().await?;
                let placing = programs.into_iter().map(async |(path, bytes)| {
                    let path = folder.path().join(path);
                    fs_err::tokio::create_dir_all(path.parent().unwrap_or(folder.path())).await?;
                    fs_err::tokio::write(path, bytes).await
                });
                join_all(placing).await.into_iter().collect::<io::Result<()>>()?;
                let host = Host { sql: Some(Arc::new(sql)), retained: Some(archive.clone()), ..host.staged(folder.path().to_path_buf()) };
                Ok((host, Some(folder)))
            }
        }
    }
}

// --- [RELEASES]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Retained {
    document: Document,
    source: Source,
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

async fn programs(root: &Path, environment: &Environment) -> Result<BTreeMap<PathBuf, Vec<u8>>, DeploymentError> {
    let uploads = environment.daemons.iter().filter_map(|daemon| match &daemon.binary {
        Binary::File(path) if path.is_relative() => Some((daemon, path)),
        Binary::File(_) | Binary::Present => None,
    });
    let reading = uploads.map(async |(daemon, path)| {
        let is_inside = path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        is_inside.ok_or_else(|| Site::from(&daemon.id).keys(&["binary", "file"]).refuse("leads out of the project, and a run in a named environment takes its inputs from the project alone"))?;
        let bytes = existing(fs_err::tokio::read(root.join(path)).await).map_err(|error| DeploymentError::from(error).at(&daemon.id))?;
        Ok::<_, DeploymentError>(bytes.map(|bytes| (path.clone(), bytes)))
    });
    Ok(DeploymentError::settled::<_, Vec<_>>(reading).await?.into_iter().flatten().collect())
}

fn retained(main: &Partition, revision: Uuid) -> zirbana_state::Document<Retained> { main.child("runs").child("releases").document(&revision.to_string()) }

impl Context<'_> {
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
        let needed = retained.iter().flatten().filter_map(|retained| retained.source.archive().cloned()).collect::<BTreeSet<_>>();

        let is_whole = |record: &&Record| matches!(record.state, RunState::Succeeded { .. }) && record.deploys.as_ref().is_some_and(BTreeSet::is_empty);
        let released = recorded.iter().map(|(_, record)| record).filter(is_whole).map(|record| record.submitted).chain(state.releases.last_whole().map(|whole| whole.at)).max();
        let is_over = |record: &Record| match record.state {
            _ if record.source.archive().is_some_and(|archive| needed.contains(archive)) => false,
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling => false,
            RunState::Succeeded { .. } => true,
            RunState::Failed { .. } | RunState::Cancelled { .. } => released.is_some_and(|released| released > record.submitted),
        };
        let over = recorded.iter().filter(|(_, record)| is_over(record)).map(|(id, record)| (*id, record.at)).collect::<BTreeMap<_, _>>();
        let ids = over.keys().chain(former.keys()).copied().collect::<BTreeSet<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let claim = match runs.claim::<Uuid, Record>(Scope::write(ids.clone()), &self.host.claimant("forget the inputs of former runs")).await {
            Err(StateFailure::Held { .. }) => return Ok(()),
            claimed => claimed?,
        };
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

fn operated(state: &Snapshot) -> Option<Uuid> { state.releases.whole().filter(|_| state.is_operated()).map(|release| release.revision.id) }

impl Operator<'_> {
    pub(crate) async fn deployment(&self, main: &Partition, state: &Snapshot, cached: &mut Option<Arc<Deployed>>) -> Result<Option<Arc<Deployed>>, DeploymentError> {
        let Some(revision) = operated(state) else {
            *cached = None;
            return Ok(None);
        };
        let (running, waiting) = (state.running(), state.waiting.iter().map(|(app, version)| (app.clone(), version.request.id)).collect::<BTreeMap<_, _>>());
        if cached.as_ref().is_none_or(|deployed| (deployed.revision, &deployed.running, &deployed.waiting) != (revision, &running, &waiting)) {
            let missing = || StateFailure::conflict(main, format!("has no retained inputs for release {revision}. Apply {} from its intended checkout", self.name()));
            let retained = retained(main, revision).read().await?.ok_or_else(missing)?;
            let (host, folder) = retained.source.open(&main.child("runs"), self.host).await?;
            *cached = Some(Arc::new(Deployed { document: self.running_document(retained, state)?, host, revision, running, waiting, _folder: folder }));
        }
        Ok(cached.clone())
    }

    pub(crate) async fn require_readable_runs(&self, main: &Partition, state: &Snapshot) -> Result<(), DeploymentError> {
        main.child("runs").inspect::<Uuid, Record>().await?;
        let reading = OptionFuture::from(operated(state).map(async |revision| retained(main, revision).read().await)).await.transpose()?.flatten();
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
        let source = match self.host.retained.clone() {
            Some(archive) => Source::Portable { archive },
            None => {
                let (runs, holder) = (main.child("runs"), self.host.claimant("retain deployed context"));
                let capturing = async |claim: &Claim<Uuid, Record>| self.run.bounded(async || Source::capture(self, claim, revision).await).await;
                runs.claim(Scope::write([revision]), &holder).during(capturing).await?
            }
        };
        self.claim.require_current().await?;
        Ok(retained.write(&Retained { document: self.document.clone(), source }).await?)
    }
}
