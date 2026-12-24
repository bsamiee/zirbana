use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::path::Path;

use bollard::models::{ContainerCreateBody, ExecConfig};
use bollard::query_parameters::CreateContainerOptions;
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::connections::probe_image;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::{Docker, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, own};
use zirbana_registry::PinnedImage;

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMESPACE: Namespace = Namespace::new("zirbana-docker-files");

const WITHOUT_PROGRAMS: &str = "ghcr.io/static-web-server/static-web-server:2.44.3@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717";

async fn started(image: &PinnedImage, command: &[&str]) -> Result<(Docker, String), Box<dyn Error>> {
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let image = docker.acquire(image, None).await?.id.to_string();
    let command = command.iter().map(|&word| word.to_owned()).collect::<Vec<_>>();
    let project = Project::new(NAMESPACE, Uuid::new_v4().simple().to_string());
    own(None, &[Object::Labelled(&project.namespace.key(Label::Project), &project.to_string())])?;
    let body = ContainerCreateBody { image: Some(image), entrypoint: (!command.is_empty()).then_some(command), labels: Some(project.labels()), ..ContainerCreateBody::default() };
    let container = docker.api().create_container(None::<CreateContainerOptions>, body).await?.id;
    docker.api().start_container(&container, None).await?;
    Ok((docker, container))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_file_is_replaced_whole_with_its_mode_in_a_container_with_no_programs() -> Result<(), Box<dyn Error>> {
    let (docker, container) = started(&PinnedImage::parse(WITHOUT_PROGRAMS)?, &[]).await?;
    for (mode, content) in [(0o640, b"first".as_slice()), (0o600, b"second \0 generation")] {
        docker.replace_file(&NAMESPACE, &container, Upload { path: "/public/settings.toml".to_owned(), mode, bytes: content.to_vec().into(), .. }).await?;
    }
    let mode = docker.file_status(&container, "/public/settings.toml").await?.map(|held| held.file_mode & 0o777);
    let content = docker.read_file(&container, "/public/settings.toml", 1024).await?;
    let mut folder = Vec::new();
    docker.download_archive(&container, "/public", &mut folder).await?;
    let staged = folder.windows(7).any(|name| name == b".staged");
    assert_eq!((mode, content, staged), (Some(0o640), Some(b"second \0 generation".to_vec()), false));
    Ok(())
}

#[tokio::test]
async fn a_command_that_reads_none_of_its_input_still_returns_its_output_and_status() -> Result<(), Box<dyn Error>> {
    let (docker, container) = started(&probe_image()?, &["sleep", "60"]).await?;
    let config = ExecConfig { cmd: Some(["sh", "-c", "echo refused >&2; exit 9"].map(str::to_owned).into()), ..ExecConfig::default() };
    let captured = docker.capture(&container, config, Some(&vec![b'x'; 8 << 20]), Limits { .. }).await?;
    assert_eq!((captured.stderr.as_slice(), captured.status), (b"refused\n".as_slice(), 9));
    Ok(())
}

#[tokio::test]
async fn the_peers_of_a_container_are_the_other_ends_of_its_established_connections() -> Result<(), Box<dyn Error>> {
    const CONNECTED: &str = "sleep 60 | nc -l -p 9000 & sleep 1; sleep 60 | nc 127.0.0.1 9000 & exec sleep 60";
    let (docker, container) = started(&probe_image()?, &["sh", "-c", CONNECTED]).await?;
    let connected = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match docker.tcp_peers(&container).await {
                Ok(peers) if peers.is_empty() => tokio::time::sleep(Duration::from_millis(200)).await,
                settled => break settled,
            }
        }
    })
    .await;
    let peers = connected??;
    assert_eq!((peers.len(), peers.iter().all(|peer| peer.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST))), (2, true), "{peers:?}");
    assert!(peers.iter().any(|peer| peer.port() == 9000), "{peers:?}");
    Ok(())
}
