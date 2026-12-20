use core::mem::DropGuard;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};

use bollard::errors::Error;
use bollard::query_parameters::{ListContainersOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions, RemoveImageOptions, RemoveVolumeOptions};
use tokio::time::timeout;
use zirbana_docker::endpoint::{Docker, Reach, dialed, reached};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Label, labelled};
use zirbana_docker::rollout::{discarded, gone};

use super::{Failure, completed, failures};

// --- [OWNERSHIP] -----------------------------------------------------------------------

pub(crate) struct Cleanup(DropGuard<(Docker, Scope), fn((Docker, Scope))>);

enum Scope {
    Named { containers: Vec<String>, networks: Vec<String>, volumes: Vec<String>, images: Vec<String> },
    Labelled { label: Label, value: String, images: Option<String> },
}

const DEADLINE: Duration = Duration::from_secs(20);

impl Cleanup {
    pub(crate) fn containers(docker: &Docker, containers: Vec<String>) -> Self { Self::objects(docker, containers, Vec::new()) }

    pub(crate) fn images(docker: &Docker, images: Vec<String>) -> Self { Self::objects(docker, Vec::new(), images) }

    pub(crate) fn objects(docker: &Docker, containers: Vec<String>, images: Vec<String>) -> Self { Self::named(docker, containers, Vec::new(), Vec::new(), images) }

    pub(crate) fn named(docker: &Docker, containers: Vec<String>, networks: Vec<String>, volumes: Vec<String>, images: Vec<String>) -> Self {
        Self(DropGuard::new((docker.clone(), Scope::Named { containers, networks, volumes, images }), reconcile))
    }

    pub(crate) fn labelled(docker: &Docker, label: Label, value: String, images: Option<String>) -> Self { Self(DropGuard::new((docker.clone(), Scope::Labelled { label, value, images }), reconcile)) }

    pub(crate) async fn closed(self) -> io::Result<()> {
        let (docker, scope) = &*self.0;
        released(docker, scope).await?;
        drop(DropGuard::dismiss(self.0));
        Ok(())
    }
}

fn reconcile((docker, scope): (Docker, Scope)) {
    std::thread::Builder::new()
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                let connect = async {
                    match docker.reach() {
                        Reach::Socket(socket) | Reach::Guest { socket, .. } => reached(socket),
                        Reach::Machine(original) => dialed(&original.reconnect().await?),
                    }
                };
                let docker = timeout(DEADLINE, connect).await?.map_err(io::Error::other)?;
                released(&docker, &scope).await
            })
        })
        .and_then(|worker| worker.join().map_err(|_| io::Error::other("host fixture cleanup thread terminated")))
        .flatten()
        .err()
        .into_iter()
        .for_each(|source| {
            let _written = writeln!(io::stderr().lock(), "host fixture cleanup failed: {source}");
        });
}

// --- [RELEASE] -------------------------------------------------------------------------

async fn released(docker: &Docker, scope: &Scope) -> io::Result<()> {
    let containers = async |names| remove("container", names, async |id| discarded(docker, id).await).await;
    let (containers, networks, volumes, images) = match scope {
        Scope::Named { containers: ids, networks, volumes, images } => {
            let [ids, networks, volumes, images] = [ids, networks, volumes, images].map(|names| Ok(Cow::Borrowed(names.as_slice())));
            (containers(ids).await, networks, volumes, images)
        }
        Scope::Labelled { label, value, images } => {
            let filters = || Some([("label".to_owned(), vec![format!("{label}={value}")])].into());
            let owns = |held: Option<&HashMap<String, String>>| labelled(held, *label) == Some(value.as_str());
            let ids = listed(docker.list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })), |containers| {
                containers.into_iter().filter(|container| owns(container.labels.as_ref())).filter_map(|container| container.id).collect()
            })
            .await;
            let containers = containers(ids).await;
            let (networks, volumes, images) = tokio::join!(
                listed(docker.list_networks(Some(ListNetworksOptions { filters: filters() })), |networks| {
                    networks.into_iter().filter(|network| owns(network.labels.as_ref())).filter_map(|network| network.id).collect()
                }),
                listed(docker.list_volumes(Some(ListVolumesOptions { filters: filters() })), |volumes| {
                    volumes.volumes.into_iter().flatten().filter(|volume| owns(Some(&volume.labels))).map(|volume| volume.name).collect()
                }),
                async {
                    match images {
                        Some(prefix) => {
                            let filters = Some([("reference".to_owned(), vec![format!("{prefix}*")])].into());
                            listed(docker.list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })), |images| {
                                images.into_iter().flat_map(|image| image.repo_tags).filter(|tag| tag.starts_with(prefix)).collect()
                            })
                            .await
                        }
                        None => Ok(Cow::Borrowed(&[][..])),
                    }
                }
            );
            (containers, networks, volumes, images)
        }
    };
    let (networks, volumes, images) = tokio::join!(
        remove("network", networks, async |id| gone(docker.remove_network(id).await).map(drop)),
        remove("volume", volumes, async |name| gone(docker.remove_volume(name, None::<RemoveVolumeOptions>).await).map(drop)),
        remove("image", images, async |tag| gone(docker.remove_image(tag, None::<RemoveImageOptions>, None).await).map(drop))
    );
    completed(containers.into_iter().chain(networks).chain(volumes).chain(images))
}

async fn listed<'names, T>(listing: impl Future<Output = Result<T, Error>>, names: impl FnOnce(T) -> Vec<String>) -> io::Result<Cow<'names, [String]>> {
    timeout(DEADLINE, listing).await?.map(|observed| Cow::Owned(names(observed))).map_err(io::Error::other)
}

async fn remove(kind: &str, names: io::Result<Cow<'_, [String]>>, operation: impl AsyncFn(&str) -> Result<(), DockerError>) -> Vec<Failure> {
    match names {
        Ok(names) => failures(&names, |name| format!("remove {kind} `{name}`"), async |name| timeout(DEADLINE, operation(name)).await?.map_err(io::Error::other)).await,
        Err(source) => vec![Failure { subject: format!("list {kind}s"), source }],
    }
}
