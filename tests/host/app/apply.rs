use core::error::Error;
use std::collections::BTreeSet;

use bollard::errors::Error::DockerResponseServerError;
use bollard::models::RestartPolicyNameEnum;
use serde_json::json;
use zirbana_deployment::error::DriverError;
use zirbana_docker::error::{DockerError, Unready};
use zirbana_docker::rollout::Change;
use zirbana_image::acquisition::{Image, ImageSource, acquire};
use zirbana_image::error::ImageError;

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
        assert_eq!([&search, &cache, &old, &temp].map(running), [Some(true), Some(false), Some(true), Some(false)]);
        assert_eq!(temp.host_config.as_ref().and_then(|host| host.auto_remove), Some(true));
        assert_eq!(native(&["exec", id(&search)?, "cat", "/tmp/loaded"]).await?, "amber");
        case.docker.start_container(id(&temp)?, None).await?;

        case.apply(next.clone()).await?;
        let (replacement, updated) = tokio::try_join!(case.inspect("search"), case.inspect("cache"))?;
        let policy = updated.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()).and_then(|policy| policy.name);
        assert_eq!((id(&updated)?, running(&updated), policy), (id(&cache)?, Some(false), Some(RestartPolicyNameEnum::NO)));
        assert_ne!(id(&replacement)?, id(&search)?);
        assert_eq!(native(&["exec", id(&replacement)?, "cat", "/tmp/loaded"]).await?, "indigo");
        for gone in [&search, &old, &temp] {
            let gone = id(gone)?;
            let observed = case.docker.inspect_container(gone, None).await;
            assert!(matches!(observed, Err(DockerResponseServerError { status_code: 404, .. })), "{gone}: {observed:?}");
        }

        let plan = case.plan(next).await?;
        assert!(plan.images.is_empty(), "{plan:?}");
        let changes = plan.changes().collect::<Vec<_>>();
        let search_name = case.name("search");
        let cache_name = case.name("cache");
        assert_eq!(changes.len(), 2, "{plan:?}");
        assert!(changes.iter().any(|change| matches!(change, Change::Probe { name, id: target, .. } if name == &search_name && replacement.id.as_ref() == Some(target))), "{plan:?}");
        assert!(changes.iter().any(|change| matches!(change, Change::Unchanged { name } if name == &cache_name)), "{plan:?}");

        case.apply(json!([])).await?;
        let plan = case.plan(json!([])).await?;
        assert!(plan.images.is_empty() && plan.changes().next().is_none() && case.containers().await?.is_empty(), "{plan:?}");
        assert!(case.observe().await?.networks.iter().all(|network| network.name.as_deref() != Some(case.bridge().as_str())), "the retired project's bridge is still present");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_readiness_gate_stops_new_work_preserves_the_predecessor_and_allows_a_sibling() -> Result<(), Box<dyn Error>> {
    trial("apply-unready", async |case| {
        case.apply(json!([{"id":"container:serving","image":BASE,"command":["sh","-c","printf amber >/tmp/revision; exec sleep 3600"]}])).await?;
        let predecessor = case.inspect("serving").await?;
        let gate = json!({"ready":{"exec":["sh","-c","echo not-serving >&2; exit 37"],"within":"3s"},"stop":{"within":"1s"}});
        let plan = case
            .plan(json!([
                {"id":"container:serving","image":BASE,"command":["sleep","3600"],"keep":gate},
                {"id":"container:new","image":BASE,"command":["sleep","3600"],"keep":gate},
                {"id":"container:sibling","image":BASE,"command":["sleep","3600"]}
            ]))
            .await?;
        let failures = plan.apply(&case.docker).await.err().ok_or("apply succeeded even though both readiness commands exit 37")?;
        assert_eq!(failures.len().get(), 2, "{failures:?}");
        let refused = failures
            .iter()
            .map(|failure| match failure {
                DriverError::Docker(DockerError::Unready { name, reason: Unready::Failed { status: 37, said: Some(output), .. } }) if output.contains("not-serving") => Ok(name.clone()),
                failure => Err(format!("expected the workload's readiness failure, got {failure:?}")),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(refused, BTreeSet::from(["serving", "new"].map(|name| case.name(name))), "readiness names both affected workloads");
        let (serving, new, sibling) = tokio::try_join!(case.inspect("serving"), case.inspect("new"), case.inspect("sibling"))?;
        assert_eq!((id(&serving)?, [&serving, &new, &sibling].map(running)), (id(&predecessor)?, [Some(true), Some(false), Some(true)]));
        assert_eq!(native(&["exec", id(&serving)?, "cat", "/tmp/revision"]).await?, "amber");
        assert_eq!(case.containers().await?, BTreeSet::from(["serving", "new", "sibling"].map(|name| case.name(name))), "the rejected candidate leaves no staging container");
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
    Ok(())
}

#[tokio::test]
async fn an_untagged_repository_uses_the_image_docker_pulls_as_latest() -> Result<(), Box<dyn Error>> {
    trial("apply-untagged", async |case| {
        let repository = "hello-world";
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
        assert!(held.config.and_then(|config| config.env).is_some_and(|env| env.iter().any(|value| value == "REVISION=indigo")));
        assert_eq!(case.containers().await?, BTreeSet::from([case.name("changed")]), "the removed sibling remains absent");
        let retry = case.plan(declaration).await?;
        assert!(matches!(retry.changes().collect::<Vec<_>>().as_slice(), [Change::Unchanged { name }] if name == &case.name("changed")), "{retry:?}");
        Ok(())
    })
    .await
}
