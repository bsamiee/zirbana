use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;

use serde_json::json;
use zirbana_docker::DockerError;
use zirbana_docker::containers::{id_of, is_running};
use zirbana_docker::projects::plan::Change;
use zirbana_registry::PinnedImage;

use super::fixture::{changes, trial};
use crate::support::BUSYBOX;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn acquisition_rejects_a_pulled_image_that_lacks_the_planned_digest() -> Result<(), Box<dyn Error>> {
    let docker = crate::support::endpoint::local_docker().await?;
    let image = PinnedImage { digest: format!("sha256:{}", "0".repeat(64)).parse()?, ..PinnedImage::parse(BUSYBOX)? };
    let refused = docker.acquire(&image, None).await;
    assert_matches!(&refused, Err(DockerError::ImageChanged { image: reference, digest }) if reference == BUSYBOX && digest == &image.digest);
    let held = docker.image(BUSYBOX, None).await?.ok_or("the pulled image was lost")?;
    assert_ne!(held.id, image.digest);
    Ok(())
}

#[tokio::test]
async fn a_stale_plan_recreates_a_container_that_is_gone_and_leaves_its_deleted_sibling_gone() -> Result<(), Box<dyn Error>> {
    Box::pin(trial("apply-gone", async |case| {
        let row = |name, revision| {
            json!({
                "id":format!("container:{name}"), "image":BUSYBOX, "command":["httpd","-f"], "env":{"REVISION":revision}
            })
        };
        case.apply(json!([row("changed", "amber"), row("dropped", "violet")])).await?;
        let declaration = json!([row("changed", "indigo")]);
        let plan = case.plan(declaration.clone()).await?;
        let (changed, dropped) = tokio::join!(case.inspect("changed"), case.inspect("dropped"));
        let (changed, dropped) = (changed?, dropped?);
        let (changed_id, dropped_id) = (id_of(&changed)?, id_of(&dropped)?);
        assert!(changes(&plan).into_iter().any(|change| matches!(change, Change::Install(members) if members.first().predecessor.as_deref() == Some(changed_id))), "{plan:?}");
        assert!(changes(&plan).into_iter().any(|change| matches!(change, Change::Remove { id, .. } if id == dropped_id)), "{plan:?}");
        case.docker.remove(changed_id).await?;
        case.docker.remove(dropped_id).await?;

        case.execute(plan).await.map_err(|errors| format!("apply with both predecessors removed: {errors:?}"))?;
        let held = case.inspect("changed").await?;
        assert_ne!(id_of(&held)?, changed_id);
        assert!(is_running(&held), "{held:?}");
        assert_eq!(case.containers().await?, BTreeSet::from([case.name("changed")]), "the removed sibling remains absent");
        let retry = case.plan(declaration).await?;
        assert_matches!(changes(&retry).as_slice(), [Change::Keep { spec, update: None, run: None, .. }] if spec.name == case.name("changed"));
        Ok(())
    }))
    .await
}
