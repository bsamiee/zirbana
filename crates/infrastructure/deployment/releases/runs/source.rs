use std::collections::BTreeSet;
use std::path::PathBuf;
use std::{io, sync::Arc};

use object_store::path::Path;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_with::{Bytes, serde_as};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::project::Document;
use zirbana_build::{ArchivedTree, WorkingTree};
use zirbana_state::store::write_confirmed;
use zirbana_state::{Environment, KeyFault, Readers, StateFailure};

use crate::DeploymentError;
use crate::definition::target::Target;
use crate::host::{Host, Sql};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Source {
    Local { folder: PathBuf },
    Portable { digest: String },
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Archive {
    tree: ArchivedTree,
    sql: Sql,
    #[serde_as(as = "Bytes")]
    files: Vec<u8>,
}

pub(super) enum Checkout {
    Local(PathBuf),
    Staged(TempDir, Arc<Sql>),
}

impl Checkout {
    pub(super) fn host(&self, host: &Host) -> Host {
        match self {
            Self::Local(folder) => host.staged(folder.clone()),
            Self::Staged(folder, sql) => Host { sql: Some(Arc::clone(sql)), ..host.staged(folder.path().to_path_buf()) },
        }
    }
}

impl Source {
    pub(super) const fn is_portable(&self) -> bool { matches!(self, Self::Portable { .. }) }

    pub(super) fn require(&self, names: &BTreeSet<String>) -> Result<(), StateFailure> {
        match self {
            Self::Portable { digest } if !names.contains(digest) => Err(StateFailure::conflict(digest, "has no retained checkout")),
            _ => Ok(()),
        }
    }

    pub(super) async fn capture(runs: &Environment, target: &Target, host: &Host, document: &Document) -> Result<Self, DeploymentError> {
        match target {
            Target::Local => Ok(Self::Local { folder: host.root.clone() }),
            Target::Named(name) => {
                let source = async { WorkingTree::read(&host.root, None).await?.archive().await };
                let named = document.environment(name);
                let apps = document.apps.iter().filter(|app| named.is_none_or(|environment| environment.runs(&app.id)));
                let (snapshot, sql) = futures::future::join(source, Sql::capture(host, apps, |_| true)).await;
                let (tree, files) = snapshot?;
                let (digest, bytes) = spawn_blocking(move || {
                    let mut bytes = Vec::new();
                    ciborium::into_writer(&Archive { tree, sql, files }, &mut bytes).map_err(io::Error::other)?;
                    Ok::<_, io::Error>((hex::encode(Sha256::digest(&bytes)), bytes))
                })
                .await
                .map_err(io::Error::other)??;
                retain(runs, &digest, bytes).await?;
                Ok(Self::Portable { digest })
            }
        }
    }

    pub(super) async fn open(&self, runs: &Environment, host: &Host) -> Result<Checkout, DeploymentError> {
        match self {
            Self::Local { folder } => {
                (host.root == *folder).ok_or_else(|| DeploymentError::Destination { name: folder.display().to_string(), reason: "resume this local run from its original checkout".to_owned() })?;
                Ok(Checkout::Local(folder.clone()))
            }
            Self::Portable { digest } => {
                let bytes = read(runs, digest).await?;
                let Archive { tree, sql, files } = spawn_blocking(move || ciborium::from_reader(bytes.as_slice())).await.map_err(io::Error::other)?.map_err(io::Error::other)?;
                Ok(Checkout::Staged(tree.materialize(files).await?, Arc::new(sql)))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORAGE]

pub(super) async fn retain(runs: &Environment, id: &str, bytes: Vec<u8>) -> Result<(), StateFailure> { store(runs, id, &bytes, runs.readers().await?.as_ref()).await }

async fn store(runs: &Environment, id: &str, bytes: &[u8], readers: Option<&Readers>) -> Result<(), StateFailure> {
    let key = runs.root.clone().join("sources").join(id);
    let encoded = encode(bytes, readers)?;
    match runs.store.write(&key, None, encoded.into()).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => (read(runs, id).await? == bytes).ok_or_else(|| StateFailure::conflict(&key, "already holds different retained inputs")),
        Err(_) if read(runs, id).await.is_ok_and(|held| held == bytes) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) async fn read(runs: &Environment, id: &str) -> Result<Vec<u8>, StateFailure> {
    let key = runs.root.clone().join("sources").join(id);
    let stored = runs.store.read(&key).await?.ok_or_else(|| StateFailure::conflict(&key, "has no retained source"))?;
    decode(runs, &key, &stored.bytes)
}

// --- [READERS_AND_MOVES]

pub(super) async fn share(runs: &Environment, readers: &Readers) -> Result<(), StateFailure> {
    let sources = runs.root.clone().join("sources");
    for key in runs.store.list(&sources).await? {
        let found = runs.store.read(&key).await?.ok_or_else(|| StateFailure::conflict(&key, "was removed while sharing retained checkouts"))?;
        let archive = decode(runs, &key, &found.bytes)?;
        let next = encode(&archive, Some(readers))?;
        write_confirmed(&*runs.store, &key, Some(&found.version), &next.into()).await?.ok_or_else(|| StateFailure::conflict(&key, "changed while sharing retained checkouts"))?;
    }
    Ok(())
}

pub(super) async fn transfer(from: &Environment, to: &Environment) -> Result<BTreeSet<String>, StateFailure> {
    let sources = from.root.clone().join("sources");
    let readers = to.readers().await?;
    let names = from
        .store
        .list(&sources)
        .await?
        .into_iter()
        .map(|key| key.filename().map(str::to_owned).ok_or_else(|| StateFailure::conflict(&key, "has no retained checkout identity")))
        .collect::<Result<BTreeSet<_>, _>>()?;
    for name in &names {
        let contents = read(from, name).await?;
        if name.parse::<Uuid>().is_ok() {
            let request = zirbana::decoding::read::<super::Work>(&contents).map_err(|error| StateFailure::Unread { at: format!("retained request `{name}` of {from}"), source: Box::new(error) })?;
            request.source.require(&names)?;
        }
        store(to, name, &contents, readers.as_ref()).await?;
    }
    Ok(names)
}

pub(super) async fn moved(from: &Environment) -> Result<(), StateFailure> {
    for key in from.store.list(&from.root.clone().join("sources")).await? {
        from.store.remove(&key).await?;
    }
    Ok(())
}

// --- [ENCRYPTION]

fn encode(archive: &[u8], readers: Option<&Readers>) -> Result<Vec<u8>, StateFailure> {
    match readers {
        Some(readers) => Ok([&[1], readers.seal(archive)?.as_slice()].concat()),
        None => Ok([&[0], archive].concat()),
    }
}

fn decode(runs: &Environment, key: &Path, stored: &[u8]) -> Result<Vec<u8>, StateFailure> {
    let bytes = match stored.split_first() {
        Some((0, archive)) => archive.to_vec(),
        Some((1, sealed)) => runs.key.as_ref().ok_or(StateFailure::Key(KeyFault::Missing))?.open(sealed)?.expose_secret().to_vec(),
        _ => return Err(StateFailure::conflict(key, "holds unreadable retained inputs")),
    };
    let matches = key.filename().is_some_and(|id| id.parse::<Uuid>().is_ok() || hex::encode(Sha256::digest(&bytes)) == id);
    matches.then_some(bytes).ok_or_else(|| StateFailure::conflict(key, "holds a different checkout than its digest identifies"))
}
