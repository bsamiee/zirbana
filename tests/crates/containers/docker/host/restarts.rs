use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::health::probe_image;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, Host, ImageReference, Namespace, Project};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_project_is_planned_at_every_moment_of_its_container_restarting() -> Result<(), Box<dyn Error>> {
    let bound = const { NonZero::new(4).unwrap() };
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let project = Project::new(Namespace::new("zirbana-docker-restarts"), std::process::id().to_string());
    let image = probe_image()?;
    docker.acquire(&image, None).await?;
    let network = docker.ensure_network(&project.namespace, project.network()).await?;
    let endpoints = HashMap::from([(project.network().name, EndpointSettings::default())]);
    let body = ContainerCreateBody {
        entrypoint: Some(["sleep", "0.05"].map(str::to_owned).into()),
        host_config: Some(HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), ..RestartPolicy::default() }), ..HostConfig::default() }),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints) }),
        ..ContainerCreateBody::default()
    };
    let spec = ContainerSpec { project: project.clone(), name: project.container_name("loop"), identity: "loop".to_owned(), image: ImageReference::from(&image), body, .. };
    let id = docker.create(&spec).await?;
    let planned = async {
        docker.api().start_container(&id, None).await?;
        for _ in 0..1500 {
            let observed = docker.observe_project(&project, bound).await.map_err(|failures| format!("{failures:?}"))?;
            let members = BTreeMap::from([(network.clone(), BTreeSet::from([id.clone()]))]);
            (observed.network_members == members).ok_or_else(|| format!("{:?} are no endpoints of the restarting container {id}", observed.network_members))?;
            drop(Plan::new(&project, core::slice::from_ref(&spec), &[], &observed)?);
        }
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    docker.remove_owned_container(&project, &id).await?;
    docker.remove_owned_network(&project, &network).await?;
    planned
}
