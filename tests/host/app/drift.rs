use core::error::Error;
use std::collections::BTreeSet;

use bollard::models::{ContainerConfig, ContainerCreateBody, ContainerInspectResponse, EndpointSettings, NetworkingConfig};
use bollard::query_parameters::{CreateContainerOptions, RemoveContainerOptions};
use serde_json::{Value, json};
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{Conflict, ConflictOwner, DockerError};

use super::fixture::{BASE, Trial, changes, id, native, native_output, running, trial};
use crate::support::cleanup::Cleanup;

fn declaration() -> Value { json!([{"id":"container:search","image":BASE,"command":["sleep","3600"]}]) }

fn unchanged(plan: &Plan, target: &str) {
    assert!(matches!(changes(plan).as_slice(), [Change::Unchanged { name, .. }] if name == target), "{plan:?}");
}

fn recreates(plan: &Plan, target: &str, predecessor: &str) {
    assert!(
        matches!(changes(plan).as_slice(), [Change::Pull(_), Change::Replace(members)] if members.len().get() == 1 && members.first().predecessor.as_deref() == Some(predecessor) && members.first().spec.name == target),
        "{plan:?}"
    );
}

async fn recreated(case: &Trial, change: impl FnOnce(&mut ContainerCreateBody)) -> Result<ContainerInspectResponse, Box<dyn Error>> {
    let name = case.name("search");
    let initial = case.inspect("search").await?;
    let predecessor = id(&initial)?.to_owned();
    let config = initial.config.ok_or("Docker omitted runtime config")?;
    let endpoints = initial.network_settings.and_then(|settings| settings.networks).ok_or("Docker omitted the network attachments")?;
    let endpoints_config = endpoints.into_iter().map(|(network, endpoint)| (network, EndpointSettings { aliases: endpoint.aliases, ..EndpointSettings::default() })).collect();
    let mut body = ContainerCreateBody {
        cmd: config.cmd,
        entrypoint: config.entrypoint,
        env: config.env,
        healthcheck: config.healthcheck,
        image: config.image,
        labels: config.labels,
        stop_signal: config.stop_signal,
        stop_timeout: config.stop_timeout,
        user: config.user,
        working_dir: config.working_dir,
        host_config: initial.host_config,
        networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints_config) }),
        ..ContainerCreateBody::default()
    };
    change(&mut body);
    let remove = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
    case.docker.api().remove_container(&predecessor, Some(remove)).await?;
    let created = case.docker.api().create_container(Some(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }), body).await?;
    case.docker.api().start_container(&created.id, None).await?;
    let held = case.docker.api().inspect_container(&created.id, None).await?;
    assert_eq!((id(&held)?, running(&held)), (created.id.as_str(), Some(true)), "the altered container runs");
    assert_ne!(id(&held)?, predecessor, "the altered container replaced the first");
    Ok(held)
}

#[tokio::test]
async fn copied_receipts_cannot_hide_an_extra_runtime_variable() -> Result<(), Box<dyn Error>> {
    Box::pin(trial("drift-env", async |case| {
        let desired = declaration();
        let target = case.name("search");
        case.apply(desired.clone()).await?;
        let original = case.inspect("search").await?.config.ok_or("Docker omitted runtime config")?;
        let extra = "EXTRA=manual";
        let drifted = recreated(case, |body| body.env.get_or_insert_default().push(extra.to_owned())).await?;
        let config = drifted.config.as_ref().ok_or("Docker omitted runtime config")?;
        assert_eq!(config.labels, original.labels);
        let expected = original.env.into_iter().flatten().collect::<BTreeSet<_>>();
        let env = |observed: &ContainerConfig| observed.env.iter().flatten().cloned().collect::<BTreeSet<_>>();
        assert_eq!(env(config), expected.iter().cloned().chain([extra.to_owned()]).collect());
        assert_eq!(native(&["exec", id(&drifted)?, "printenv", "EXTRA"]).await?, "manual");

        let plan = case.plan(desired.clone()).await?;
        recreates(&plan, &target, id(&drifted)?);
        case.execute(plan).await.map_err(|errors| format!("{errors:?}"))?;
        let restored = case.inspect("search").await?;
        assert_ne!(id(&restored)?, id(&drifted)?);
        assert_eq!(running(&restored), Some(true));
        assert_eq!(env(&restored.config.ok_or("Docker omitted the restored environment")?), expected);
        unchanged(&case.plan(desired).await?, &target);
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_foreign_container_keeps_its_name_and_network_attachment_when_a_plan_refuses_it() -> Result<(), Box<dyn Error>> {
    Box::pin(trial("drift-foreign-container", async |case| {
        let desired = declaration();
        let target = case.name("search");
        let bridge = case.bridge();
        case.apply(desired.clone()).await?;
        unchanged(&case.plan(desired.clone()).await?, &target);
        let cleanup = Cleanup::containers(&case.docker, vec![target.clone()]);
        let foreign = recreated(case, |body| drop(body.labels.take())).await?;
        let foreign = id(&foreign)?;
        let failure = case.plan(desired).await.err().ok_or("plan accepted a foreign container and its attachment")?.downcast::<DockerError>()?;
        let holders = match *failure {
            DockerError::Conflict(holders) => Ok(holders),
            other => Err(format!("expected both foreign owners, got {other:?}")),
        }?;
        let ids = native(&["ps", "--all", "--filter", &format!("id={foreign}"), "--format", "{{.ID}}"]).await?;
        let name = Conflict { name: target, owner: ConflictOwner::Container(Some(ids)) };
        let member = Conflict { name: bridge.clone(), owner: ConflictOwner::ForeignEndpoint(foreign.to_owned()) };
        assert_eq!(holders.len().get(), 2, "{holders:?}");
        assert!(holders.iter().any(|held| held == &name) && holders.iter().any(|held| held == &member), "{holders:?}");
        let held = case.inspect("search").await?;
        let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()).ok_or("Docker omitted the attachment")?;
        assert_eq!((id(&held)?, running(&held), networks.contains_key(&bridge)), (foreign, Some(true), true));
        Ok(cleanup.closed().await?)
    }))
    .await
}

#[tokio::test]
async fn docker_logs_include_the_workload_identity_and_the_declared_retention() -> Result<(), Box<dyn Error>> {
    trial("drift-logs", async |case| {
        let bridge = case.bridge();
        let project = bridge.strip_prefix("zirbana.").ok_or("missing project prefix")?;
        let workload = |name: &str| {
            json!({"id":format!("container:{name}"),"image":BASE,
                   "command":["sh","-c",format!("echo '{name}:375'; echo '{name}:376' >&2; exec sleep 3600")]})
        };
        let mut retained = workload("retained");
        retained.as_object_mut().ok_or("the workload is no object")?.insert("logs".to_owned(), json!({"maxSize":"7 MB","maxFiles":3}));
        let desired = json!([workload("default"), retained]);
        case.apply(desired).await?;
        for (name, size, files) in [("default", "50000000", "1"), ("retained", "7000000", "3")] {
            let target = case.name(name);
            let held = case.inspect(name).await?;
            let config = held.host_config.as_ref().and_then(|host| host.log_config.as_ref()).ok_or("Docker omitted logging options")?;
            let options = config.config.as_ref().ok_or("Docker omitted logging retention")?;
            let option = |key| options.get(key).map(String::as_str);
            assert_eq!((config.typ.as_deref(), option("max-size"), option("max-file")), (Some("json-file"), Some(size), Some(files)), "{target}");
            let lines_expected = [375, 376].map(|sequence| format!("{name}:{sequence}\n"));
            let printed = native_output(&["logs", "--details", id(&held)?]).await?;
            let expected = [format!("tag={target}"), format!("zirbana.name=container%3A{name}"), format!("zirbana.project={project}")];
            for (expected_line, message) in lines_expected.iter().zip([printed.stdout, printed.stderr]) {
                let text = str::from_utf8(&message)?;
                let (details, line) = text.split_once(' ').ok_or_else(|| format!("Docker omitted log details: {text:?}"))?;
                assert_eq!(details.split(',').collect::<BTreeSet<_>>(), expected.iter().map(String::as_str).collect(), "{target}");
                assert_eq!(line, expected_line);
            }
        }
        Ok(())
    })
    .await
}
