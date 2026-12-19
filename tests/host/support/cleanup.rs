use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};

use bollard::query_parameters::{ListContainersOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions, RemoveImageOptions, RemoveVolumeOptions};
use futures::{StreamExt, stream};
use tokio::time::timeout;
use zirbana_docker::{Docker, DockerError, Label, Reach, dialed, discarded, gone, labelled, reached};

use crate::remote::ssh::machine;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Cleanup {
    docker: Docker,
    scope: Option<Scope>,
}

enum Scope {
    Named { containers: Vec<String>, networks: Vec<String>, volumes: Vec<String>, images: Vec<String> },
    Labelled { label: Label, value: String, images: Option<String> },
}

const DEADLINE: Duration = Duration::from_secs(20);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Cleanup {
    pub(crate) fn containers(docker: &Docker, containers: Vec<String>) -> Self { Self::objects(docker, containers, Vec::new()) }

    pub(crate) fn images(docker: &Docker, images: Vec<String>) -> Self { Self::objects(docker, Vec::new(), images) }

    pub(crate) fn objects(docker: &Docker, containers: Vec<String>, images: Vec<String>) -> Self { Self::named(docker, containers, Vec::new(), Vec::new(), images) }

    pub(crate) fn named(docker: &Docker, containers: Vec<String>, networks: Vec<String>, volumes: Vec<String>, images: Vec<String>) -> Self {
        Self { docker: docker.clone(), scope: Some(Scope::Named { containers, networks, volumes, images }) }
    }

    pub(crate) fn labelled(docker: &Docker, label: Label, value: String, images: Option<String>) -> Self { Self { docker: docker.clone(), scope: Some(Scope::Labelled { label, value, images }) } }

    pub(crate) async fn closed(mut self) -> io::Result<()> {
        let result = match &self.scope {
            Some(scope) => released(&self.docker, scope).await,
            None => Ok(()),
        };
        result.inspect(|()| self.scope = None)
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let Some(scope) = self.scope.take() else { return };
        let docker = self.docker.clone();
        let closed = std::thread::Builder::new().spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                let connected = async {
                    match docker.reach() {
                        Reach::Socket(socket) | Reach::Guest { socket, .. } => reached(socket).map_err(io::Error::other),
                        Reach::Machine(previous) => {
                            let current = machine().await.map_err(io::Error::other)?;
                            let same = current.host() == previous.host() && current.user() == previous.user() && current.host_key().key_data() == previous.host_key().key_data();
                            same.then_some(()).ok_or_else(|| io::Error::other("the cleanup connection reached a different machine"))?;
                            dialed(&current).map_err(io::Error::other)
                        }
                    }
                };
                let docker = timeout(DEADLINE, connected).await??;
                released(&docker, &scope).await
            })
        });
        let cleaned = closed.and_then(|thread| thread.join().map_err(|_| io::Error::other("cleanup thread terminated"))).flatten();
        cleaned.err().into_iter().for_each(|error| {
            let _written = writeln!(io::stderr().lock(), "host fixture cleanup failed: {error}");
        });
    }
}

async fn released(docker: &Docker, scope: &Scope) -> io::Result<()> {
    async fn remove(kind: &str, names: io::Result<Vec<String>>, operation: impl AsyncFn(&str) -> Result<(), DockerError>) -> Vec<String> {
        match names {
            Err(source) => vec![format!("list {kind}: {source}")],
            Ok(names) =>
                stream::iter(names.into_iter().collect::<BTreeSet<_>>())
                    .map(async |name| match timeout(DEADLINE, operation(&name)).await {
                        Ok(Ok(())) => None,
                        Ok(Err(source)) => Some(format!("remove {kind} `{name}`: {source}")),
                        Err(source) => Some(format!("remove {kind} `{name}`: {source}")),
                    })
                    .buffer_unordered(std::thread::available_parallelism().map_or(1, NonZero::get))
                    .filter_map(core::future::ready)
                    .collect()
                    .await,
        }
    }

    let remove_containers = async |names| remove("container", names, async |id| discarded(docker, id).await).await;
    let (containers, networks, volumes, images) = match scope {
        Scope::Named { containers, networks, volumes, images } => (remove_containers(Ok(containers.clone())).await, Ok(networks.clone()), Ok(volumes.clone()), Ok(images.clone())),
        Scope::Labelled { label, value, images } => {
            let filter = || Some([("label".to_owned(), vec![format!("{label}={value}")])].into());
            let owns = |held: Option<&HashMap<String, String>>| labelled(held, *label) == Some(value.as_str());
            let listed = async {
                let listed =
                    timeout(DEADLINE, docker.list_containers(Some(ListContainersOptions { all: true, filters: filter(), ..ListContainersOptions::default() }))).await?.map_err(io::Error::other)?;
                Ok(listed.into_iter().filter(|container| owns(container.labels.as_ref())).filter_map(|container| container.id).collect())
            };
            let containers = remove_containers(listed.await).await;
            let networks = async {
                let listed = timeout(DEADLINE, docker.list_networks(Some(ListNetworksOptions { filters: filter() }))).await?.map_err(io::Error::other)?;
                Ok(listed.into_iter().filter(|network| owns(network.labels.as_ref())).filter_map(|network| network.id).collect())
            };
            let volumes = async {
                let listed = timeout(DEADLINE, docker.list_volumes(Some(ListVolumesOptions { filters: filter() }))).await?.map_err(io::Error::other)?;
                Ok(listed.volumes.into_iter().flatten().filter(|volume| owns(Some(&volume.labels))).map(|volume| volume.name).collect())
            };
            let images = async {
                match images {
                    Some(prefix) => {
                        let filters = Some([("reference".to_owned(), vec![format!("{prefix}*")])].into());
                        let options = ListImagesOptions { filters, ..ListImagesOptions::default() };
                        let listed = timeout(DEADLINE, docker.list_images(Some(options))).await?.map_err(io::Error::other)?;
                        Ok(listed.into_iter().flat_map(|image| image.repo_tags).filter(|tag| tag.starts_with(prefix)).collect())
                    }
                    None => Ok(Vec::new()),
                }
            };
            let (networks, volumes, images) = tokio::join!(networks, volumes, images);
            (containers, networks, volumes, images)
        }
    };
    let (networks, volumes, images) = tokio::join!(
        remove("network", networks, async |id| gone(docker.remove_network(id).await).map(drop)),
        remove("volume", volumes, async |id| gone(docker.remove_volume(id, None::<RemoveVolumeOptions>).await).map(drop)),
        remove("image", images, async |id| gone(docker.remove_image(id, None::<RemoveImageOptions>, None).await).map(drop))
    );
    let failures = [containers, networks, volumes, images].into_iter().flatten().collect::<Vec<_>>();
    match failures.is_empty() {
        true => Ok(()),
        false => Err(io::Error::other(failures.join("\n"))),
    }
}
