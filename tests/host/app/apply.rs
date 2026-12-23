use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use bollard::errors::Error::DockerResponseServerError;
use bollard::models::{ContainerInspectResponse, RestartPolicyNameEnum};
use serde_json::json;
use zirbana_deployment::DriverError;
use zirbana_docker::{DockerError, Unready};
use zirbana_docker::rollout::Change;
use zirbana_build::acquisition::{Image, ImageSource, acquire};
use zirbana_build::ImageError;

use super::fixture::{BASE, id, native, running, trial};
use crate::support::removed;

#[tokio::test]
async fn apply_changes_only_declared_containers_and_converges_to_an_empty_project() -> Result<(), Box<dyn Error>> {
    trial("apply", async |case| {
        let search = |revision| {
            json!({
                "id":"container:search", "image":BASE,
                "command":["sh","-c","printf '%s' \"$REVISION\" >/tmp/loaded; exec sleep 3600"],
                "env":{"REVISION":revision}, "keep":{"ready":{"exec":["test","-s","/tmp/loaded"],"within":"20s"}}
            })
        };
        let cache = |restart| {
            json!({
                "id":"container:cache", "image":BASE, "command":["sleep","3600"], "keep":{"start":"manual","restart":restart}
            })
        };
        let first = json!([
            search("amber"), cache("always"),
            {"id":"container:old","image":BASE,"command":["sleep","3600"]},
            {"id":"container:temp","image":BASE,"command":["sleep","3600"],"lifetime":"ephemeral","keep":{"restart":"never"}}
        ]);
        let next = json!([search("indigo"), cache("never")]);
        case.apply(first).await?;
        let (search, cache, old, temp) = tokio::try_join!(case.inspect("search"), case.inspect("cache"), case.inspect("old"), case.inspect("temp"))?;
        let policy = |held: &ContainerInspectResponse| held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()).and_then(|policy| policy.name);
        assert_eq!([&search, &cache, &old, &temp].map(running), [Some(true), Some(false), Some(true), Some(false)]);
        assert_eq!(policy(&cache), Some(RestartPolicyNameEnum::UNLESS_STOPPED));
        assert_eq!(temp.host_config.as_ref().and_then(|host| host.auto_remove), Some(true));
        assert_eq!(native(&["exec", id(&search)?, "cat", "/tmp/loaded"]).await?, "amber");
        case.docker.start_container(id(&temp)?, None).await?;

        case.apply(next.clone()).await?;
        let (replacement, updated) = tokio::try_join!(case.inspect("search"), case.inspect("cache"))?;
        assert_eq!((id(&updated)?, running(&updated), policy(&updated)), (id(&cache)?, Some(false), Some(RestartPolicyNameEnum::NO)));
        assert_ne!(id(&replacement)?, id(&search)?);
        assert_eq!(native(&["exec", id(&replacement)?, "cat", "/tmp/loaded"]).await?, "indigo");
        removed(&case.docker, [&search, &old, &temp].into_iter().map(|held| id(held).map(str::to_owned)).collect::<Result<_, _>>()?).await?;
        let (search_name, cache_name) = (case.name("search"), case.name("cache"));
        assert_eq!(case.containers().await?, BTreeSet::from([search_name.clone(), cache_name.clone()]));

        let plan = case.plan(next).await?;
        assert!(plan.images.is_empty(), "{plan:?}");
        let changes = plan.changes().collect::<Vec<_>>();
        assert_eq!(changes.len(), 2, "{plan:?}");
        assert!(changes.iter().any(|change| matches!(change, Change::Probe { name, id: target, .. } if name == &search_name && replacement.id.as_ref() == Some(target))), "{plan:?}");
        assert!(changes.iter().any(|change| matches!(change, Change::Unchanged { name } if name == &cache_name)), "{plan:?}");
        plan.apply(&case.docker).await.map_err(|errors| format!("{errors:?}"))?;
        let (serving, stopped) = tokio::try_join!(case.inspect("search"), case.inspect("cache"))?;
        assert_eq!((id(&serving)?, id(&stopped)?), (id(&replacement)?, id(&cache)?));

        case.apply(json!([])).await?;
        let plan = case.plan(json!([])).await?;
        assert!(plan.images.is_empty() && plan.changes().next().is_none() && case.containers().await?.is_empty(), "{plan:?}");
        let bridge = case.docker.inspect_network(&case.bridge(), None).await;
        assert!(matches!(bridge, Err(DockerResponseServerError { status_code: 404, .. })), "the retired project's bridge: {bridge:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_readiness_gate_stops_new_work_preserves_the_predecessor_and_allows_a_sibling() -> Result<(), Box<dyn Error>> {
    trial("apply-unready", async |case| {
        let original = json!({"id":"container:serving","image":BASE,"command":["sh","-c","printf amber >/tmp/revision; exec sleep 3600"]});
        let sibling = json!({"id":"container:sibling","image":BASE,"command":["sleep","3600"]});
        case.apply(json!([original])).await?;
        let predecessor = case.inspect("serving").await?;
        let gate = |reason, status| json!({"ready":{"exec":["sh","-c",format!("echo {reason} >&2; exit {status}")],"within":"3s"},"stop":{"within":"1s"}});
        let plan = case
            .plan(json!([
                {"id":"container:serving","image":BASE,"command":["sleep","3600"],"keep":gate("candidate-unavailable", 37)},
                {"id":"container:new","image":BASE,"command":["sleep","3600"],"keep":gate("initialization-pending", 42)},
                sibling
            ]))
            .await?;
        let failures = plan.apply(&case.docker).await.err().ok_or("apply succeeded despite both failing workload probes")?;
        assert_eq!(failures.len().get(), 2, "{failures:?}");
        let refused = failures
            .iter()
            .map(|failure| match failure {
                DriverError::Docker(DockerError::Unready { name, reason: Unready::Failed { status, said: Some(output), .. } }) => Ok((name.clone(), (*status, output.as_str()))),
                failure => Err(format!("expected the workload's readiness failure, got {failure:?}")),
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        assert_eq!(refused, BTreeMap::from([(case.name("serving"), (37, "candidate-unavailable")), (case.name("new"), (42, "initialization-pending"))]));
        let (serving, new, available) = tokio::try_join!(case.inspect("serving"), case.inspect("new"), case.inspect("sibling"))?;
        assert_eq!((id(&serving)?, [&serving, &new, &available].map(running)), (id(&predecessor)?, [Some(true), Some(false), Some(true)]));
        assert_eq!(native(&["exec", id(&serving)?, "cat", "/tmp/revision"]).await?, "amber");
        assert_eq!(case.containers().await?, BTreeSet::from(["serving", "new", "sibling"].map(|name| case.name(name))), "the rejected candidate leaves no staging container");

        case.apply(json!([
            original,
            {"id":"container:new","image":BASE,"command":["sleep","3600"],"keep":{"ready":{"exec":["true"]},"stop":{"within":"1s"}}},
            sibling
        ]))
        .await?;
        let (serving, recovered, independent) = tokio::try_join!(case.inspect("serving"), case.inspect("new"), case.inspect("sibling"))?;
        assert_eq!([&serving, &recovered, &independent].map(running), [Some(true); 3]);
        assert_eq!((id(&serving)?, id(&independent)?), (id(&predecessor)?, id(&available)?));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn acquisition_rejects_a_pulled_image_that_lacks_the_planned_digest() -> Result<(), Box<dyn Error>> {
    let docker = crate::support::endpoint::local_docker().await?;
    let digest = format!("sha256:{}", "0".repeat(64)).parse()?;
    let image = Image { name: BASE.to_owned(), digest, source: ImageSource { reference: BASE.to_owned(), signer: None } };
    let errors = acquire(&docker, &image).await.err().ok_or("Docker reported the synthetic digest as acquired")?;
    assert!(matches!(errors.split_first(), (ImageError::Moved { image: reference, digest }, []) if reference == BASE && digest == &image.digest), "{errors:?}");
    let held = docker.inspect_image(BASE, None::<bollard::query_parameters::InspectImageOptions>).await?;
    assert!(held.id.is_some_and(|id| id != image.digest.as_ref()), "Docker retains the pulled image under its actual identity");
    Ok(())
}

#[tokio::test]
async fn an_untagged_repository_uses_the_image_docker_pulls_as_latest() -> Result<(), Box<dyn Error>> {
    trial("apply-untagged", async |case| {
        let repository = "public.ecr.aws/docker/library/hello-world";
        case.apply(json!([{"id":"container:greeting","image":repository,"keep":{"start":"manual","restart":"never"}}])).await?;
        let container = case.inspect("greeting").await?;
        let explicit = format!("{repository}:latest");
        native(&["image", "pull", &explicit]).await?;
        let expected = native(&["image", "inspect", "--format", "{{.Id}}", &explicit]).await?.parse::<oci_spec::image::Digest>()?;
        assert_eq!(container.image.as_deref(), Some(expected.as_ref()), "the created container uses Docker's latest image config digest");
        assert_eq!(running(&container), Some(false));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_stale_plan_recreates_an_auto_removed_container_and_leaves_its_deleted_sibling_gone() -> Result<(), Box<dyn Error>> {
    trial("apply-gone", async |case| {
        let row = |name, revision| {
            json!({
                "id":format!("container:{name}"), "image":BASE, "command":["true"], "env":{"REVISION":revision}, "lifetime":"ephemeral"
            })
        };
        case.apply(json!([row("changed", "amber"), row("dropped", "violet")])).await?;
        let declaration = json!([row("changed", "indigo")]);
        let plan = case.plan(declaration.clone()).await?;
        let (changed, dropped) = tokio::try_join!(case.inspect("changed"), case.inspect("dropped"))?;
        let (changed_id, dropped_id) = (id(&changed)?, id(&dropped)?);
        assert!(plan.changes().any(|change| matches!(change, Change::Recreate { id, .. } if id == changed_id)), "{plan:?}");
        assert!(plan.changes().any(|change| matches!(change, Change::Remove { id, .. } if id == dropped_id)), "{plan:?}");
        case.docker.start_container(changed_id, None).await?;
        case.docker.start_container(dropped_id, None).await?;
        removed(&case.docker, vec![changed_id.to_owned(), dropped_id.to_owned()]).await?;

        plan.apply(&case.docker).await.map_err(|errors| format!("apply with both predecessors removed: {errors:?}"))?;
        let held = case.inspect("changed").await?;
        assert_ne!(id(&held)?, changed_id);
        assert_eq!(running(&held), Some(false));
        assert_eq!(held.host_config.as_ref().and_then(|config| config.auto_remove), Some(true));
        assert!(held.config.and_then(|config| config.env).is_some_and(|env| env.iter().any(|value| value == "REVISION=indigo")));
        assert_eq!(case.containers().await?, BTreeSet::from([case.name("changed")]), "the removed sibling remains absent");
        let retry = case.plan(declaration).await?;
        assert!(matches!(retry.changes().collect::<Vec<_>>().as_slice(), [Change::Unchanged { name }] if name == &case.name("changed")), "{retry:?}");
        Ok(())
    })
    .await
}
