use core::{mem::DropGuard, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use futures::future::join_all;
use itertools::chain;
use uuid::Uuid;
use zirbana_docker::{Docker, ProjectClient, containers::temporary};
use zirbana_registry::PinnedImage;

use crate::docker::Container;
use crate::docker::containers::Storage;
use crate::docker::programs::{Session, with_container};
use crate::errors::PostgresError;
use crate::pgbackrest::BaseBackup;

// --- [VALUES] --------------------------------------------------------------------------

const ISOLATED: &str = "isolated-";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct DataVolume {
    docker: ProjectClient,
    server: String,
    image: String,
    mounts: Option<Vec<Mount>>,
}

pub(super) struct Current {
    pub(super) directory: String,
    pub(super) is_running: bool,
}

impl DataVolume {
    pub(super) async fn of(container: &Container<'_>, image: String) -> Result<Self, PostgresError> {
        let (docker, server) = (container.docker, container.primary_name());
        let mounts = match docker.container(&server).await? {
            Some(held) => held.volumes().next().and_then(|volume| mounted(&held, volume)),
            None => docker.volume(&server).await?.and_then(|volume| Storage::Durable.mount(Some(volume.name))),
        };
        docker.ensure_network(docker.project.network()).await?;
        Ok(Self { docker: docker.clone(), server, image, mounts })
    }

    pub(super) async fn retained(self, identity: &str) -> Result<Self, PostgresError> {
        match self.mounts {
            Some(_) => Ok(self),
            None => {
                let Self { docker, server, .. } = &self;
                docker.container(server).await?.map_or(Ok(()), |_| Err(PostgresError::refused("server", "keeps its data in its container and not on a volume")))?;
                let created = docker.ensure_volume(docker.project.volume(server.clone(), identity, None)).await?;
                Ok(Self { mounts: Storage::Durable.mount(Some(created.name)), ..self })
            }
        }
    }

    pub(super) const fn is_retained(&self) -> bool { self.mounts.is_some() }

    fn name(&self) -> Option<&str> { self.mounts.iter().flatten().find_map(|mount| mount.source.as_deref()) }

    fn body(&self, directory: &str) -> ContainerCreateBody {
        let host = HostConfig { mounts: self.mounts.clone(), network_mode: Some(self.docker.project.network().name), ..HostConfig::default() };
        let environment = vec![format!("PGDATA={directory}"), "TZ=UTC".to_owned()];
        ContainerCreateBody { image: Some(self.image.clone()), env: Some(environment), host_config: Some(host), ..ContainerCreateBody::default() }
    }

    pub(super) async fn with_directory<T>(&self, directory: &str, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        with_container(&self.docker, self.body(directory), None, run).await
    }

    // --- [CONSUMERS]

    pub(super) async fn current(&self) -> Result<Option<Current>, PostgresError> {
        let container = self.docker.container(&self.server).await?.filter(|container| container.volumes().any(|volume| Some(volume) == self.name()));
        Ok(container.and_then(|container| Some(Current { directory: data_directory(&container)?, is_running: container.is_active() })))
    }

    pub(super) async fn runs(&self) -> Result<BTreeMap<String, String>, PostgresError> {
        let Some(name) = self.name() else { return Ok(BTreeMap::new()) };
        let consumers = self.docker.volume_consumers(name).await?;
        let containers = join_all(consumers.iter().map(|(id, _)| self.docker.container(id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let temporary = containers.into_iter().flatten().filter(zirbana_docker::containers::Container::removes_itself);
        Ok(temporary.filter_map(|container| Some((data_directory(&container)?, container.id))).collect())
    }

    pub(super) async fn end_run(&self, directory: &str) -> Result<(), PostgresError> {
        match self.runs().await?.remove(directory) {
            Some(cut) => Ok(self.docker.remove(&cut).await?),
            None => Ok(()),
        }
    }

    // --- [ISOLATED_DATA]

    pub(super) async fn isolated<T>(&self, beside: &str, run: impl AsyncFnOnce(Session<'_>, &str) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let directory = format!("{}/{ISOLATED}{}", parent(beside), Uuid::now_v7().simple());
        let own = directory.clone();
        let discard = async move |docker: Docker, volume: Self| Self { docker: volume.docker.with(|_| docker), ..volume }.discard_isolated(&own).await;
        let cancelled = self.docker.guard(self.clone(), "a folder of an isolated run may stay on its volume", discard);
        self.discard_isolated(&directory).await?;
        let outcome = self.with_directory(&directory, async |session| run(session, &directory).await).await;
        let discarded = self.discard_isolated(&directory).await;
        drop(DropGuard::dismiss(cancelled));
        PostgresError::cleaned(outcome, discarded)
    }

    pub(super) fn is_abandoned(directory: &str, runs: &BTreeMap<String, String>) -> bool {
        directory.rsplit('/').next().is_some_and(|name| name.starts_with(ISOLATED)) && !runs.contains_key(directory)
    }

    async fn discard_isolated(&self, own: &str) -> Result<(), PostgresError> {
        const LIST: &str = r#"[ ! -d "$1" ] || find "$1" -mindepth 1 -maxdepth 1 -type d"#;
        let Some(_) = self.mounts else { return Ok(()) };
        self.end_run(own).await?;
        let folder = parent(own);
        let helper = temporary::Container::start(&self.docker, self.body(folder), None).await?;
        let discarding = async {
            let commands = helper.commands().within(Duration::MAX);
            let listed = commands.clone().exec(["sh", "-ec", LIST, "sh", folder]).await?;
            let runs = self.runs().await?;
            let listed = String::from_utf8_lossy(&listed);
            let abandoned = listed.lines().filter(|directory| Self::is_abandoned(directory, &runs));
            commands.exec(chain!(["rm", "-rf", "--"], abandoned)).await?;
            Ok(())
        };
        let discarded = discarding.await;
        PostgresError::cleaned(discarded, helper.close().await.map_err(PostgresError::from))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Container<'_> {
    pub(super) async fn recovery_image(&self, backup: &BaseBackup) -> Result<String, PostgresError> {
        match backup.image.as_deref().map(|image| (image, image.parse::<PinnedImage>())) {
            Some((_, Ok(pinned))) => Ok(self.docker.acquire(&pinned, None).await?.id.to_string()),
            Some((image, Err(_))) => Ok(image.to_owned()),
            None => Ok(self.docker.image_of(&self.primary_name()).await?.id.to_string()),
        }
    }
}

fn mounted(container: &zirbana_docker::containers::Container, volume: &str) -> Option<Vec<Mount>> {
    let target = container.inspection.mounts.iter().flatten().find(|mount| mount.name.as_deref() == Some(volume))?.destination.as_deref();
    let mut requested = container.inspection.host_config.iter().flat_map(|host| host.mounts.iter().flatten());
    let stated = requested.find(|mount| mount.typ == Some(MountType::VOLUME) && mount.target.as_deref() == target);
    stated.map_or_else(|| Storage::Durable.mount(Some(volume.to_owned())), |stated| Some(vec![Mount { source: Some(volume.to_owned()), ..stated.clone() }]))
}

pub(super) fn data_directory(container: &zirbana_docker::containers::Container) -> Option<String> {
    let environment = container.inspection.config.as_ref()?.env.as_ref()?;
    environment.iter().find_map(|variable| variable.strip_prefix("PGDATA=")).map(str::to_owned)
}

pub(super) fn parent(directory: &str) -> &str { directory.rsplit_once('/').map_or("", |(parent, _)| parent) }
