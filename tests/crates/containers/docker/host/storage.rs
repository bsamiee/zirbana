use core::{assert_matches, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};

use bollard::models::{ExecConfig, HostConfig, Mount, MountType, VolumeCreateRequest};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tar::Archive;
use tempfile::TempDir;
use tokio::{fs::File, time::timeout};
use zirbana_docker::{ContainerSpec, DockerError, containers::Revision, expiry::Lifetime, projects::plan::Desired, volumes::MountedVolume};
use zirbana_docker_tests::{Call, Object, own};
use zirbana_faults::Pause;
use zirbana_registry::sha256;

use super::{ENDING, ORDERS, Outcome, STORED, Shop, archive, images::imported, on, orders, shell};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn volumes(shop: &Shop, id: &str) -> Outcome<Vec<String>> { Ok(shop.container(id).await?.and_then(|held| held.inspection.mounts).into_iter().flatten().filter_map(|mount| mount.name).collect()) }

fn packed(files: &[(&str, Option<&[u8]>)]) -> Outcome<File> {
    let mut packed = tempfile::tempfile()?;
    packed.write_all(&archive(files)?)?;
    Ok(packed.into())
}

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
        assert_matches!(shop.install(&writing).await, Err(DockerError::Occupied { path, .. }) if path == STORED, "the volume belongs to the version before");
    }
    let moved = shop.install(&ContainerSpec { image: storing("second", "/moved").await?, ..renamed.clone() }).await?;
    assert_eq!(shop.container(&renamed.name).await?.map(|held| held.id), Some(moved), "a version that stores elsewhere takes over");
    for volume in &stored {
        assert!(shop.volume(volume).await?.is_some(), "volume {volume} holds the orders of the version before");
    }
    Ok(())
}

#[tokio::test]
async fn a_removal_keeps_the_volume_of_a_service_and_deletes_that_of_a_temporary_container() -> Outcome<()> {
    let shop = Shop::open("storage")?;
    let (session, image) = (shop.in_session("ours", "shop"), imported(&shop, &format!("{}/stores", shop.project.namespace), &["/data/"]).await?.1);
    let storing = |shop: &Shop, name: &str| ContainerSpec { image: image.clone(), started: false, ..shop.echoing(name) };
    let expiring = storing(&shop, "ended").expiring(&shop.project.namespace, Lifetime { time: SignedDuration::from_hours(1), renews_on_activity: false }, Timestamp::now());
    let (dropped, removed) = (shop.install(&storing(&shop, "dropped")).await?, shop.install(&storing(&shop, "removed")).await?);
    let (ended, single) = (shop.install(&expiring).await?, shop.create(&storing(&shop, "single")).await?);
    let replaced = session.install(&storing(&session, "session")).await?;
    let mut stored = Vec::new();
    for (removal, id) in
        [("by a plan", &dropped), ("by its ID", &removed), ("past its deadline", &ended), ("after a single run", &single), ("for a version of its session that stores nothing", &replaced)]
    {
        stored.push((removal, id, volumes(&shop, id).await?.pop().ok_or("the container stores in no volume")?));
    }

    shop.stop_and_remove(&ended).await?;
    shop.stop_and_remove(&single).await?;
    shop.remove_owned([removed.as_str()]).await?;
    session.install(&ContainerSpec { started: false, ..session.echoing("session") }).await?;
    shop.converge(&Desired::default()).await?;
    let mut kept = BTreeMap::new();
    for (removal, id, volume) in &stored {
        assert_eq!(shop.container(id).await?, None, "the container removed {removal}");
        kept.extend(shop.volume(volume).await?.map(|held| (*removal, held.name)));
    }
    assert_eq!(kept.keys().copied().collect::<Vec<_>>(), ["by a plan", "by its ID"], "removals that leave the volume");

    let former = kept.remove("by a plan");
    let mounted = Mount { typ: Some(MountType::VOLUME), source: former.clone(), target: Some("/data".to_owned()), ..Mount::default() };
    let returned = on(storing(&shop, "returned"), HostConfig { mounts: Some(vec![mounted]), ..HostConfig::default() });
    let again = shop.install(&returned).await?;
    assert_eq!(volumes(&shop, &again).await?.pop(), former, "the container returns to the volume its caller mounts by name");
    let bound = HostConfig { binds: Some(vec!["/tmp:/data".to_owned()]), ..HostConfig::default() };
    let in_memory = HostConfig { tmpfs: Some([("/data".to_owned(), String::new())].into()), ..HostConfig::default() };
    for (kind, covering) in [("a folder", bound), ("memory", in_memory)] {
        let covered = shop.install(&on(returned.clone(), covering)).await?;
        assert_eq!(volumes(&shop, &covered).await?, [""; 0], "a version that mounts {kind} at the path of the volume");
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_stays_while_a_container_mounts_it_and_when_another_one_has_its_name_since_it_was_observed() -> Outcome<()> {
    let shop = Shop::open("storage")?;
    let web = shop.install(&shop.storing("web")).await?;
    let observed = shop.volume(&shop.project.container_name("data")).await?.ok_or("the server stores in no volume")?;
    assert_matches!(shop.remove_observed_volume(&observed).await, Err(used) if used.status() == Some(409), "{web} mounts it");
    shop.remove(&web).await?;
    shop.remove_volume(&observed.name).await?;
    let next = shop.ensure_volume(shop.project.volume(observed.name.clone(), "next", None)).await?;
    assert_matches!(shop.remove_observed_volume(&observed).await, Err(DockerError::InputChanged { .. }), "{next:?} holds what somebody stored since");
    let mounting = shop.with_volume(&observed, None, async |mounted| mounted.has_entries().await);
    assert_matches!(mounting.await, Err(DockerError::InputChanged { .. }), "{next:?} is not what the caller asked about");
    shop.remove_observed_volume(&next).await?;
    assert_eq!(shop.volume(&observed.name).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_project_leaves_with_its_own_volumes_and_none_of_others_whose_names_begin_with_its_name() -> Outcome<()> {
    let shop = Shop::open("storage")?;
    let [own_volume, session, neighbor, unlabelled] = ["own", "session", "neighbor", "unlabelled"].map(|name| shop.project.container_name(name));
    own(None, &[Object::Named(&unlabelled)])?;
    for (holder, name) in [(&shop, &own_volume), (&shop.in_session("home", "one"), &session), (&shop.helpers(), &neighbor)] {
        holder.ensure_volume(holder.project.volume(name.clone(), "data", None)).await?;
    }
    shop.api().create_volume(VolumeCreateRequest { name: Some(unlabelled.clone()), ..VolumeCreateRequest::default() }).await?;
    let held = async || Outcome::Ok(shop.observe().await?.volumes.into_iter().map(|volume| volume.name).collect::<BTreeSet<_>>());
    assert_eq!(held().await?, [&own_volume, &session, &neighbor, &unlabelled].map(Clone::clone).into(), "a project sees every volume with its name");
    shop.remove_volumes(&shop.observe().await?).await?;
    assert_eq!(held().await?, [session, neighbor, unlabelled].into(), "volumes of a session, of another project and of nobody");
    Ok(())
}

#[tokio::test]
async fn a_volume_is_measured_by_the_room_its_files_take_on_the_disk() -> Outcome<()> {
    const LARGE: u64 = 1 << 20;
    let shop = Shop::open("storage")?;
    let volume = shop.ensure_volume(shop.project.volume(shop.project.container_name("measured"), "measured", None)).await?;
    let large = vec![7; usize::try_from(LARGE)?];
    let filling = async |mounted: MountedVolume<'_>| {
        let empty = mounted.bytes().await?;
        mounted.write("large", large.into()).await?;
        mounted.write("small", vec![7].into()).await?;
        Ok::<_, DockerError>(mounted.bytes().await? - empty)
    };
    let taken = shop.with_volume(&volume, None, filling).await?;
    assert!((LARGE + 1..2 * LARGE).contains(&taken), "a file of {LARGE} bytes and one of a single byte take {taken}");
    Ok(())
}

#[tokio::test]
async fn an_extraction_replaces_the_files_of_its_folder_alone_which_gets_its_owner_and_mode() -> Outcome<()> {
    let shop = Shop::open("storage")?;
    let web = shop.install(&shop.storing("web")).await?;
    let volume = shop.volume(&shop.project.container_name("data")).await?.ok_or("the server stores in no volume")?;
    let (first, next) = (packed(&[("orders", None), ("orders/former", Some(ORDERS)), ("pages", Some(ORDERS))])?, packed(&[("present", Some(ORDERS))])?);
    let filling = async |whole: MountedVolume<'_>| {
        let is_filled = whole.has_entries().await?;
        whole.extract(first).await?;
        Ok::<_, DockerError>([is_filled, whole.has_entries().await?])
    };
    assert_eq!(shop.with_volume(&volume, None, filling).await?, [false, true]);
    let replacing = async |folder: MountedVolume<'_>| {
        folder.extract(next).await?;
        Outcome::Ok(folder.permit(Some(&"1000:100".parse()?), Some(0o750)).await?)
    };
    shop.with_volume(&volume, Some("orders"), replacing).await?;
    let root = ExecConfig { user: Some("0".to_owned()), ..ExecConfig::default() };
    let held = shop.commands(&web).with(root).exec(shell("cd /data && find . -type f | sort && stat -c '%u:%g %a' orders")).await?;
    assert_eq!(str::from_utf8(&held)?, "./orders/present\n./pages\n1000:100 750\n");
    Ok(())
}

#[tokio::test]
async fn a_rehearsed_extraction_hands_back_what_the_volume_holds_and_leaves_none() -> Outcome<()> {
    let (shop, packed, pause) = (Shop::open("storage")?, packed(&[("orders", Some(ORDERS)), ("former/orders", Some(ORDERS))])?, Pause::before(0));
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
