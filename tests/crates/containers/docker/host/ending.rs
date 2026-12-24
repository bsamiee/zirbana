use core::error::Error;
use core::time::Duration;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::Path;

use bollard::models::{ContainerCreateBody, NetworkCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, WaitContainerOptions};
use rustix::io::fcntl_dupfd_cloexec;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::connections::probe_image;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, DockerError, Host, Label, Namespace, Owner};
use zirbana_docker_tests::{Object, own};

// --- [FIXTURES] ------------------------------------------------------------------------

const ENDING: Duration = Duration::from_secs(20);

fn namespace() -> Result<Namespace, Box<dyn Error>> {
    let namespace = Namespace::from(format!("ending-{}", Uuid::new_v4().simple()));
    own(None, &[Object::Labelled(&namespace.key(Label::Project), "helper"), Object::Labelled(&namespace.key(Label::Home), "home")])?;
    Ok(namespace)
}

async fn removed(docker: &Docker, id: &str) -> Result<(), Box<dyn Error>> {
    match timeout(ENDING, docker.wait_exit(id, Some(WaitContainerOptions { condition: "removed".to_owned() }))).await? {
        Err(DockerError::Engine(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        ended => Ok(ended.map(drop)?),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_helper_ends_with_its_callers_connection_while_its_command_runs() -> Result<(), Box<dyn Error>> {
    let (docker, namespace) = (Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?, namespace()?);
    let image = docker.acquire(&probe_image()?, None).await?.id.to_string();
    let helper = Temporary::start(&docker, &namespace, ContainerCreateBody { image: Some(image), ..ContainerCreateBody::default() }, None).await?;
    let id = helper.id().to_owned();
    let command = ["sh", "-c", "trap '' TERM INT HUP; sleep 600"].map(str::to_owned);
    assert!(timeout(Duration::from_secs(1), helper.run(command.into(), Limits { .. })).await.is_err(), "the command outlasts its caller");
    drop(helper);
    removed(&docker, &id).await
}

#[tokio::test]
async fn a_reaper_removes_its_scope_once_its_caller_is_gone_though_the_engine_lacks_the_callers_socket_path() -> Result<(), Box<dyn Error>> {
    let (docker, namespace) = (Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?, namespace()?);
    let owner = Owner { home: "home".to_owned(), session: "session".to_owned(), engine: "engine".to_owned() };
    let labels = Some(owner.labels(&namespace));
    let image = docker.acquire(&probe_image()?, None).await?.id.to_string();
    let network = format!("{namespace}.network");
    docker.api().create_network(NetworkCreateRequest { name: network.clone(), labels: labels.clone(), ..NetworkCreateRequest::default() }).await?;
    let body = ContainerCreateBody { image: Some(image), entrypoint: Some(["sleep", "600"].map(str::to_owned).into()), stop_timeout: Some(0), labels, ..ContainerCreateBody::default() };
    let container = docker.api().create_container(None::<CreateContainerOptions>, body).await?.id;
    docker.api().start_container(&container, None).await?;

    let folder = fcntl_dupfd_cloexec(File::open("/var/run")?, 1 << 10)?;
    let caller = Docker::connect(Host::socket(Path::new(&format!("/proc/self/fd/{}/docker.sock", folder.as_raw_fd()))))?;
    let reaper = caller.reaper(Scope { namespace: &namespace, home: &owner.home, engine: &owner.engine, session: None, project: None }).await?;
    assert!(docker.container(&container).await?.is_some(), "the scope stays while its caller lives");
    drop(reaper);
    removed(&docker, &container).await?;
    timeout(ENDING, async {
        while docker.api().inspect_network(&network, None).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    Ok(())
}
