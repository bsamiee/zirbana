use core::{mem::DropGuard, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use futures::future::join_all;
use itertools::chain;
use tokio::runtime::Handle;
use uuid::Uuid;
use zirbana_docker::containers::{exec::Limits, temporary};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use crate::docker::Container;
use crate::docker::containers::Storage;
use crate::docker::programs::{Session, with_container};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::BaseBackup;

// --- [VALUES] --------------------------------------------------------------------------

const ISOLATED: &str = "isolated-";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct DataVolume {
    docker: Docker,
    project: Project,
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
        let (Container { docker, project, .. }, server) = (*container, container.primary_name());
        let mounts = match docker.container(&server).await? {
            Some(held) => held.volumes().next().and_then(|volume| mounted(&held, volume)),
            None => docker.volume(&server).await?.and_then(|volume| Storage::Durable.mount(Some(volume.name))),
        };
        docker.ensure_network(&project.namespace, project.network()).await?;
        Ok(Self { docker: docker.clone(), project: project.clone(), server, image, mounts })
    }

    pub(super) async fn retained(self, identity: &str) -> Result<Self, PostgresError> {
        match self.mounts {
            Some(_) => Ok(self),
            None => {
                let Self { docker, project, server, .. } = &self;
                docker.container(server).await?.map_or(Ok(()), |_| Err(PostgresError::refused("server", "keeps its data in its container and not on a volume")))?;
                let created = docker.ensure_volume(&project.namespace, project.volume(server.clone(), identity, None)).await?;
                Ok(Self { mounts: Storage::Durable.mount(Some(created.name)), ..self })
            }
        }
    }

    pub(super) const fn is_retained(&self) -> bool { self.mounts.is_some() }

    fn name(&self) -> Option<&str> { self.mounts.iter().flatten().find_map(|mount| mount.source.as_deref()) }

    fn body(&self, directory: &str) -> ContainerCreateBody {
        let host = HostConfig { mounts: self.mounts.clone(), network_mode: Some(self.project.network().name), ..HostConfig::default() };
        let environment = vec![format!("PGDATA={directory}"), "TZ=UTC".to_owned()];
        ContainerCreateBody { image: Some(self.image.clone()), env: Some(environment), host_config: Some(host), ..ContainerCreateBody::default() }
    }

    pub(super) async fn with_directory<T>(&self, directory: &str, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        with_container(&self.docker, &self.project.namespace, self.body(directory), (ADMINISTRATOR, None), run).await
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

    pub(super) fn isolated_directory(source: &str) -> String { format!("{}/{ISOLATED}{}", parent(source), Uuid::now_v7().simple()) }

    pub(super) fn is_abandoned(directory: &str, runs: &BTreeMap<String, String>) -> bool {
        directory.rsplit('/').next().is_some_and(|name| name.starts_with(ISOLATED)) && !runs.contains_key(directory)
    }

    pub(super) async fn discard_isolated(&self, own: &str) -> Result<(), PostgresError> {
        const LIST: &str = r#"[ ! -d "$1" ] || find "$1" -mindepth 1 -maxdepth 1 -type d"#;
        let Some(_) = self.mounts else { return Ok(()) };
        self.end_run(own).await?;
        let folder = parent(own);
        let helper = temporary::Container::start(&self.docker, &self.project.namespace, self.body(folder), None).await?;
        let discarding = async {
            let listed = output(&helper, ["sh", "-ec", LIST, "sh", folder].map(str::to_owned).into()).await?;
            let runs = self.runs().await?;
            let listed = String::from_utf8_lossy(&listed);
            let abandoned = listed.lines().filter(|directory| Self::is_abandoned(directory, &runs));
            output(&helper, chain!(["rm", "-rf", "--"], abandoned).map(str::to_owned).collect()).await?;
            Ok(())
        };
        let discarded = discarding.await;
        PostgresError::cleaned(discarded, helper.close().await.map_err(PostgresError::from))
    }

    pub(super) fn discard_when_cancelled(&self, own: &str) -> DropGuard<Self, impl FnOnce(Self) + use<>> {
        let (runtime, own) = (Handle::current(), own.to_owned());
        DropGuard::new(self.clone(), move |volume: Self| {
            let docker = volume.docker.clone();
            docker.release_later(&runtime, async move |docker| drop(Self { docker, ..volume }.discard_isolated(&own).await));
        })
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

async fn output(helper: &temporary::Container, command: Vec<String>) -> Result<Vec<u8>, DockerError> {
    let program = command.join(" ");
    helper.run(command, Limits { within: Duration::MAX, .. }).await?.success(|| program).map_err(DockerError::exited(helper.id()))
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
