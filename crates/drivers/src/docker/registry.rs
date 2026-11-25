//! The tunnelled registry of `docs/DESIGN.md` section 09.2, on the deploying computer's Docker and published on its loopback.
//!
//! Each machine's Docker reaches it at a port of its own loopback that the machine's SSH connection forwards back, as Kamal's local registry
//! is (decision 41, gap 04.10 rows 01 and 02 of `docs/research/phase-07-plan.md`).
//!
//! The registry is distribution v3.1.2, the newest release, which serves `registry serve /etc/distribution/config.yml` on port 5000 and keeps
//! what it holds under `/var/lib/registry`.

use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, PushImageOptions, RemoveContainerOptions, RemoveImageOptions, TagImageOptions};
use futures::{TryStreamExt as _, future};
use hmac_sha256::Hash;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{ACCEPT, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use nonempty_collections::{NEVec, nev};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::time;
use zirbana_catalog::Digests;
use zirbana_planner::docker::{Change, Image, PROJECT, Route, Untunnelled};
use zirbana_types::Name;

use super::{Docker, DriverError, changed, daemon, gone};

/// The registry on `docker`, at the loopback address of this computer it is published on, created where Docker holds none at the pin's image
/// and started where it stopped.
///
/// It is published on `127.0.0.1` at a port Docker draws, which a machine's forward names at each connection (gap 04.10 row 01), and keeps its
/// images in the volume of its name, which a recreate at a newer pin keeps. It takes no restart policy, since each deploy starts it. Its address
/// is answered once `GET /v2/` answers 200 there, since on a Mac Lima forwards a published port of its guest to the Mac's loopback a moment
/// after the container listens, and a machine's forward and the read of a pushed manifest both connect there.
pub async fn served(docker: &Docker) -> Result<SocketAddr, NEVec<DriverError>> {
    /// The registry's container, and the volume that keeps what it holds across a recreate, named under the engine's `zirbana.` as no
    /// project's object is, each of which takes `zirbana.<backend>.<environment>` (decision 213).
    const NAME: &str = "zirbana.registry";
    /// The port the registry serves inside its container.
    const SERVED: &str = "5000/tcp";
    /// distribution v3.1.2 by the index digest its project publishes to the GitHub Container Registry, the same platform digests it publishes
    /// to Docker Hub as `distribution/distribution` (decision 524), read with `regctl` on 2026-11-25.
    const IMAGE: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const READY: Duration = Duration::from_secs(30);
    let digest = IMAGE.rsplit_once('@').map_or(IMAGE, |(_, digest)| digest);
    Box::pin(changed(docker, Change::Pull(Image { name: IMAGE.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry(IMAGE.to_owned())] }))).await?;
    let held = gone(docker.inspect_container(NAME, None).await).map_err(DriverError::from)?;
    let pinned = held.as_ref().and_then(|held| held.config.as_ref()?.image.as_deref()) == Some(IMAGE);
    if held.is_some() && !pinned {
        docker.remove_container(NAME, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await.map_err(DriverError::from)?;
    }
    if !pinned {
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
        let kept = Mount { target: Some("/var/lib/registry".to_owned()), source: Some(NAME.to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() };
        let host_config = HostConfig { port_bindings: Some(HashMap::from([(SERVED.to_owned(), Some(vec![binding]))])), mounts: Some(vec![kept]), ..HostConfig::default() };
        let labels = Some(HashMap::from([(PROJECT.to_owned(), "registry".to_owned())]));
        let body = ContainerCreateBody { image: Some(IMAGE.to_owned()), labels, host_config: Some(host_config), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await.map_err(DriverError::from)?;
    }
    // Docker answers 304 for a container already running, which `bollard` reads as done.
    docker.start_container(NAME, None).await.map_err(DriverError::from)?;
    let ports = docker.inspect_container(NAME, None).await.map_err(DriverError::from)?.network_settings.and_then(|settings| settings.ports);
    let published = ports.and_then(|ports| ports.get(SERVED).cloned().flatten()).into_iter().flatten().find_map(|binding| binding.host_port);
    let unpublished = || io::Error::new(ErrorKind::NotFound, format!("`{NAME}` publishes no port for {SERVED}"));
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, published.ok_or_else(unpublished).map_err(DriverError::from)?.parse::<u16>().map_err(io::Error::other).map_err(DriverError::from)?));
    let deadline = time::Instant::now() + READY;
    let unready = || io::Error::new(ErrorKind::TimedOut, format!("`{NAME}` answered no `GET /v2/` at {address} within {} seconds", READY.as_secs()));
    loop {
        let answered = time::timeout_at(deadline, got(address, "/v2/")).await.map_err(|_elapsed| DriverError::from(unready()))?;
        match answered {
            Ok((StatusCode::OK, _)) => break,
            // A port Lima does not forward yet refuses or resets a connection, and a registry not yet listening behind Docker's proxy ends
            // one, so each failure is tried again until the deadline, which returns the last.
            answered if time::Instant::now() >= deadline => {
                return Err(answered.map_or_else(|failed| failed, |(status, _)| io::Error::other(format!("`{NAME}` answered {status} to `GET /v2/` at {address}")).into()).into());
            }
            _ => time::sleep(Duration::from_millis(200)).await,
        }
    }
    Ok(address)
}

/// Pushes `image`, an id of `docker`'s store, to the registry at `registry` as the app `app` of `backend`, and answers the digests the registry
/// holds it by, which a machine pulls it by (`tunnelled` of the planner).
///
/// The image is tagged `<registry>/<backend>/<app>:<the id's hex>` for the push alone and untagged after, so this computer's store keeps no
/// name holding a port drawn for one start. The manifest is read back by that tag, its digest the SHA-256 of its bytes and its config's digest
/// the one it names, since a push from a graph driver's store writes a manifest of its own (`docs/DESIGN.md` section 09.2). A Docker that pushes
/// no plain HTTP to loopback is refused before the push, as a machine's is before its pull.
pub async fn pushed(docker: &Docker, registry: SocketAddr, image: &str, backend: &Name, app: &Name) -> Result<Digests<String>, DriverError> {
    /// What a manifest names of the config it holds.
    #[derive(Deserialize)]
    struct Manifest {
        config: Descriptor,
    }
    #[derive(Deserialize)]
    struct Descriptor {
        digest: String,
    }
    daemon(docker).await?.loopback.ok_or(Untunnelled)?;
    let (repository, tag) = (format!("{registry}/{backend}/{app}"), image.trim_start_matches("sha256:"));
    let named = format!("{repository}:{tag}");
    docker.tag_image(image, Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await?;
    let pushing = docker.push_image(&repository, Some(PushImageOptions { tag: Some(tag.to_owned()), ..PushImageOptions::default() }), None).try_for_each(async |_| Ok(())).await;
    let untagged = docker.remove_image(&named, Some(RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() }), None).await;
    pushing.map_err(|source| DriverError::Registry { image: named.clone(), source })?;
    untagged?;
    let (status, manifest) = got(registry, &format!("/v2/{backend}/{app}/manifests/{tag}")).await?;
    (status == StatusCode::OK).ok_or_else(|| io::Error::other(format!("the tunnelled registry answered {status} for the manifest of `{named}`")))?;
    let Manifest { config: Descriptor { digest: config } } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&manifest)).map_err(io::Error::other)?;
    Ok(Digests { manifest: format!("sha256:{}", hex::encode(Hash::hash(&manifest))), config })
}

/// The status and body the registry at `address` answers a `GET` of `path` on a connection of its own, accepting an image manifest of OCI's
/// media type, which this computer's containerd store pushes, and of Docker's, which a graph driver's pushes.
async fn got(address: SocketAddr, path: &str) -> Result<(StatusCode, Bytes), DriverError> {
    const MANIFESTS: &str = "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";
    let (mut sender, connection) = http1::handshake::<_, Empty<Bytes>>(TokioIo::new(TcpStream::connect(address).await?)).await?;
    let request = Request::get(path).header(HOST, address.to_string()).header(ACCEPT, MANIFESTS).body(Empty::new()).map_err(io::Error::other)?;
    // The sender drops with its answer, which ends the connection, so a peer that closes first fails the request as an incomplete message.
    let answered = async move {
        let answer = sender.send_request(request).await?;
        let status = answer.status();
        Ok::<_, hyper::Error>((status, answer.into_body().collect().await?.to_bytes()))
    };
    let (answered, ended) = future::join(answered, connection).await;
    let answered = answered?;
    ended?;
    Ok(answered)
}
