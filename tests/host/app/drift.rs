use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use bollard::container::LogOutput;
use bollard::models::{ContainerConfig, ContainerCreateBody, ContainerInspectResponse, EndpointSettings, NetworkingConfig, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions, RemoveContainerOptions};
use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana_docker::{DockerError, Held, Holder};
use zirbana_docker::project::Label;
use zirbana_docker::rollout::Change;

use super::fixture::{BASE, Plan, Trial, id, native, native_output, running, trial};
use crate::support::cleanup::Cleanup;

fn declaration() -> Value { json!([{"id":"container:search","image":BASE,"command":["sleep","3600"]}]) }

fn unchanged(plan: &Plan, target: &str) {
    assert!(plan.images.is_empty(), "{plan:?}");
    assert!(matches!(plan.changes().collect::<Vec<_>>().as_slice(), [Change::Unchanged { name }] if name == target), "{plan:?}");
}

fn recreates(plan: &Plan, target: &str, predecessor: &str) {
    assert!(matches!(plan.changes().collect::<Vec<_>>().as_slice(), [Change::Recreate { wanted, id }] if id == predecessor && wanted.name == target), "{plan:?}");
}

async fn recreated(case: &Trial, change: impl FnOnce(&mut ContainerCreateBody)) -> Result<ContainerInspectResponse, Box<dyn Error>> {
    let name = case.name("search");
    let initial = case.inspect("search").await?;
    let predecessor = id(&initial)?.to_owned();
    let config = initial.config.ok_or("Docker omitted runtime config")?;
    let endpoints = initial.network_settings.and_then(|settings| settings.networks).ok_or("Docker omitted the network attachments")?;
    let endpoints_config = endpoints.into_iter().map(|(name, endpoint)| (name, EndpointSettings { aliases: endpoint.aliases, ..EndpointSettings::default() })).collect();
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
    case.docker.remove_container(&predecessor, Some(remove)).await?;
    let created = case.docker.create_container(Some(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }), body).await?;
    case.docker.start_container(&created.id, None).await?;
    let held = case.docker.inspect_container(&created.id, None).await?;
    assert_eq!((id(&held)?, running(&held)), (created.id.as_str(), Some(true)));
    assert_ne!(id(&held)?, predecessor);
    Ok(held)
}

#[tokio::test]
async fn an_operator_restart_policy_change_is_repaired_in_place() -> Result<(), Box<dyn Error>> {
    trial("drift-restart", async |case| {
        let desired = declaration();
        let target = case.name("search");
        case.apply(desired.clone()).await?;
        unchanged(&case.plan(desired.clone()).await?, &target);
        let before = case.inspect("search").await?;
        native(&["update", "--restart", "no", &target]).await?;
        let observed = case.inspect("search").await?;
        let policy = |held: bollard::models::ContainerInspectResponse| held.host_config.and_then(|host| host.restart_policy).and_then(|policy| policy.name);
        assert_eq!(policy(observed), Some(RestartPolicyNameEnum::NO));

        let plan = case.plan(desired.clone()).await?;
        assert!(plan.images.is_empty(), "{plan:?}");
        assert!(
            matches!(plan.changes().collect::<Vec<_>>().as_slice(), [Change::Update { name, id: target_id, body }]
                if name == &target && Some(target_id) == before.id.as_ref()
                    && body.restart_policy.as_ref().and_then(|policy| policy.name) == Some(RestartPolicyNameEnum::UNLESS_STOPPED)),
            "{plan:?}"
        );
        plan.apply(&case.docker).await.map_err(|errors| format!("{errors:?}"))?;
        let restored = case.inspect("search").await?;
        assert_eq!((id(&restored)?, running(&restored)), (id(&before)?, Some(true)));
        assert_eq!(policy(restored), Some(RestartPolicyNameEnum::UNLESS_STOPPED));
        unchanged(&case.plan(desired).await?, &target);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_manually_added_memory_limit_is_removed_by_replacement() -> Result<(), Box<dyn Error>> {
    trial("drift-memory", async |case| {
        let desired = declaration();
        let target = case.name("search");
        case.apply(desired.clone()).await?;
        unchanged(&case.plan(desired.clone()).await?, &target);
        let before = case.inspect("search").await?;
        native(&["update", "--memory", "64m", "--memory-swap", "64m", &target]).await?;
        let memory = |held: bollard::models::ContainerInspectResponse| held.host_config.and_then(|host| host.memory).unwrap_or_default();
        assert_eq!(memory(case.inspect("search").await?), 64 * 1024 * 1024);

        let plan = case.plan(desired.clone()).await?;
        recreates(&plan, &target, id(&before)?);
        plan.apply(&case.docker).await.map_err(|errors| format!("{errors:?}"))?;
        let restored = case.inspect("search").await?;
        assert_ne!(id(&restored)?, id(&before)?);
        assert_eq!(running(&restored), Some(true));
        assert_eq!(memory(restored), 0);
        assert_eq!(case.containers().await?, BTreeSet::from([target.clone()]), "the replaced container leaves no duplicate");
        unchanged(&case.plan(desired).await?, &target);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_manually_recreated_owned_container_requires_its_configuration_receipt() -> Result<(), Box<dyn Error>> {
    trial("drift-missing-receipt", async |case| {
        let desired = declaration();
        let target = case.name("search");
        case.apply(desired.clone()).await?;
        let intact = recreated(case, |_| {}).await?;
        unchanged(&case.plan(desired.clone()).await?, &target);
        let receipt = Label::ConfigHash.to_string();
        let drifted = recreated(case, |body| {
            drop(body.labels.as_mut().and_then(|labels| labels.remove(&receipt)));
        })
        .await?;
        let mut expected = intact.config.and_then(|config| config.labels).ok_or("Docker omitted the control's labels")?;
        assert!(expected.remove(&receipt).is_some(), "the unchanged native clone carries the receipt");
        assert_eq!(drifted.config.as_ref().and_then(|config| config.labels.as_ref()), Some(&expected));
        let plan = case.plan(desired.clone()).await?;
        recreates(&plan, &target, id(&drifted)?);
        plan.apply(&case.docker).await.map_err(|errors| format!("{errors:?}"))?;
        let restored = case.inspect("search").await?;
        assert_ne!(id(&restored)?, id(&drifted)?);
        assert_eq!(running(&restored), Some(true));
        assert!(restored.config.and_then(|config| config.labels).is_some_and(|labels| labels.contains_key(&receipt)));
        unchanged(&case.plan(desired).await?, &target);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn copied_receipts_cannot_hide_an_extra_runtime_variable() -> Result<(), Box<dyn Error>> {
    trial("drift-env", async |case| {
        let desired = declaration();
        let target = case.name("search");
        case.apply(desired.clone()).await?;
        let original = case.inspect("search").await?.config.ok_or("Docker omitted runtime config")?;
        let extra = "EXTRA=manual";
        let drifted = recreated(case, |body| body.env.get_or_insert_default().push(extra.to_owned())).await?;
        let config = drifted.config.as_ref().ok_or("Docker omitted runtime config")?;
        assert_eq!(config.labels, original.labels);
        let expected = original.env.into_iter().flatten().collect::<BTreeSet<_>>();
        let env = |config: &ContainerConfig| config.env.iter().flatten().cloned().collect::<BTreeSet<_>>();
        assert_eq!(env(config), expected.iter().cloned().chain([extra.to_owned()]).collect());
        assert_eq!(native(&["exec", id(&drifted)?, "printenv", "EXTRA"]).await?, "manual");

        let plan = case.plan(desired.clone()).await?;
        recreates(&plan, &target, id(&drifted)?);
        plan.apply(&case.docker).await.map_err(|errors| format!("{errors:?}"))?;
        let restored = case.inspect("search").await?;
        assert_ne!(id(&restored)?, id(&drifted)?);
        assert_eq!(running(&restored), Some(true));
        assert_eq!(env(&restored.config.ok_or("Docker omitted the restored environment")?), expected);
        unchanged(&case.plan(desired).await?, &target);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_foreign_container_keeps_its_name_and_network_attachment_when_a_plan_refuses_it() -> Result<(), Box<dyn Error>> {
    trial("drift-foreign-container", async |case| {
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
            DockerError::Held(holders) => Ok(holders),
            other => Err(format!("expected both foreign owners, got {other:?}")),
        }?;
        let ids = native(&["ps", "--all", "--filter", &format!("id={foreign}"), "--format", "{{.ID}}"]).await?;
        let name = Held { name: target, holder: Holder::Container(Some(ids)) };
        let member = Held { name: bridge.clone(), holder: Holder::Endpoint(foreign.to_owned()) };
        assert_eq!(holders.len().get(), 2, "{holders:?}");
        assert!(holders.iter().any(|held| held == &name) && holders.iter().any(|held| held == &member), "{holders:?}");
        let held = case.inspect("search").await?;
        let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()).ok_or("Docker omitted the attachment")?;
        assert_eq!((id(&held)?, running(&held), networks.contains_key(&bridge)), (foreign, Some(true), true));
        Ok(cleanup.closed().await?)
    })
    .await
}

#[tokio::test]
async fn a_foreign_bridge_is_named_and_left_untouched_when_a_plan_refuses_it() -> Result<(), Box<dyn Error>> {
    trial("drift-foreign-bridge", async |case| {
        let bridge = case.bridge();
        let cleanup = Cleanup::named(&case.docker, Vec::new(), vec![bridge.clone()], Vec::new(), Vec::new());
        let full = native(&["network", "create", &bridge]).await?;
        let printed = native(&["network", "ls", "--filter", &format!("id={full}"), "--format", "{{.ID}}"]).await?;
        let failure = case.plan(declaration()).await.err().ok_or("plan accepted a foreign bridge")?.downcast::<DockerError>()?;
        let holders = match *failure {
            DockerError::Held(holders) => Ok(holders),
            other => Err(format!("expected the foreign bridge owner, got {other:?}")),
        }?;
        assert_eq!(holders.split_first(), (&Held { name: bridge.clone(), holder: Holder::Network(Some(printed)) }, &[][..]));
        assert_eq!(native(&["network", "inspect", "--format", "{{.Id}}", &bridge]).await?, full);
        assert!(case.containers().await?.is_empty());
        Ok(cleanup.closed().await?)
    })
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
        retained["logs"] = json!({"maxSize":"7 MB","maxFiles":3});
        let desired = json!([workload("default"), retained]);
        case.apply(desired.clone()).await?;
        for (name, size, files) in [("default", "50000000", "1"), ("retained", "7000000", "3")] {
            let target = case.name(name);
            let held = case.inspect(name).await?;
            let config = held.host_config.as_ref().and_then(|host| host.log_config.as_ref()).ok_or("Docker omitted logging options")?;
            let options = config.config.as_ref().ok_or("Docker omitted logging retention")?;
            let option = |key| options.get(key).map(String::as_str);
            assert_eq!((config.typ.as_deref(), option("max-size"), option("max-file")), (Some("json-file"), Some(size), Some(files)), "{target}");
            let options = LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() };
            let logs = timeout(Duration::from_secs(10), case.docker.logs(id(&held)?, Some(options)).take(2).try_collect::<Vec<_>>()).await??;
            let lines = logs
                .iter()
                .map(|log| match log {
                    LogOutput::StdOut { message } => Ok((375, message.as_ref())),
                    LogOutput::StdErr { message } => Ok((376, message.as_ref())),
                    other => Err(format!("unexpected log stream: {other:?}")),
                })
                .collect::<Result<BTreeSet<_>, _>>()?;
            let lines_expected = [375, 376].map(|sequence| (sequence, format!("{name}:{sequence}\n")));
            assert_eq!(lines, lines_expected.iter().map(|(sequence, line)| (*sequence, line.as_bytes())).collect(), "{target}");

            let printed = native_output(&["logs", "--details", id(&held)?]).await?;
            let expected = [format!("tag={target}"), format!("zirbana.name=container%3A{name}"), format!("zirbana.project={project}")];
            for ((_, expected_line), message) in lines_expected.iter().zip([printed.stdout, printed.stderr]) {
                let text = str::from_utf8(&message)?;
                let (details, line) = text.split_once(' ').ok_or_else(|| format!("Docker omitted log details: {text:?}"))?;
                assert_eq!(details.split(',').collect::<BTreeSet<_>>(), expected.iter().map(String::as_str).collect(), "{target}");
                assert_eq!(line, expected_line);
            }
        }
        let plan = case.plan(desired).await?;
        let keeping = plan
            .changes()
            .map(|change| match change {
                Change::Unchanged { name } => Ok(name.clone()),
                change => Err(format!("logged workload would change: {change:?}")),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(keeping, BTreeSet::from(["default", "retained"].map(|name| case.name(name))));
        Ok(())
    })
    .await
}
