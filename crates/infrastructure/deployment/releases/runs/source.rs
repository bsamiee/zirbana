use std::collections::BTreeMap;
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

use super::Record;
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
        let (host, document) = (context.host, context.document);
        let Some(named) = context.environment else { return Ok(Self::Local { folder: host.root.clone() }) };
        let source = async { WorkingTree::read(&host.root, None).await?.archive().await };
        let apps = document.apps.iter().filter(|app| named.runs(&app.id));
        let (tree, sql, programs) = join3(source, Sql::capture(host, apps, |_| true), programs(&host.root, named)).await;
        let archive = Archive { tree: tree?, sql, programs: programs? };
        let packing = spawn_blocking(move || {
            let mut bytes = Vec::new();
            ciborium::into_writer(&archive, &mut bytes).map_err(io::Error::other)?;
            Ok::<_, io::Error>(bytes)
        });
        Ok(Self::Portable { archive: claim.attach(&id, packing.await.map_err(io::Error::other)??).await? })
    }

    pub(super) async fn open(&self, runs: &Partition, host: &Host) -> Result<Checkout, DeploymentError> {
        match self {
            Self::Local { folder } => {
                (host.root == *folder).ok_or_else(|| DeploymentError::Destination { name: folder.display().to_string(), reason: "resume this local run from its original checkout".to_owned() })?;
                Ok(Checkout { host: host.clone(), folder: None })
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
                Ok(Checkout { host, folder: Some(folder) })
            }
        }
    }
}

pub(super) struct Checkout {
    pub(super) host: Host,
    folder: Option<TempDir>,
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
    DeploymentError::collected(join_all(reading).await).map(|programs| programs.into_iter().flatten().collect())
}

fn retained(main: &Partition, revision: Uuid) -> zirbana_state::Document<Retained> { main.child("runs").child("releases").document(&revision.to_string()) }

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
            let Checkout { host, folder } = retained.source.open(&main.child("runs"), self.host).await?;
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
                let claim = main.child("runs").claim::<Uuid, Record>(Scope::write([revision]), &self.host.claimant("retain deployed context")).await?;
                claim.during(async |claim| self.run.bounded(async || Source::capture(self, claim, revision).await).await).await?
            }
        };
        self.claim.require_current().await?;
        Ok(retained.revise(|_| Ok::<_, StateFailure>((Retained { document: self.document.clone(), source: source.clone() }, ()))).await?)
    }
}
