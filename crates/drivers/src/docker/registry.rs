use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;

use bollard::errors::Error;
use bollard::models::ContainerCreateResponse;
use bollard::query_parameters::{CreateContainerOptions, PushImageOptions, RemoveImageOptions, TagImageOptions};
use futures::TryStreamExt as _;
use hmac_sha256::Hash;
use http::header::{ACCEPT, HOST};
use http::{Request, StatusCode};
use hyper::body::Bytes;
use nonempty_collections::NEVec;
use oci_spec::image::{Digest, ImageManifest, MediaType, ToDockerV2S2 as _};
use tokio::net::TcpStream;
use tokio::time;
use tokio::time::error::Elapsed;
use validated::Validated;
use zirbana_catalog::Digests;
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, registry};
use zirbana_types::Name;

use super::{Docker, changed, daemon, discarded, inspected, warned};
use crate::fetch::exchanged;
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(30);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn served(docker: &Docker) -> Result<SocketAddr, NEVec<DriverError>> {
    const PROBED: &str = "/v2/";
    const PAUSE: Duration = Duration::from_millis(200);
    let (image, wanted) = registry();
    let name = wanted.name.as_str();
    Box::pin(changed(docker, Change::Pull(image))).await?;
    let held = inspected(docker, name).await?;
    let pinned = held.as_ref().and_then(|container| container.config.as_ref()?.image.as_ref()) == wanted.body.image.as_ref();
    if !pinned {
        let stale = held.map(|container| container.id.ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })).transpose()?;
        if let Some(id) = stale {
            discarded(docker, &id).await?;
        }
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let created = docker.create_container(Some(options), wanted.body).await.map(|ContainerCreateResponse { id: _, warnings }| warned(name, warnings));
        match created {
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => Ok(()),
            created => created.map_err(DriverError::from),
        }?;
    }
    docker.start_container(name, None).await.map_err(DriverError::from)?;
    let ports = inspected(docker, name).await?.and_then(|container| container.network_settings?.ports);
    let published = ports.into_iter().flatten().flat_map(|(_, bindings)| bindings.into_iter().flatten()).find_map(|binding| binding.host_port);
    let published = published.ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })?;
    let port = published.parse::<u16>().map_err(|source| DriverError::Ported { container: name.to_owned(), source })?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut last = None;
    let polled = time::timeout(WITHIN, async {
        loop {
            let Err(failed) = got(address, PROBED).await else { return };
            last = Some(failed);
            time::sleep(PAUSE).await;
        }
    });
    polled.await.map_err(|Elapsed { .. }| last.unwrap_or_else(|| DriverError::Stalled { call: Call::Registry { path: PROBED.to_owned() }, within: WITHIN }))?;
    Ok(address)
}

pub async fn pushed(docker: &Docker, registry: SocketAddr, image: &Digest, backend: &Name, app: &Name) -> Result<Digests<String>, NEVec<DriverError>> {
    daemon(docker).await?.loopback.ok_or(PlanError::Untunnelled).map_err(DriverError::from)?;
    let (repository, tag) = (format!("{registry}/{backend}/{app}"), image.digest());
    let tagged = format!("{repository}:{tag}");
    docker.tag_image(image.as_ref(), Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await.map_err(DriverError::from)?;
    let options = PushImageOptions { tag: Some(tag.to_owned()), ..PushImageOptions::default() };
    let pushing = docker.push_image(&repository, Some(options), None).try_for_each(async |_| Ok(())).await.map_err(|source| DriverError::registry(tagged.clone(), source));
    let untagged = docker.remove_image(&tagged, Some(RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() }), None).await.map_err(DriverError::from);
    Validated::from(pushing).map2(Validated::from(untagged), |(), _| ()).ok()?;
    let path = format!("/v2/{backend}/{app}/manifests/{tag}");
    let call = || Call::Registry { path: path.clone() };
    let manifest = time::timeout(WITHIN, got(registry, &path)).await.map_err(|Elapsed { .. }| DriverError::Stalled { call: call(), within: WITHIN })??;
    let decoded = serde_path_to_error::deserialize::<_, ImageManifest>(&mut serde_json::Deserializer::from_slice(&manifest));
    let decoded = decoded.map_err(|source| DriverError::Undecoded { call: call(), source })?;
    Ok(Digests { manifest: format!("sha256:{}", hex::encode(Hash::hash(&manifest))), config: decoded.config().digest().to_string() })
}

async fn got(address: SocketAddr, path: &str) -> Result<Bytes, DriverError> {
    let manifest = MediaType::ImageManifest;
    #[expect(clippy::expect_used, reason = "An OCI image manifest has a Docker v2 schema 2 media type")]
    let schema2 = manifest.to_docker_v2s2().expect("the Docker type of a manifest");
    let call = Call::Registry { path: path.to_owned() };
    let request = Request::get(path).header(HOST, address.to_string()).header(ACCEPT, manifest.as_ref()).header(ACCEPT, schema2).body(String::new());
    let request = request.map_err(|source| DriverError::Request { call: call.clone(), source })?;
    let stream = TcpStream::connect(address).await.map_err(|source| DriverError::Connect { call: call.clone(), source })?;
    let answer = exchanged(stream, &call, request).await?;
    (answer.status() == StatusCode::OK).ok_or_else(|| DriverError::Answered { call, status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })?;
    Ok(answer.into_body())
}
