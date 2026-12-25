use core::assert_matches;
use std::collections::HashMap;

use bollard::models::HostConfig;
use bollard::query_parameters::EventsOptions;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use oci_spec::image::ConfigBuilder;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label, Project};
use zirbana_docker_tests::{Object, own};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Layout, PinnedImage};

use crate::{BOUND, ENDING, Outcome, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &[u8] = b"order 37";

async fn storing(engine: &Docker, project: &Project, path: &str) -> Outcome<ContainerSpec> {
    let label = format!("{}/{}", project.namespace, path.trim_matches('/'));
    own(None, &[Object::Image(&label)])?;
    let config = ConfigBuilder::default().cmd(["/none".to_owned()]).volumes([path.to_owned()]).labels(HashMap::from([(label.clone(), String::new())])).build()?;
    let platform = engine.daemon().await?.platform;
    let packed = Layout::pack([(Kind::Image(platform.clone(), Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?;
    let digest = engine.import_image(&packed, &platform).await?.id;
    engine.tag_image(digest.as_ref(), &format!("docker.io/{label}:first")).await?;
    let mut spec = echoing(project, "store");
    spec.body.entrypoint = None;
    Ok(ContainerSpec { image: PinnedImage { reference: digest.to_string(), digest, credential: None }, started: false, ..spec })
}

async fn volumes(engine: &Docker, id: &str) -> Outcome<Vec<String>> { Ok(engine.container(id).await?.and_then(|held| held.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn data_in_the_volume_of_an_image_outlives_each_new_version() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let first = storing(&engine, &project, "/data").await?;
    let id = engine.converge(&first).await.map_err(shown)?;
    let orders = Upload { path: "/data/orders".to_owned(), bytes: ORDERS.to_vec().into(), .. };
    engine.upload(&id, core::slice::from_ref(&orders)).await?;
    let stored = volumes(&engine, &id).await?;
    let mut second = first.clone();
    second.body.env = Some(vec!["REVISION=second".to_owned()]);
    let next = engine.converge(&second).await.map_err(shown)?;
    assert_eq!((volumes(&engine, &next).await?, engine.read_file(&next, "/data/orders", Limits { .. }).await?.as_deref()), (stored.clone(), Some(ORDERS)), "a version that stores at the same path");
    let refused = engine.converge(&ContainerSpec { uploads: vec![orders], ..first }).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::SharedUpload { path, .. }]) if path == "/data/orders");
    let moved = engine.converge(&storing(&engine, &project, "/moved").await?).await.map_err(shown)?;
    assert_eq!(engine.container(&second.name).await?.and_then(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(engine.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
        engine.remove_volume(volume).await?;
    }
    Ok(())
}

#[rstest]
#[case::mounted_volume(|volume: &str| json!({ "Mounts": [{ "Type": "volume", "Source": volume, "Target": "/data" }] }))]
#[case::bound_volume(|volume: &str| json!({ "Binds": [format!("{volume}:/data")] }))]
#[case::bound_folder(|_: &str| json!({ "Binds": ["/tmp:/data:rw"] }))]
#[tokio::test]
async fn a_container_starts_after_the_one_that_leaves_released_what_both_store_in(#[case] holding: fn(&str) -> Value) -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    own(None, &[Object::Named(&project.container_name("data"))])?;
    let filters = HashMap::from([("event".to_owned(), ["start", "die"].map(str::to_owned).into()), ("label".to_owned(), vec![format!("{}={project}", project.namespace.key(Label::Project))])]);
    let options = EventsOptions { since: Some(Timestamp::now().as_second().to_string()), filters: Some(filters), ..EventsOptions::default() };
    let seen = engine.api().events(Some(options)).try_filter_map(async |event| Ok(event.action.zip(event.actor.and_then(|actor| actor.attributes?.remove("name")))));
    let runs = async {
        for name in ["leaving", "arriving"] {
            let mut spec = ContainerSpec { identity: "store".to_owned(), ..echoing(&project, name) };
            (spec.body.entrypoint, spec.body.stop_timeout) = (Some(["sh", "-c", "trap '' TERM; sleep 600"].map(str::to_owned).into()), Some(3));
            spec.body.host_config = Some(serde_path_to_error::deserialize::<_, HostConfig>(holding(&project.container_name("data")))?);
            let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
            engine.apply_plan(&project, Plan::new(&project, &[spec], &[], &observed)?, BOUND).await.map_err(shown)?;
        }
        Outcome::Ok(())
    };
    let (seen, ran) = timeout(ENDING * 2, Box::pin(async { tokio::join!(seen.take(3).try_collect::<Vec<_>>(), runs) })).await?;
    ran?;
    let seen = seen?;
    let seen = seen.iter().map(|(action, name)| (action.as_str(), name.rsplit('.').next().unwrap_or_default())).collect::<Vec<_>>();
    assert_eq!(seen, [("start", "leaving"), ("die", "leaving"), ("start", "arriving")]);
    Ok(())
}
