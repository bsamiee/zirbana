use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};

use bollard::query_parameters::{PushImageOptions, RemoveImageOptions, TagImageOptions};
use futures::TryStreamExt as _;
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
use zirbana_planner::docker::{Change, Gateway, Project, Steps, planned, registry};
use zirbana_types::Name;

use super::probe::ready;
use super::{Docker, changed, hashed, inspected, observed};
use crate::fetch::exchanged;
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(30);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn served(docker: &Docker, gateway: Gateway, bound: NonZero<usize>) -> Result<SocketAddr, NEVec<DriverError>> {
    let wanted = registry(gateway).map_err(DriverError::from)?;
    let name = wanted.name.as_str();
    let held = observed(docker, &Project::Registry, bound).await?;
    let Steps { prepared, waves, cleared } = planned(&Project::Registry, slice::from_ref(&wanted), &[], &held).map_err(DriverError::from)?;
    for change in iter::chain(prepared, waves.into_iter().flatten()).chain(cleared) {
        match change {
            Change::Unchanged { name: _ } => {
                docker.start_container(name, None).await.map_err(DriverError::from)?;
                ready(docker, &wanted).await?;
            }
            change => Box::pin(changed(docker, change)).await?,
        }
    }
    let ports = inspected(docker, name).await?.and_then(|container| container.network_settings?.ports);
    let published = ports.into_iter().flatten().flat_map(|(_, bindings)| bindings.into_iter().flatten()).find_map(|binding| binding.host_port);
    let published = published.ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })?;
    let port = published.parse::<u16>().map_err(|source| DriverError::Ported { container: name.to_owned(), source })?;
    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

pub async fn pushed(docker: &Docker, registry: SocketAddr, image: &Digest, backend: &Name, app: &Name) -> Result<Digests<Digest>, NEVec<DriverError>> {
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
    Ok(Digests { manifest: hashed(&manifest), config: decoded.config().digest().clone() })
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
