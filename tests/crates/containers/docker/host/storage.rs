use core::{assert_matches, pin::pin};
use std::io::{self, Write};

use futures::future::join;
use futures::{StreamExt, TryStreamExt};
use http::Method;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tar::{Builder, Header};
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::volumes::Extracted;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Owner, Project, containers::Revision, containers::exec::Limits, expiry::Lifetime, projects::plan::Plan, projects::plan::Policy};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Pause, wire};
use zirbana_registry::sha256;

use super::{BOUND, ENDING, ORDERS, Outcome, STORED, changes, echoing, engine, images::imported, mounted_web, orders, project, refusal, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn volumes(engine: &Docker, id: &str) -> Outcome<Vec<String>> {
    Ok(engine.container(id).await?.and_then(|held| held.inspection.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn image_volume_data_survives_renames_and_mount_path_changes() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let storing = async |version: &str, path| Outcome::Ok(imported(&engine, &format!("{}/{version}", project.namespace), &[path]).await?.1);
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
    let (seed, mut packing) = (TempDir::new_in("/tmp")?, Builder::new(Vec::new()));
    let (archive, mut header) = (seed.path().join("revision.tar"), Header::new_gnu());
    header.set_size(0);
    packing.append_data(&mut header, STORED.trim_start_matches('/'), io::empty())?;
    fs_err::write(&archive, packing.into_inner()?)?;
    let revision = Revision { digest: sha256(b"seed"), archive, update: None };
    for writing in [ContainerSpec { uploads: vec![orders()], ..renamed.clone() }, ContainerSpec { revision: Some(revision), ..renamed.clone() }] {
        assert_matches!(refusal(engine.converge(&writing).await)?, DockerError::Occupied { path, .. } if path == STORED, "the volume belongs to the version before");
    }
    assert_eq!(engine.read_file(&project.namespace, &next, STORED, Limits { .. }).await?.as_deref(), Some(ORDERS), "what that version stored");
    let moved = engine.converge(&ContainerSpec { image: storing("second", "/moved").await?, ..renamed.clone() }).await.map_err(shown)?;
    assert_eq!(engine.container(&renamed.name).await?.map(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(engine.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
        engine.remove_volume(volume).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_version_starts_on_the_volume_of_the_one_before_it_once_that_has_ended_however_slowly() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let slow = with_settings(mounted_web(&project)?, json!({ "Entrypoint": ["sh", "-c", "trap '' TERM; while :; do sleep 1; done"], "StopTimeout": 2 }))?;
    let changed = changes(&engine, &project, &["start", "die"]).map_ok(|(action, _)| action).take(3).try_collect::<Vec<_>>();
    let listening = async { Outcome::Ok(timeout(2 * ENDING, changed).await.map_err(|_| "both versions run, and Docker told fewer than three events of them")??) };
    let converging = async {
        for version in [slow, mounted_web(&project)?] {
            engine.converge(&version).await.map_err(shown)?;
        }
        Outcome::Ok(())
    };
    let (told, converged) = join(listening, converging).await;
    converged?;
    assert_eq!(told?, ["start", "die", "start"], "the next version starts once the one before it has ended");
    Ok(())
}

#[tokio::test]
async fn removal_keeps_named_volumes_and_deletes_temporary_volumes() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let image = imported(&engine, &format!("{}/stores", project.namespace), &["/data/"]).await?.1;
    let [dropped, named, ended, single] = ["dropped", "named", "ended", "single"].map(|name| ContainerSpec { image: image.clone(), started: false, ..echoing(&project, name) });
    let ended = ended.expiring(Lifetime::new(SignedDuration::from_hours(1), false)?, Timestamp::now());
    let stored = async |id: String| Outcome::Ok((volumes(&engine, &id).await?.pop().ok_or("the container stores in no volume")?, id));
    let [dropped_first, named_first] = [stored(engine.converge(&dropped).await.map_err(shown)?).await?, stored(engine.converge(&named).await.map_err(shown)?).await?];
    let [ended_first, single_first] = [stored(engine.converge(&ended).await.map_err(shown)?).await?, stored(engine.create(&single).await?).await?];
    engine.stop_and_remove(&ended_first.1).await?;
    engine.stop_and_remove(&single_first.1).await?;
    engine.remove_owned(&project, &named_first.1).await?;
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    engine.apply_plan(Plan::new(&[], &[], &observed, &Policy::default())?, BOUND).await.map_err(shown)?;
    let all = [("removed by a plan", &dropped_first), ("removed by ID", &named_first), ("past its deadline", &ended_first), ("of a single run", &single_first)];
    let mut kept = Vec::new();
    for (removal, (volume, id)) in all {
        assert_eq!(engine.container(id).await?, None, "the container {removal}");
        kept.extend(engine.volume(volume).await?.map(|_| removal));
    }
    assert_eq!(kept, ["removed by a plan", "removed by ID"], "containers whose volume stays");
    let mounted = json!({ "HostConfig": { "Mounts": [{ "Type": "volume", "Source": dropped_first.0, "Target": "/data" }] } });
    let returned = with_settings(ContainerSpec { name: project.container_name("returned"), ..dropped }, mounted)?;
    let again = engine.converge(&returned).await.map_err(shown)?;
    assert_eq!(volumes(&engine, &again).await?, [dropped_first.0.as_str()], "the container returns to the volume its caller mounts by name");
    for covering in [json!({ "Binds": ["/tmp:/data"] }), json!({ "Tmpfs": { "/data": "" } })] {
        let covered = engine.converge(&with_settings(returned.clone(), json!({ "HostConfig": covering }))?).await.map_err(shown)?;
        assert_eq!(volumes(&engine, &covered).await?, [""; 0], "a version that mounts {covering} at the path of the volume");
    }
    for (_, (volume, _)) in all {
        engine.remove_volume(volume).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_is_measured_by_the_room_its_files_take_on_the_disk() -> Outcome<()> {
    const LARGE: u64 = 1 << 20;
    let (engine, project) = (engine()?, project("storage")?);
    let volume = engine.ensure_volume(&project.namespace, project.volume(project.container_name("measured"), "measured", None)).await?;
    let empty = engine.volume_bytes(&project, &volume, None).await?;
    engine.write_volume_file(&project, &volume.name, None, "large", vec![7; usize::try_from(LARGE)?].into()).await?;
    engine.write_volume_file(&project, &volume.name, None, "small", vec![7].into()).await?;
    let taken = engine.volume_bytes(&project, &volume, None).await? - empty;
    assert!((LARGE + 1..2 * LARGE).contains(&taken), "a file of {LARGE} bytes and one of a single byte take {taken}");
    engine.remove_volume(&volume.name).await?;
    Ok(())
}

#[tokio::test]
async fn a_rehearsed_extraction_counts_what_the_volume_holds_and_leaves_none() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let (archive, mut packing) = (tempfile::tempfile()?, Builder::new(Vec::new()));
    for path in ["orders", "former/orders"] {
        let mut header = Header::new_gnu();
        header.set_size(u64::try_from(ORDERS.len())?);
        header.set_mode(0o600);
        packing.append_data(&mut header, path, ORDERS)?;
    }
    (&archive).write_all(&packing.into_inner()?)?;
    let helper = Project::helper(project.namespace.clone());
    let mut made = pin!(changes(&engine, &helper, &["create"]));
    let (home, pause) = (TempDir::new_in("/tmp")?, Pause::before(0));
    let socket = home.path().join("docker.sock");
    let _wire = wire::http(&socket, engine_socket()?, &pause.point, |method, uri| *method == Method::PUT && uri.path().ends_with("/archive"))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let mut extracting = pin!(docker.rehearse_extraction(&project.namespace, archive));
    let paused = timeout(ENDING, pause.during(&mut extracting)).await??;
    let (_, name) = timeout(ENDING, made.try_next()).await??.ok_or("Docker ended its events")?;
    let volume = volumes(&engine, &name).await?.pop().ok_or("the helper stores in no volume")?;
    paused.resume();
    assert_eq!(timeout(ENDING, extracting).await??, Extracted { files: 2, bytes: 2 * u64::try_from(ORDERS.len())? });
    assert_eq!(engine.volume(&volume).await?, None, "the volume goes with its container");
    Ok(())
}

#[tokio::test]
async fn an_anonymous_volume_goes_with_its_container_when_the_next_version_stores_nothing() -> Outcome<()> {
    let (engine, project) = (engine()?, project("storage")?);
    let session = project.clone().owned_by(Owner { home: "ours".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() });
    let image = imported(&engine, &format!("{}/stores", project.namespace), &["/data"]).await?.1;
    let storing = ContainerSpec { image, started: false, ..echoing(&session, "store") };
    let first = engine.converge(&storing).await.map_err(shown)?;
    let volume = volumes(&engine, &first).await?.pop().ok_or("the container stores in no volume")?;
    engine.converge(&ContainerSpec { started: false, ..echoing(&session, "store") }).await.map_err(shown)?;
    assert_eq!((engine.container(&first).await?, engine.volume(&volume).await?), (None, None));
    Ok(())
}
