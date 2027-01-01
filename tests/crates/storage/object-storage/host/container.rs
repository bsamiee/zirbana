use core::{convert::identity, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::{io::ErrorKind, net::TcpListener};

use aws_sdk_s3::primitives::ByteStream;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountTmpfsOptions, MountType};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{AccessKey, write_error};
use zirbana_accounts::{Provider, ProviderError, Status};
use zirbana_docker::{ContainerSpec, Docker, Host, Label, Namespace, Project, ProjectClient};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_object_storage::container::{Container, DiskSpace, ServerConfig};
use zirbana_object_storage::{Endpoint, REGION};
use zirbana_object_storage::{Engine, servers::Server};

use super::Failure;

// --- [VALUES] --------------------------------------------------------------------------

const ENCRYPTION_KEY: &str = "bm90LWEtc2VjcmV0LWJ1dC0zMi1ieXRlcy1sb25nISE=";
const LIMIT: Duration = Duration::from_secs(90);
const MEBIBYTE: u64 = 1 << 20;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started(engine: Engine, port: NonZero<u16>, place: impl FnOnce(ContainerSpec) -> ContainerSpec) -> Result<(ProjectClient, String), Failure> {
    let project = Project::new(Namespace::new("zirbana-object-storage-tests"), format!("server-{:012x}", Uuid::new_v4().as_u128() >> 80));
    own(None, &[Object::Labelled(&project.namespace.key(Label::Project), &project.name)])?;
    let image = match engine {
        Engine::Seaweedfs => "seaweedfs",
        Engine::Rustfs => "rustfs",
    };
    let encryption_key = SecretString::from(ENCRYPTION_KEY);
    let config = ServerConfig { engine, encryption_key: &encryption_key, .. };
    let spec = place(config.container(&project, "store", zirbana_docker_tests::image(image)?.parse()?, Some(port))?);
    let (docker, name) = (Docker::connect(Host::socket(engine_socket()?))?.project(&project, NonZero::<usize>::MIN), spec.name.clone());
    Box::pin(docker.converge(&spec.into())).await?;
    Ok((docker, name))
}

fn free_port() -> Result<NonZero<u16>, Failure> { Ok(NonZero::new(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port()).ok_or("a free port")?) }

fn on_small_disk(spec: ContainerSpec) -> ContainerSpec {
    let options = MountTmpfsOptions { size_bytes: i64::try_from(256 * MEBIBYTE).ok(), mode: Some(0o1777), ..MountTmpfsOptions::default() };
    let memory = Mount { target: Some("/data".to_owned()), typ: Some(MountType::TMPFS), tmpfs_options: Some(options), ..Mount::default() };
    let host = HostConfig { mounts: Some(vec![memory]), ..spec.body.0.host_config.unwrap_or_default() };
    ContainerSpec { body: ContainerCreateBody { host_config: Some(host), ..spec.body.0 }.into(), ..spec }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_container_admits_its_own_root_alone_after_a_restart_too(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let port = free_port()?;
    let (docker, name) = started(engine, port, identity).await?;
    let container = Container { docker: &docker, name: &name, engine, .. };
    container.with_server(LIMIT, async |server: Server| Ok::<_, Failure>(server.create_bucket("files").await?)).await?;

    docker.restart(&name).await?;
    let running = docker.container(&name).await?.ok_or("the container is gone")?;
    Box::pin(docker.wait_ready(&running)).await?;
    let buckets = container.with_server(LIMIT, async |server: Server| Ok::<_, Failure>(server.storage().bucket_names().await?)).await?;
    assert_eq!(buckets, ["files".to_owned()].into(), "the container keeps its root login");
    let endpoint = Endpoint::new(&format!("http://{}:{port}", Ipv4Addr::LOCALHOST), REGION);
    let guessed = Server::connect(engine, &endpoint, AccessKey { id: "Administrator", secret: "guessed", session_token: None }, LIMIT)?;
    let refused = guessed.storage().bucket_names().await.err().map(|error| error.status());
    assert_eq!(refused, Some(Status::Forbidden), "the name of the root is known, and its password is not");
    assert_eq!(container.encryption_key().await?.expose_secret(), ENCRYPTION_KEY, "the key that objects are encrypted with");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_that_finds_no_room_for_a_write_tells_what_is_free_on_its_disk(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (docker, name) = started(engine, free_port()?, on_small_disk).await?;
    let container = Container { docker: &docker, name: &name, engine, .. };
    container.with_server(LIMIT, async |server: Server| Ok::<_, Failure>(server.create_bucket("files").await?)).await?;
    let DiskSpace { capacity, available } = container.disk_space().await?;
    assert_eq!(capacity, 256 * MEBIBYTE, "the disk of the server, and not that of its machine");

    docker.commands(&name).exec(["sh", "-c", &format!("dd if=/dev/zero of=/data/filler bs=1M count={}", available / MEBIBYTE - 2)]).await?;
    let writing = async |server: Server| {
        let incompressible = iter::repeat_with(|| Uuid::new_v4().into_bytes()).take(1 << 20).collect::<Vec<_>>().concat();
        let written = server.storage().s3().put_object().bucket("files").key("row").body(ByteStream::from(incompressible)).send().await;
        Ok::<_, Failure>(written.map(drop).map_err(write_error(Provider::from(engine)))?)
    };
    let refused = container.with_server(LIMIT * 2, writing).await.err().ok_or("16 MiB nothing can compress fit on a disk with 2 MiB")?;
    let kind = refused.downcast_ref::<ProviderError>().map(ProviderError::kind);
    assert_eq!(kind, Some(ErrorKind::Other), "neither the caller nor its rights are to blame: {refused:?}");
    let left = container.disk_space().await?.available;
    assert!(left < 4 * MEBIBYTE, "{left} bytes are left");
    Ok(())
}
