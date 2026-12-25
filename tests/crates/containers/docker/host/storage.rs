use core::assert_matches;

use futures::{StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::expiry::Lifetime;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError};

use crate::{BOUND, ENDING, ORDERS, Outcome, STORED, changes, echoing, engine, imported, orders, project, refusal, shown, stated};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn volumes(engine: &Docker, id: &str) -> Outcome<Vec<String>> { Ok(engine.container(id).await?.and_then(|held| held.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn data_in_the_volume_of_an_image_outlives_each_new_version() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let storing = async |version: &str, path| Outcome::Ok(imported(&engine, &format!("{}/{version}", project.namespace), &[path]).await?.1.reference());
    let first = ContainerSpec { image: storing("first", "/data").await?, started: false, ..echoing(&project, "store") };
    let id = engine.converge(&first).await.map_err(shown)?;
    engine.upload(&id, &[orders()]).await?;
    let stored = volumes(&engine, &id).await?;
    let renamed = ContainerSpec { name: project.container_name("renamed"), replaces: Some(first.name.clone()), ..first.clone() };
    let next = engine.converge(&renamed).await.map_err(shown)?;
    assert_eq!(
        (volumes(&engine, &next).await?, engine.read_file(&project.namespace, &next, STORED, Limits { .. }).await?.as_deref()),
        (stored.clone(), Some(ORDERS)),
        "a version that stores at the same path"
    );
    assert_eq!(engine.container(&first.name).await?, None, "a version under another name takes over");
    let refused = refusal(engine.converge(&ContainerSpec { uploads: vec![orders()], ..renamed.clone() }).await)?;
    assert_matches!(refused, DockerError::Occupied { path, .. } if path == STORED);
    let moved = engine.converge(&ContainerSpec { image: storing("second", "/moved").await?, ..renamed.clone() }).await.map_err(shown)?;
    assert_eq!(engine.container(&renamed.name).await?.and_then(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(engine.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
        engine.remove_volume(volume).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_container_starts_after_the_one_that_leaves_released_what_both_store_in() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let volume = project.container_name("data");
    let mounted = json!({ "Mounts": [{ "Type": "volume", "Source": volume, "Target": "/data" }] });
    let versions = [
        ("first", mounted.clone()),
        ("mounts-the-volume", mounted),
        ("binds-the-volume", json!({ "Binds": [format!("{volume}:/data"), "/tmp:/folder"] })),
        ("binds-the-folder", json!({ "Binds": ["/tmp:/data:rw"] })),
    ];
    let names = versions.each_ref().map(|(name, _)| project.container_name(name));
    let expected = names.iter().flat_map(|name| [("start".to_owned(), name.clone()), ("die".to_owned(), name.clone())]).take(names.len() * 2 - 1).collect::<Vec<_>>();
    let seen = changes(&engine, &project, &["start", "die"]).take(expected.len()).try_collect::<Vec<_>>();
    let runs = async {
        for (name, storage) in versions {
            let body = json!({ "Entrypoint": ["sh", "-c", "trap '' TERM; sleep 600"], "StopTimeout": 3, "HostConfig": storage });
            let spec = stated(ContainerSpec { identity: "store".to_owned(), ..echoing(&project, name) }, &body)?;
            let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
            engine.apply_plan(&project, Plan::new(&project, &[spec], &[], &observed)?, BOUND).await.map_err(shown)?;
        }
        Outcome::Ok(())
    };
    let (seen, ran) = timeout(ENDING * 2, Box::pin(async { tokio::join!(seen, runs) })).await?;
    ran?;
    assert_eq!(seen?, expected);
    Ok(())
}

#[tokio::test]
async fn a_removed_container_leaves_its_volume_for_the_one_that_states_it_and_one_that_ends_takes_it() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let image = imported(&engine, &format!("{}/stores", project.namespace), &["/data/"]).await?.1.reference();
    let [dropped, named, ended, single] = ["dropped", "named", "ended", "single"].map(|name| ContainerSpec { image: image.clone(), started: false, ..echoing(&project, name) });
    let labels = Lifetime::new(SignedDuration::from_hours(1), false)?.labels(&project.namespace, Timestamp::now());
    let ended = stated(ended, &json!({ "Labels": labels }))?;
    let stored = async |id: String| Outcome::Ok((volumes(&engine, &id).await?.pop().ok_or("the container stores in no volume")?, id));
    let [dropped_first, named_first] = [stored(engine.converge(&dropped).await.map_err(shown)?).await?, stored(engine.converge(&named).await.map_err(shown)?).await?];
    let [ended_first, single_first] = [stored(engine.converge(&ended).await.map_err(shown)?).await?, stored(engine.create(&single).await?).await?];
    engine.stop_and_remove(&ended_first.1).await?;
    engine.stop_and_remove(&single_first.1).await?;
    engine.remove_owned(&project, &named_first.1).await?;
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    engine.apply_plan(&project, Plan::new(&project, &[], &[], &observed)?, BOUND).await.map_err(shown)?;
    let all = [&dropped_first, &named_first, &ended_first, &single_first];
    let mut left = Vec::new();
    for (volume, id) in all {
        left.push((engine.container(id).await?.is_some(), engine.volume(volume).await?.is_some()));
    }
    assert_eq!(left, [(false, true), (false, true), (false, false), (false, false)], "whether container and volume stand after a plan without it, a removal by ID, its deadline and its only run");
    let mounted = json!({ "HostConfig": { "Mounts": [{ "Type": "volume", "Source": dropped_first.0, "Target": "/data" }] } });
    let returned = stated(ContainerSpec { name: project.container_name("returned"), ..dropped }, &mounted)?;
    let again = engine.converge(&returned).await.map_err(shown)?;
    assert_eq!(volumes(&engine, &again).await?, [dropped_first.0.as_str()], "the container returns to the volume its caller mounts by name");
    for covering in [json!({ "Binds": ["/tmp:/data"] }), json!({ "Tmpfs": { "/data": "" } })] {
        let covered = engine.converge(&stated(returned.clone(), &json!({ "HostConfig": covering }))?).await.map_err(shown)?;
        assert_eq!(volumes(&engine, &covered).await?, [""; 0], "a version that mounts {covering} at the path of the volume");
    }
    for (volume, _) in all {
        engine.remove_volume(volume).await?;
    }
    Ok(())
}
