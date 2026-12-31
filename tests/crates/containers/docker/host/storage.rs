use core::{assert_matches, pin::pin};
use std::io::{self, Read, Write};

use futures::TryStreamExt;
use http::Method;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tar::Archive;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Owner, Project, containers::Revision, containers::exec::Limits, expiry::Lifetime, projects::plan::Desired};
use zirbana_faults::Pause;
use zirbana_registry::sha256;

use super::{BOUND, ENDING, ORDERS, Outcome, STORED, archive, behind, changes, echoing, images::imported, orders, project, refusal, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn volumes(engine: &Docker, id: &str) -> Outcome<Vec<String>> {
    Ok(engine.container(id).await?.and_then(|held| held.inspection.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn image_volume_data_survives_renames_and_mount_path_changes() -> Outcome<()> {
    let (engine, home) = (project("storage")?, TempDir::new_in("/tmp")?);
    let storing = async |version: &str, path| Outcome::Ok(imported(&engine, &format!("{}/{version}", engine.project.namespace), &[path]).await?.1);
    let first = ContainerSpec { image: storing("first", "/data").await?, started: false, ..echoing(&engine.project, "store") };
    let id = engine.install(&first).await?;
    engine.upload(&id, &[orders()]).await?;
    let stored = volumes(&engine, &id).await?;
    let renamed = ContainerSpec { name: engine.project.container_name("renamed"), replaces: Some(first.name.clone()), ..first.clone() };
    let next = engine.install(&renamed).await?;
    assert_eq!((volumes(&engine, &next).await?, engine.read_file(&next, STORED, Limits { .. }).await?.as_deref()), (stored.clone(), Some(ORDERS)), "a version that stores at the same path");
    assert_eq!(engine.container(&first.name).await?, None, "a version under another name takes over");

    let revision = Revision::new(home.path(), sha256(b"seed"));
    fs_err::write(&revision.archive, archive(&[("data/orders", Some(ORDERS))])?)?;
    for writing in [ContainerSpec { uploads: vec![orders()], ..renamed.clone() }, ContainerSpec { revision: Some(revision), ..renamed.clone() }] {
        assert_matches!(refusal(engine.install(&writing).await)?, DockerError::Occupied { path, .. } if path == STORED, "the volume belongs to the version before");
    }
    let moved = engine.install(&ContainerSpec { image: storing("second", "/moved").await?, ..renamed.clone() }).await?;
    assert_eq!(engine.container(&renamed.name).await?.map(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(engine.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
    }
    Ok(())
}

#[tokio::test]
async fn removal_keeps_named_volumes_and_deletes_temporary_volumes() -> Outcome<()> {
    let engine = project("storage")?;
    let session = engine.project.clone().owned_by(Owner { home: "ours".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() });
    let in_session = engine.project(&session, BOUND);
    let image = imported(&engine, &format!("{}/stores", engine.project.namespace), &["/data/"]).await?.1;
    let storing = |project: &Project, name: &str| ContainerSpec { image: image.clone(), started: false, ..echoing(project, name) };
    let [dropped, named, ended, single] = ["dropped", "named", "ended", "single"].map(|name| storing(&engine.project, name));
    let ended = ended.expiring(&engine.project.namespace, Lifetime::new(SignedDuration::from_hours(1), false)?, Timestamp::now());
    let stored = async |id: String| Outcome::Ok((volumes(&engine, &id).await?.pop().ok_or("the container stores in no volume")?, id));
    let [dropped_first, named_first] = [stored(engine.install(&dropped).await?).await?, stored(engine.install(&named).await?).await?];
    let [ended_first, single_first] = [stored(engine.install(&ended).await?).await?, stored(engine.create(&single).await?).await?];
    let session_first = stored(in_session.install(&storing(&session, "session")).await?).await?;

    engine.stop_and_remove(&ended_first.1).await?;
    engine.stop_and_remove(&single_first.1).await?;
    engine.remove_owned([named_first.1.as_str()]).await?;
    in_session.install(&ContainerSpec { started: false, ..echoing(&session, "session") }).await?;
    engine.converge(&Desired::default()).await?;
    let mut kept = Vec::new();
    for (removal, (volume, id)) in [
        ("removed by a plan", &dropped_first),
        ("removed by ID", &named_first),
        ("past its deadline", &ended_first),
        ("of a single run", &single_first),
        ("before a version of its session that stores nothing", &session_first),
    ] {
        assert_eq!(engine.container(id).await?, None, "the container {removal}");
        kept.extend(engine.volume(volume).await?.map(|_| removal));
    }
    assert_eq!(kept, ["removed by a plan", "removed by ID"], "containers whose volume stays");

    let mounted = json!({ "HostConfig": { "Mounts": [{ "Type": "volume", "Source": dropped_first.0, "Target": "/data" }] } });
    let returned = with_settings(ContainerSpec { name: engine.project.container_name("returned"), ..dropped }, mounted)?;
    let again = engine.install(&returned).await?;
    assert_eq!(volumes(&engine, &again).await?, [dropped_first.0.as_str()], "the container returns to the volume its caller mounts by name");
    for covering in [json!({ "Binds": ["/tmp:/data"] }), json!({ "Tmpfs": { "/data": "" } })] {
        let covered = engine.install(&with_settings(returned.clone(), json!({ "HostConfig": covering }))?).await?;
        assert_eq!(volumes(&engine, &covered).await?, [""; 0], "a version that mounts {covering} at the path of the volume");
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_is_measured_by_the_room_its_files_take_on_the_disk() -> Outcome<()> {
    const LARGE: u64 = 1 << 20;
    let engine = project("storage")?;
    let volume = engine.ensure_volume(engine.project.volume(engine.project.container_name("measured"), "measured", None)).await?;
    let empty = engine.volume_bytes(&volume, None).await?;
    engine.write_volume_file(&volume.name, None, "large", vec![7; usize::try_from(LARGE)?].into()).await?;
    engine.write_volume_file(&volume.name, None, "small", vec![7].into()).await?;
    let taken = engine.volume_bytes(&volume, None).await? - empty;
    assert!((LARGE + 1..2 * LARGE).contains(&taken), "a file of {LARGE} bytes and one of a single byte take {taken}");
    Ok(())
}

#[tokio::test]
async fn a_rehearsed_extraction_hands_back_what_the_volume_holds_and_leaves_none() -> Outcome<()> {
    let (engine, packed, pause) = (project("storage")?, tempfile::tempfile()?, Pause::before(0));
    (&packed).write_all(&archive(&[("orders", Some(ORDERS)), ("former/orders", Some(ORDERS))])?)?;
    let mut made = pin!(changes(&engine.project(&Project::helper(engine.project.namespace.clone()), BOUND), &["create"]));
    let (docker, _wire) = behind(&engine, &pause.point, |method, uri| *method == Method::PUT && uri.path().ends_with("/archive"))?;
    let mut extracting = pin!(async {
        let mut extracted = Vec::new();
        docker.rehearse_extraction(packed, &mut extracted).await?;
        Outcome::Ok(extracted)
    });
    let paused = timeout(ENDING, pause.during(&mut extracting)).await??;
    let (_, name) = timeout(ENDING, made.try_next()).await??.ok_or("Docker ended its events")?;
    let volume = volumes(&engine, &name).await?.pop().ok_or("the helper stores in no volume")?;
    paused.resume();
    let extracted = timeout(ENDING, extracting).await??;
    let mut extracted = Archive::new(extracted.as_slice());
    let files = extracted.entries()?.filter(|entry| entry.as_ref().map_or(true, |entry| entry.header().entry_type().is_file()));
    let contents = files.map(|file| {
        let mut contents = Vec::new();
        file?.read_to_end(&mut contents).map(|_| contents)
    });
    assert_eq!(contents.collect::<io::Result<Vec<_>>>()?, [ORDERS; 2], "both files came back");
    assert_eq!(engine.volume(&volume).await?, None, "the volume goes with its container");
    Ok(())
}
