use core::mem::DropGuard;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};

use bollard::errors::Error;
use bollard::query_parameters::{ListContainersOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions, RemoveImageOptions, RemoveVolumeOptions};
use tokio::time::timeout;
use zirbana_deployment::ownership::{NAMESPACE, labelled};
use zirbana_docker::projects::warn;
use zirbana_docker::{Docker, DockerError, Host, Label};

use super::{Failure, completed, failures};

// --- [OWNERSHIP] -----------------------------------------------------------------------

pub(crate) struct Cleanup(DropGuard<(Docker, Scope), fn((Docker, Scope))>);

enum Scope {
    Named(Objects),
    Labelled { label: Label, value: String, images: Option<String> },
}

#[derive(Default)]
struct Objects {
    containers: Vec<String>,
    networks: Vec<String>,
    volumes: Vec<String>,
    images: Vec<String>,
}

const DEADLINE: Duration = Duration::from_secs(20);

impl Cleanup {
    pub(crate) fn containers(docker: &Docker, containers: Vec<String>) -> Self { Self::named(docker, containers, Vec::new(), Vec::new(), Vec::new()) }

    pub(crate) fn images(docker: &Docker, images: Vec<String>) -> Self { Self::named(docker, Vec::new(), Vec::new(), Vec::new(), images) }

    pub(crate) fn named(docker: &Docker, containers: Vec<String>, networks: Vec<String>, volumes: Vec<String>, images: Vec<String>) -> Self {
        Self(DropGuard::new((docker.clone(), Scope::Named(Objects { containers, networks, volumes, images })), reconcile))
    }

    pub(crate) fn labelled(docker: &Docker, label: Label, value: String, images: Option<String>) -> Self { Self(DropGuard::new((docker.clone(), Scope::Labelled { label, value, images }), reconcile)) }

    pub(super) fn acquired_container(&mut self, id: String) { self.0.1 = Scope::Named(Objects { containers: vec![id], ..Objects::default() }); }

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
                    let host = match docker.host() {
                        Host::Ssh(original) => Host::Ssh(original.reconnect().await?),
                        local => local.clone(),
                    };
                    Docker::connect(host)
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
    let remove_containers = async |names| remove("container", names, async |id| docker.remove(id).await).await;
    let (containers, networks, volumes, images) = match scope {
        Scope::Named(Objects { containers, networks, volumes, images }) => {
            let [containers, networks, volumes, images] = [containers, networks, volumes, images].map(|names| Ok(Cow::Borrowed(names.as_slice())));
            (remove_containers(containers).await, networks, volumes, images)
        }
        Scope::Labelled { label, value, images } => {
            let filters = Some(HashMap::from([("label".to_owned(), vec![format!("{}={value}", NAMESPACE.key(*label))])]));
            let owns = |held: Option<&HashMap<String, String>>| labelled(held, *label) == Some(value.as_str());
            tokio::join!(
                async {
                    let ids = listed(docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })), |containers| {
                        containers.into_iter().filter(|container| owns(container.labels.as_ref())).filter_map(|container| container.id).collect()
                    })
                    .await;
                    remove_containers(ids).await
                },
                listed(docker.api().list_networks(Some(ListNetworksOptions { filters: filters.clone() })), |networks| {
                    networks.into_iter().filter(|network| owns(network.labels.as_ref())).filter_map(|network| network.id).collect()
                }),
                listed(docker.api().list_volumes(Some(ListVolumesOptions { filters: filters.clone() })), |volumes| {
                    warn("fixture volumes", volumes.warnings.into_iter().flatten());
                    volumes.volumes.into_iter().flatten().filter(|volume| owns(Some(&volume.labels))).map(|volume| volume.name).collect()
                }),
                async {
                    match images {
                        Some(prefix) => {
                            let filters = Some([("reference".to_owned(), vec![format!("{prefix}*")])].into());
                            listed(docker.api().list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })), |images| {
                                images.into_iter().flat_map(|image| image.repo_tags).filter(|tag| tag.starts_with(prefix)).collect()
                            })
                            .await
                        }
                        None => Ok(Cow::Borrowed(&[][..])),
                    }
                }
            )
        }
    };
    let remove_volume = async |name: &str| {
        let owned = match scope {
            Scope::Labelled { label, value, .. } => docker.volume(name).await?.is_some_and(|volume| labelled(Some(&volume.labels), *label) == Some(value.as_str())),
            Scope::Named(_) => true,
        };
        match owned {
            true => missing_ok(docker.api().remove_volume(name, None::<RemoveVolumeOptions>).await),
            false => Ok(()),
        }
    };
    let image_options = RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() };
    let (networks, volumes, images) = tokio::join!(
        remove("network", networks, async |id| missing_ok(docker.api().remove_network(id).await)),
        remove("volume", volumes, remove_volume),
        remove("image", images, async |tag| missing_ok(docker.api().remove_image(tag, Some(image_options.clone()), None).await))
    );
    completed(containers.into_iter().chain(networks).chain(volumes).chain(images))
}

fn missing_ok<T>(removal: Result<T, Error>) -> Result<(), DockerError> {
    match removal {
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
        removal => Ok(removal.map(drop)?),
    }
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
