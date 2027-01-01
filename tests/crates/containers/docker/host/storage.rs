use core::{assert_matches, pin::pin};
use std::io::{self, Read, Write};

use bollard::models::{HostConfig, Mount, MountType};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tar::Archive;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::{ContainerSpec, DockerError, containers::Revision, expiry::Lifetime, projects::plan::Desired};
use zirbana_docker_tests::Call;
use zirbana_faults::Pause;
use zirbana_registry::sha256;

use super::{ENDING, ORDERS, Outcome, STORED, Shop, archive, images::imported, on, orders, refusal};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn volumes(shop: &Shop, id: &str) -> Outcome<Vec<String>> { Ok(shop.container(id).await?.and_then(|held| held.inspection.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn image_volume_data_survives_renames_and_mount_path_changes() -> Outcome<()> {
    let (shop, home) = (Shop::open("storage")?, TempDir::new_in("/tmp")?);
    let storing = async |version: &str, path| Outcome::Ok(imported(&shop, &format!("{}/{version}", shop.project.namespace), &[path]).await?.1);
    let first = ContainerSpec { image: storing("first", "/data").await?, started: false, ..shop.echoing("store") };
    let id = shop.install(&first).await?;
    shop.upload(&id, &[orders()]).await?;
    let stored = volumes(&shop, &id).await?;
    let renamed = ContainerSpec { name: shop.project.container_name("renamed"), replaces: Some(first.name.clone()), ..first.clone() };
    let next = shop.install(&renamed).await?;
    assert_eq!((volumes(&shop, &next).await?, shop.read_file(&next, STORED).await?.as_deref()), (stored.clone(), Some(ORDERS)), "a version that stores at the same path");
    assert_eq!(shop.container(&first.name).await?, None, "a version under another name takes over");

    let revision = Revision::new(home.path(), sha256(b"seed"));
    fs_err::write(&revision.archive, archive(&[("data/orders", Some(ORDERS))])?)?;
    for writing in [ContainerSpec { uploads: vec![orders()], ..renamed.clone() }, ContainerSpec { revision: Some(revision), ..renamed.clone() }] {
        assert_matches!(refusal(shop.install(&writing).await)?, DockerError::Occupied { path, .. } if path == STORED, "the volume belongs to the version before");
    }
    let moved = shop.install(&ContainerSpec { image: storing("second", "/moved").await?, ..renamed.clone() }).await?;
    assert_eq!(shop.container(&renamed.name).await?.map(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(shop.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
    }
    Ok(())
}

#[tokio::test]
async fn removal_keeps_named_volumes_and_deletes_temporary_volumes() -> Outcome<()> {
    let shop = Shop::open("storage")?;
    let session = shop.in_session("ours", "shop");
    let image = imported(&shop, &format!("{}/stores", shop.project.namespace), &["/data/"]).await?.1;
    let storing = |shop: &Shop, name: &str| ContainerSpec { image: image.clone(), started: false, ..shop.echoing(name) };
    let [dropped, named, ended, single] = ["dropped", "named", "ended", "single"].map(|name| storing(&shop, name));
    let ended = ended.expiring(&shop.project.namespace, Lifetime { time: SignedDuration::from_hours(1), renews_on_activity: false }, Timestamp::now());
    let stored = async |id: String| Outcome::Ok((volumes(&shop, &id).await?.pop().ok_or("the container stores in no volume")?, id));
    let [dropped_first, named_first] = [stored(shop.install(&dropped).await?).await?, stored(shop.install(&named).await?).await?];
    let [ended_first, single_first] = [stored(shop.install(&ended).await?).await?, stored(shop.create(&single).await?).await?];
    let session_first = stored(session.install(&storing(&session, "session")).await?).await?;

    shop.stop_and_remove(&ended_first.1).await?;
    shop.stop_and_remove(&single_first.1).await?;
    shop.remove_owned([named_first.1.as_str()]).await?;
    session.install(&ContainerSpec { started: false, ..session.echoing("session") }).await?;
    shop.converge(&Desired::default()).await?;
    let mut kept = Vec::new();
    for (removal, (volume, id)) in [
        ("removed by a plan", &dropped_first),
        ("removed by ID", &named_first),
        ("past its deadline", &ended_first),
        ("of a single run", &single_first),
        ("before a version of its session that stores nothing", &session_first),
    ] {
        assert_eq!(shop.container(id).await?, None, "the container {removal}");
        kept.extend(shop.volume(volume).await?.map(|_| removal));
    }
    assert_eq!(kept, ["removed by a plan", "removed by ID"], "containers whose volume stays");

    let mounted = Mount { typ: Some(MountType::VOLUME), source: Some(dropped_first.0.clone()), target: Some("/data".to_owned()), ..Mount::default() };
    let returned = on(ContainerSpec { name: shop.project.container_name("returned"), ..dropped }, HostConfig { mounts: Some(vec![mounted]), ..HostConfig::default() });
    let again = shop.install(&returned).await?;
    assert_eq!(volumes(&shop, &again).await?, [dropped_first.0.as_str()], "the container returns to the volume its caller mounts by name");
    let bound = HostConfig { binds: Some(vec!["/tmp:/data".to_owned()]), ..HostConfig::default() };
    let in_memory = HostConfig { tmpfs: Some([("/data".to_owned(), String::new())].into()), ..HostConfig::default() };
    for (kind, covering) in [("a folder", bound), ("memory", in_memory)] {
        let covered = shop.install(&on(returned.clone(), covering)).await?;
        assert_eq!(volumes(&shop, &covered).await?, [""; 0], "a version that mounts {kind} at the path of the volume");
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_is_measured_by_the_room_its_files_take_on_the_disk() -> Outcome<()> {
    const LARGE: u64 = 1 << 20;
    let shop = Shop::open("storage")?;
    let volume = shop.ensure_volume(shop.project.volume(shop.project.container_name("measured"), "measured", None)).await?;
    let empty = shop.volume_bytes(&volume, None).await?;
    shop.write_volume_file(&volume.name, None, "large", vec![7; usize::try_from(LARGE)?].into()).await?;
    shop.write_volume_file(&volume.name, None, "small", vec![7].into()).await?;
    let taken = shop.volume_bytes(&volume, None).await? - empty;
    assert!((LARGE + 1..2 * LARGE).contains(&taken), "a file of {LARGE} bytes and one of a single byte take {taken}");
    Ok(())
}

#[tokio::test]
async fn a_rehearsed_extraction_hands_back_what_the_volume_holds_and_leaves_none() -> Outcome<()> {
    let (shop, packed, pause) = (Shop::open("storage")?, tempfile::tempfile()?, Pause::before(0));
    (&packed).write_all(&archive(&[("orders", Some(ORDERS)), ("former/orders", Some(ORDERS))])?)?;
    let docker = shop.cut(&pause.point, Call::is_upload)?;
    let mut extracting = pin!(async {
        let mut extracted = Vec::new();
        docker.rehearse_extraction(packed, &mut extracted).await?;
        Outcome::Ok(extracted)
    });
    let paused = timeout(ENDING, pause.during(&mut extracting)).await??;
    let helper = shop.helpers().summaries().await?.into_iter().filter_map(|held| held.id).exactly_one().map_err(|helpers| helpers.to_string())?;
    let volume = volumes(&shop, &helper).await?.pop().ok_or("the helper stores in no volume")?;
    paused.resume();
    let extracted = timeout(ENDING, extracting).await??;
    let mut extracted = Archive::new(extracted.as_slice());
    let files = extracted.entries()?.filter(|entry| entry.as_ref().map_or(true, |entry| entry.header().entry_type().is_file()));
    let contents = files.map(|file| {
        let mut contents = Vec::new();
        file?.read_to_end(&mut contents).map(|_| contents)
    });
    assert_eq!(contents.collect::<io::Result<Vec<_>>>()?, [ORDERS; 2], "both files came back");
    assert_eq!(shop.volume(&volume).await?, None, "the volume goes with its container");
    Ok(())
}
