use core::error::Error;
use std::collections::BTreeSet;

use serde_json::json;
use zirbana_docker::DockerError;
use zirbana_docker::projects::plan::Change;
use zirbana_registry::PinnedImage;

use super::fixture::{BASE, changes, id, running, trial};
use crate::support::removed;

#[tokio::test]
async fn acquisition_rejects_a_pulled_image_that_lacks_the_planned_digest() -> Result<(), Box<dyn Error>> {
    let docker = crate::support::endpoint::local_docker().await?;
    let image = PinnedImage { digest: format!("sha256:{}", "0".repeat(64)).parse()?, ..PinnedImage::parse(BASE)? };
    let refused = docker.acquire(&image, None).await;
    assert!(matches!(&refused, Err(DockerError::ImageChanged { image: reference, digest }) if reference == BASE && digest == &image.digest), "{refused:?}");
    let held = docker.api().inspect_image(BASE, None::<bollard::query_parameters::InspectImageOptions>).await?;
    assert!(held.id.is_some_and(|id| id != image.digest.as_ref()), "Docker retains the pulled image under its actual identity");
    Ok(())
}

#[tokio::test]
async fn a_stale_plan_recreates_an_auto_removed_container_and_leaves_its_deleted_sibling_gone() -> Result<(), Box<dyn Error>> {
    Box::pin(trial("apply-gone", async |case| {
        let row = |name, revision| {
            json!({
                "id":format!("container:{name}"), "image":BASE, "command":["true"], "env":{"REVISION":revision}, "lifetime":"ephemeral"
            })
        };
        case.apply(json!([row("changed", "amber"), row("dropped", "violet")])).await?;
        let declaration = json!([row("changed", "indigo")]);
        let plan = case.plan(declaration.clone()).await?;
        let (changed, dropped) = tokio::join!(case.inspect("changed"), case.inspect("dropped"));
        let (changed, dropped) = (changed?, dropped?);
        let (changed_id, dropped_id) = (id(&changed)?, id(&dropped)?);
        assert!(changes(&plan).into_iter().any(|change| matches!(change, Change::Install(members) if members.first().predecessor.as_deref() == Some(changed_id))), "{plan:?}");
        assert!(changes(&plan).into_iter().any(|change| matches!(change, Change::Remove { id, .. } if id == dropped_id)), "{plan:?}");
        case.docker.api().start_container(changed_id, None).await?;
        case.docker.api().start_container(dropped_id, None).await?;
        removed(&case.docker, vec![changed_id.to_owned(), dropped_id.to_owned()]).await?;

        case.execute(plan).await.map_err(|errors| format!("apply with both predecessors removed: {errors:?}"))?;
        let held = case.inspect("changed").await?;
        assert_ne!(id(&held)?, changed_id);
        assert_eq!(running(&held), Some(false));
        assert_eq!(held.host_config.as_ref().and_then(|config| config.auto_remove), Some(true));
        assert!(held.config.and_then(|config| config.env).is_some_and(|env| env.iter().any(|value| value == "REVISION=indigo")));
        assert_eq!(case.containers().await?, BTreeSet::from([case.name("changed")]), "the removed sibling remains absent");
        let retry = case.plan(declaration).await?;
        assert!(matches!(changes(&retry).as_slice(), [Change::Keep { spec, update: None, run: None, .. }] if spec.name == case.name("changed")), "{retry:?}");
        Ok(())
    }))
    .await
}
