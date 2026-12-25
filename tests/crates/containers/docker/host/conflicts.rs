use core::assert_matches;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};
use std::net::TcpListener;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountType, NetworkCreateRequest, NetworkingConfig, PortBinding, VolumeCreateRequest};
use bollard::query_parameters::CreateContainerOptions;
use rstest::rstest;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::containers::ports::published;
use zirbana_docker::{ConflictOwner, ContainerSpec, DockerError, Project};
use zirbana_docker_tests::{Object, own};

use crate::{Outcome, PORT, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Holder {
    Container,
    Process,
}

fn publishing(project: &Project, port: Option<NonZero<u16>>) -> ContainerSpec {
    let mut spec = echoing(project, "web");
    let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: port.map(|port| port.to_string()) };
    spec.body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([(format!("{PORT}/tcp"), Some(vec![binding]))]));
    spec
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn names_that_belong_to_someone_else_are_refused_together_and_left_alone() -> Outcome<()> {
    let (engine, project) = (engine()?, project("conflicts")?);
    let (web, data, network) = (project.container_name("web"), project.container_name("data"), project.network().name);
    own(None, &[Object::Named(&web), Object::Named(&data), Object::Named(&network)])?;
    let image = engine.acquire(&IMAGES.curl, None).await?.id.to_string();
    engine
        .api()
        .create_container(Some(CreateContainerOptions { name: Some(web.clone()), ..CreateContainerOptions::default() }), ContainerCreateBody { image: Some(image), ..ContainerCreateBody::default() })
        .await?;
    engine.api().create_network(NetworkCreateRequest { name: network.clone(), ..NetworkCreateRequest::default() }).await?;
    engine.api().create_volume(VolumeCreateRequest { name: Some(data.clone()), ..VolumeCreateRequest::default() }).await?;
    let foreign = async || Outcome::Ok((engine.container(&web).await?, engine.network(&network).await?, engine.volume(&data).await?));
    let before = foreign().await?;
    let mut spec = echoing(&project, "web");
    spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(network.clone(), EndpointSettings::default())])) });
    spec.body.host_config =
        Some(HostConfig { mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(data.clone()), target: Some("/data".to_owned()), ..Mount::default() }]), ..HostConfig::default() });
    let refused = engine.converge(&spec).await.map_err(Vec::from);
    let Err([DockerError::Conflict(conflicts)]) = refused.as_ref().map_err(Vec::as_slice) else { return Err(format!("{refused:?}").into()) };
    let named = conflicts.iter().map(|conflict| {
        let kind = match conflict.owner {
            ConflictOwner::Container(_) => "container",
            ConflictOwner::Network(_) => "network",
            ConflictOwner::Volume => "volume",
            _ => "other",
        };
        (kind, conflict.name.as_str())
    });
    assert_eq!(named.collect::<BTreeSet<_>>(), [("container", web.as_str()), ("network", &network), ("volume", &data)].into());
    assert_eq!(foreign().await?, before);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_port_that_is_taken_is_named_by_the_refusal(#[values(Holder::Container, Holder::Process)] holder: Holder) -> Outcome<()> {
    let (engine, project, other) = (engine()?, project("ports")?, project("ports")?);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = match holder {
        Holder::Process => NonZero::new(listener.local_addr()?.port()),
        Holder::Container => {
            let id = engine.converge(&publishing(&other, None)).await.map_err(shown)?;
            published(engine.container(&id).await?.as_slice()).into_iter().next()
        }
    };
    let refused = engine.converge(&publishing(&project, port)).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::PortAllocated { port: held, .. }]) if Some(*held) == port);
    Ok(())
}
