use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::helpers::{HelperContainer, IMAGES};
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, own};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_project_is_planned_at_every_moment_of_its_container_restarting() -> Result<(), Box<dyn Error>> {
    let bound = const { NonZero::new(4).unwrap() };
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let project = Project::new(Namespace::new("zirbana-docker-restarts"), std::process::id().to_string());
    own(None, &[Object::Labelled(&project.namespace.key(Label::Project), &project.to_string())])?;
    let image = IMAGES.curl.clone();
    let network = docker.ensure_network(&project.namespace, project.network()).await?;
    let endpoints = HashMap::from([(project.network().name, EndpointSettings::default())]);
    let body = ContainerCreateBody {
        entrypoint: Some(["sleep", "0.05"].map(str::to_owned).into()),
        host_config: Some(HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), ..RestartPolicy::default() }), ..HostConfig::default() }),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints) }),
        ..ContainerCreateBody::default()
    };
    let spec = ContainerSpec { project: project.clone(), name: project.container_name("loop"), identity: "loop".to_owned(), image, body, .. };
    let id = docker.create(&spec).await?;
    docker.api().start_container(&id, None).await?;
    for _ in 0..1500 {
        let observed = docker.observe_project(&project, bound).await.map_err(|failures| format!("{failures:?}"))?;
        let members = BTreeMap::from([(network.clone(), BTreeSet::from([id.clone()]))]);
        (observed.network_members == members).ok_or_else(|| format!("{:?} are no endpoints of the restarting container {id}", observed.network_members))?;
        drop(Plan::new(&project, core::slice::from_ref(&spec), &[], &observed)?);
    }
    Ok(())
}

#[tokio::test]
async fn a_project_is_planned_at_every_moment_of_a_helper_in_its_network_and_refused_beside_a_stranger() -> Result<(), Box<dyn Error>> {
    let bound = const { NonZero::new(4).unwrap() };
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let project = Project::new(Namespace::new("zirbana-docker-helped"), std::process::id().to_string());
    let stranger = Namespace::new("zirbana-docker-stranger");
    own(None, &[Object::Labelled(&project.namespace.key(Label::Project), &project.to_string())])?;
    let network = project.network().name;
    let networking_config = Some(NetworkingConfig { endpoints_config: Some([(network.clone(), EndpointSettings::default())].into()) });
    let body = ContainerCreateBody { networking_config, ..ContainerCreateBody::default() };
    let spec = ContainerSpec { project: project.clone(), name: project.container_name("app"), identity: "app".to_owned(), image: IMAGES.curl.clone(), body, .. };
    docker.ensure_network(&project.namespace, project.network()).await?;
    let image = docker.acquire(&spec.image, None).await?.id.to_string();
    let started = async |namespace: &Namespace| {
        let joining = HostConfig { network_mode: Some(network.clone()), ..HostConfig::default() };
        HelperContainer::start(&docker, namespace, ContainerCreateBody { image: Some(image.clone()), host_config: Some(joining), ..ContainerCreateBody::default() }, None).await
    };
    let planned = async || {
        let observed = docker.observe_project(&project, bound).await.map_err(|failures| format!("{failures:?}"))?;
        Ok::<_, Box<dyn Error>>(Plan::new(&project, core::slice::from_ref(&spec), &[], &observed))
    };
    let helping = async {
        for _ in 0..10 {
            started(&project.namespace).await?.close().await?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let planning = async {
        loop {
            if let Err(refused) = planned().await? {
                break Err::<core::convert::Infallible, Box<dyn Error>>(refused.into());
            }
        }
    };
    tokio::select! {
        helped = helping => helped?,
        Err(refused) = planning => return Err(refused),
    }
    let beside = started(&stranger).await?;
    let refused = planned().await?;
    beside.close().await?;
    assert!(matches!(refused, Err(DockerError::Conflict(_))), "{refused:?} beside a container of another program");
    Ok(())
}
