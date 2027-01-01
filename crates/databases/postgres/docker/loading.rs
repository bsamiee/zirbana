use bytesize::ByteSize;
use tokio::io::AsyncRead;
use zirbana_docker::ProjectClient;
use zirbana_registry::PinnedImage;

use super::manifest::{ArchivedDatabase, Capabilities};
use super::programs::{Rights, Session, WORKING_DIRECTORY, with_server};
use super::{containers::Storage, free_bytes};
use crate::backup::{Snapshot, VerifiedRestore};
use crate::connection::Connection;
use crate::errors::PostgresError;
use crate::ownership::OwnershipComment;
use crate::server::identifier;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const JOBS: usize = 4;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn shortage(contents: &str, required: u64, free: Option<u64>) -> Option<String> {
    let free = free.filter(|&free| free < required)?;
    Some(format!("needs {} free for {contents}, where the server has {}", ByteSize(required), ByteSize(free)))
}

// --- [ISOLATED_SERVERS]

pub async fn rehearse(docker: &ProjectClient, image: Option<&str>, mut archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let manifest = ArchivedDatabase::read(&mut archive).await?;
    let Snapshot { database, settings, image: own, .. } = manifest.snapshot.clone();
    let image = image_id(docker, image.unwrap_or(&own)).await?;
    let rehearsing = async |administrator: Session<'_>| {
        let restored = administrator.restore(manifest, &database, archive).await?;
        administrator.check_relations(&database).await.map(|()| restored)
    };
    with_server(docker, &image, Storage::Unsynced, &settings, rehearsing).await
}

pub(super) async fn image_id(docker: &ProjectClient, recorded: &str) -> Result<String, PostgresError> {
    match recorded.parse::<PinnedImage>() {
        Ok(pinned) => Ok(docker.acquire(&pinned, Some(&docker.daemon().await?.platform)).await?.id.to_string()),
        Err(_) => Ok(recorded.to_owned()),
    }
}

impl Session<'_> {
    pub(super) async fn restore(self, manifest: ArchivedDatabase, target: &str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
        let server = self.read::<Capabilities>(Capabilities::QUERY.as_bytes()).await?;
        let manifest = manifest.narrowed(&server)?;
        self.require_space(WORKING_DIRECTORY, manifest.compressed_bytes.saturating_add(self.sharing_disk(manifest.bytes))).await?;
        self.receive(archive).await?;
        let session = manifest.replica.create(self, target, |role| server.roles.contains_key(role)).await?;
        manifest.restore(session, JOBS, None).await
    }

    pub(super) async fn check_relations(self, database: &str) -> Result<(), PostgresError> {
        let (database, jobs) = (identifier(database), format!("--jobs={JOBS}"));
        self.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await.map(drop)
    }

    pub(super) const fn sharing_disk(self, bytes: u64) -> u64 {
        match self.rights {
            Rights::Superuser => bytes,
            Rights::Administrator => 0,
        }
    }

    pub(super) async fn require_space(self, directory: &str, required: u64) -> Result<(), PostgresError> {
        let [free] = free_bytes(self.commands.client, self.commands.container, [directory]).await?;
        PostgresError::unless("server", shortage("a copy of the database", required, free))
    }

    pub(super) async fn within_space<T>(self, directory: &str, reserve: Option<u64>, work: impl Future<Output = Result<T, PostgresError>>) -> Result<Option<T>, PostgresError> {
        const UNTIL_SHORT: &str = r#"
available() { df --output=avail --block-size=1 "$1" | tail --lines=1; }
reserve=${2:-$(($(available "$1") / 10))}
while [ "$(available "$1")" -ge "$reserve" ]; do sleep 0.5; done
"#;
        let reserve = reserve.map_or_default(|bytes| bytes.to_string());
        let watching = ["-ec", UNTIL_SHORT, "sh", directory, &reserve];
        tokio::select! {
            biased;
            outcome = work => outcome.map(Some),
            short = self.run("sh", &watching, None) => short.map(|_| None),
        }
    }

    pub(super) async fn receive(self, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), PostgresError> {
        Ok(self.commands.client.docker.upload_archive(self.commands.container, WORKING_DIRECTORY, archive).await?)
    }
}

// --- [REMOTE_SERVERS]

impl Connection<'_> {
    pub async fn load(&self, docker: &ProjectClient, image: &PinnedImage, mut archive: impl AsyncRead + Unpin + Send + 'static, target: &str, owner: &str) -> Result<VerifiedRestore, PostgresError> {
        let manifest = ArchivedDatabase::read(&mut archive).await?;
        let id = docker.acquire(image, None).await?.id.to_string();
        let loading = async |session: Session<'_>| {
            let verified = session.restore(manifest, target, archive).await?;
            session.psql(OwnershipComment::new(owner).statement("DATABASE", target).as_bytes(), &[]).await.map(|_| verified)
        };
        self.with_client(docker, id, loading).await
    }
}
