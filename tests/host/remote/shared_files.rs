use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use sysexits::ExitCode;
use tokio::process::Command;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    App, DiskFilesystem, DiskPlacement, Process, SharedFilesystem, Volume, VolumeAccess, VolumeVersions, app, backups, disk, environment, image, nfs, place, shared_filesystem, volume,
};
use zirbana_deployment::containers::volumes::versions::{Listing, Publication};
use zirbana_docker_tests::Call;
use zirbana_faults::Fault;

use crate::support::deployment::{APPLY, Deployment};
use crate::support::fixtures::{eventually, settles, undisturbed};
use crate::support::machines::{EXPORTS, Machine, copies};
use crate::support::programs::{idle, kill_on_stop};
use crate::support::stores::bucket_of;
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const WORK: &str = "app:train/process:work";

const DATASET: &str = "volume:dataset";

// --- [FIXTURES] ------------------------------------------------------------------------

fn dataset(storage: &SharedFilesystem, keep: &str) -> Volume { volume("dataset").storage(storage).access(VolumeAccess::versions(VolumeVersions::new(keep))) }

fn train(starts: &str, dataset: &Volume) -> App {
    let read = format!("{starts} && while :; do cat /data/first /data/last || echo unread; sleep 0.1; done >/read");
    app("train", image(BUSYBOX)).processes("work", Process::new().entry(["sh", "-c", &read]).mounts("/data", dataset).keep(kill_on_stop()))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VERSIONS]

async fn publish<const MACHINES: usize>(shop: &Deployment<MACHINES>, version: &str) -> Outcome<Publication> {
    let folder = shop.path(version);
    fs_err::create_dir(&folder)?;
    ["first", "last"].iter().try_for_each(|file| fs_err::write(folder.join(file), format!("{version}\n")))?;
    shop.engine(&["volume", "publish", "production", DATASET, "--apply"]).arg(folder).answer().await
}

async fn select<const MACHINES: usize>(shop: &Deployment<MACHINES>, version: &str) -> Outcome {
    let digits = version.chars().take(12).collect::<String>();
    shop.engine(&["volume", "select", "production", DATASET, &digits, "--apply"]).text().await.map(drop)
}

async fn versions<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome<Listing> { shop.answer(&["volume", "versions", "production", DATASET]).await }

// --- [READERS]

async fn reads(machine: &Machine, container: &str, version: &str) -> Outcome {
    let read = machine.read(container, "/read").await?;
    let versions = read.lines().dedup().collect_vec();
    Ok((versions == [version]).ok_or_else(|| format!("the worker on {} reads {versions:?} in place of {version}", machine.name()))?)
}

async fn reading(machines: &[&Machine], version: &str) -> Outcome {
    let each = async || {
        for machine in machines {
            reads(machine, &machine.copy(WORK).await?, version).await?;
        }
        Ok(())
    };
    eventually(each).await
}

async fn reads_whole(machines: &[&Machine], versions: &[&str]) -> Outcome {
    for machine in machines {
        let read = async { machine.read(&machine.copy(WORK).await?, "/read").await }.await.unwrap_or_default();
        read.lines().dedup().at_most_one().is_ok_and(|read| read.is_none_or(|read| versions.contains(&read))).ok_or_else(|| format!("one worker on {} read {read:?}", machine.name()))?;
    }
    Ok(())
}

// --- [MOVES]

fn filesystems(files: &Machine) -> io::Result<[SharedFilesystem; 2]> { ["former", "next"].try_map(|name| files.export(&format!("/{name}")).map(|export| shared_filesystem(name, export))) }

async fn store_at<const MACHINES: usize>(shop: &Deployment<MACHINES>, filesystems: [&SharedFilesystem; 2], starts: &str, on: &[&Machine]) -> Outcome {
    let dataset = dataset(filesystems[0], "30d");
    let train = train(starts, &dataset);
    let placed = place(&train).on(on.iter().copied()).replicas(u16::try_from(on.len())?);
    shop.deploy(&shop.backend().apps(&train).environments(shop.production().shared_filesystems(filesystems).volumes(&dataset).place(placed))).await
}

fn moving<const MACHINES: usize>(shop: &Deployment<MACHINES>, options: &[&str]) -> Command { shop.engine(&[&["volume", "move", "production", DATASET][..], options].concat()) }

fn versions_at(files: &Machine) -> Outcome<[usize; 2]> {
    let find = |filesystem: &str| files.exec(&["find", &format!("{EXPORTS}/{filesystem}"), "-type", "f", "-name", "first"]);
    Ok(["former", "next"].try_map(find)?.map(|found| found.lines().count()))
}

fn mounts(machine: &Machine) -> Outcome<[usize; 2]> {
    let listed = ["docker volume ls --quiet", "ls /run/zirbana/volumes"].try_map(|list| machine.exec(&["sh", "-c", list]))?;
    Ok(listed.map(|listed| listed.lines().count()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn workers_on_two_hosts_read_one_version_whole_and_the_loss_of_one_host_leaves_the_other_reading() -> Outcome {
    let shop = Deployment::on("dataset", ["files"]).await?;
    let ([files], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let media = shared_filesystem("media", files.export("/media")?);
    let (dataset, hosts) = (dataset(&media, "30d"), ["web", "edge"].map(|name| incus.ordered(name, Incus::IMAGE)));
    let train = train("true", &dataset);
    shop.declare(&shop.backend().apps(&train).environments(shop.production().machines(&hosts).shared_filesystems(&media).volumes(&dataset).place(place(&train).on(&hosts).replicas(2))))?;
    let unpublished = shop.apply().await?;
    let host = |name: &str| shop.machine(incus.server(name)?);
    let (web, edge) = (host("web")?, host("edge")?);
    let both = [&web, &edge];
    assert_eq!((unpublished.failures(), copies(&both, WORK).await?), (Vec::new(), vec![0, 0]), "workers wait for the first version of what they read");

    let one = publish(&shop, "one").await?.version;
    reading(&both, "one").await?;
    let two = undisturbed(async || reads_whole(&both, &["one", "two"]).await, publish(&shop, "two")).await?.version;
    reading(&both, "two").await?;
    let readers = versions(&shop).await?.versions.into_iter().map(|(id, version)| (id, version.readers)).collect::<BTreeMap<_, _>>();
    assert_eq!(readers, BTreeMap::from([(one, BTreeSet::new()), (two, BTreeSet::from([WORK.parse()?]))]), "who reads which version");
    for (version, word) in [(one, "one"), (two, "two")] {
        select(&shop, &version.to_string()).await?;
        reading(&both, word).await?;
    }

    let survivor = edge.copy(WORK).await?;
    let count = async || -> Outcome<usize> { Ok(edge.read(&survivor, "/read").await?.lines().count()) };
    let before = count().await?;
    incus.lose("web").await?;
    let replacing = async {
        shop.engine(&["machine", "replace", "production", "machine:web", "--apply"]).text().await?;
        reading(&[&host("web")?], "two").await
    };
    undisturbed(async || reads(&edge, &survivor, "two").await, replacing).await?;
    let successor = host("web")?;
    settles(async || copies(&[&edge, &successor], WORK).await, [1, 1], "workers on the host that stayed and on the new one").await?;
    assert!(count().await? > before, "the worker beside the lost host read nothing while that was replaced");
    Ok(())
}

#[tokio::test]
async fn a_disk_serves_programs_on_two_machines_and_they_get_their_files_back_from_its_next_server() -> Outcome {
    const LEASE: &str = r"mkdir -p /etc/nfs.conf.d && printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf";
    const TOLD: &str = "journalctl --no-pager --lines=30 --unit='var-lib-zirbana-*.mount' --unit=tlshd --unit=nfs-server";
    let shop = Deployment::exporting("served", ["files", "vault", "web", "edge"]).await?;
    let ([files, vault, web, edge], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let servers = [files, vault];
    servers.iter().try_for_each(|server| server.exec(&["sh", "-ec", LEASE]).map(drop))?;
    let serve = async |server: &Machine| -> Outcome {
        let media = disk("media", server).size("1GiB").filesystem(DiskFilesystem::Ext4).placement(DiskPlacement::storage_pool(Incus::POOL));
        let shared = shared_filesystem("media", nfs(&media));
        let uploads = volume("uploads").storage(&shared).access(VolumeAccess::shared());
        let writer = app("train", image(BUSYBOX)).processes("work", idle().mounts("/data", &uploads));
        let production = environment("production").machines(shop.machines.each_ref().map(|machine| incus.adopted(machine))).networks(shop.office());
        let production = production.disks(&media).shared_filesystems(&shared).volumes(&uploads).place(place(&writer).on([web, edge]).replicas(2));
        shop.declare(&shop.backend().apps(&writer).environments(production))?;
        shop.applied(&mut shop.engine(APPLY), Duration::from_mins(4)).await?.whole().map_err(|failure| {
            let told = shop.machines.iter().map(|machine| format!("{}:\n{}", machine.name(), machine.exec(&["sh", "-c", TOLD]).unwrap_or_else(|unread| unread.to_string())));
            format!("{failure}\n{}", told.format("\n")).into()
        })
    };
    let add = async |machine: &Machine, word: &str| machine.inside(WORK, &format!("echo {word} >>/data/words")).await;
    let read = async |machine: &Machine| machine.inside(WORK, "cat /data/words").await.unwrap_or_else(|unread| unread.to_string());
    let hold = async |words: &str| settles(async || Ok([read(web).await, read(edge).await]), [words; 2], "what the program on each machine reads").await;
    let exporting = || servers.try_map(|server| server.exec(&["sh", "-c", "command -v exportfs >/dev/null && exportfs -s"]).map(|exports| !exports.is_empty()));

    serve(files).await?;
    add(web, "web").await?;
    add(edge, "edge").await?;
    hold("web\nedge").await?;
    assert_eq!(exporting()?, [true, false], "the disk is at the first server");

    serve(vault).await?;
    hold("web\nedge").await?;
    add(web, "later").await?;
    hold("web\nedge\nlater").await?;
    assert_eq!(exporting()?, [false, true], "the disk is at its next server, and the former one serves nothing");
    Ok(())
}

#[tokio::test]
async fn a_volume_moves_with_every_version_while_a_worker_reads_it_is_taken_back_where_that_does_not_start_and_an_expired_one_comes_from_its_archive() -> Outcome {
    const LOCAL: &str = "! grep -Eq '/next[/ ]' /proc/self/mountinfo";
    let (shop, stored) = Deployment::on("moved", ["files", "web"]).await?.with_archives().await?;
    let [files, web] = &shop.machines;
    let [former, next] = filesystems(files)?;
    store_at(&shop, [&former, &next], LOCAL, &[web]).await?;
    let one = publish(&shop, "one").await?.version;
    store_at(&shop, [&next, &former], LOCAL, &[web]).await?;
    reading(&[web], "one").await?;
    let container = web.copy(WORK).await?;
    let reads_on = async || reads(web, &container, "one").await;
    let failed = undisturbed(&reads_on, moving(&shop, &["--apply"]).within(WITHIN)).await?;
    assert!(!failed.status.success(), "a move after which no program starts: {failed:?}");
    assert_eq!((versions_at(files)?, mounts(web)?), ([1, 1], [2, 2]), "both places stay until somebody decides");
    undisturbed(&reads_on, moving(&shop, &["--withdraw", "--apply"]).text()).await?;
    assert_eq!((versions_at(files)?, mounts(web)?), ([1, 0], [1, 1]), "nothing of the copy is left");
    reads_on().await?;

    store_at(&shop, [&former, &next], "true", &[web]).await?;
    publish(&shop, "two").await?;
    reading(&[web], "two").await?;
    store_at(&shop, [&next, &former], "true", &[web]).await?;
    reading(&[web], "two").await?;
    assert_eq!(versions_at(files)?, [2, 0], "an `apply` moves no version by itself");

    undisturbed(async || reads_whole(&[web], &["two"]).await, moving(&shop, &["--apply"]).text()).await?;
    reading(&[web], "two").await?;
    assert_eq!(versions_at(files)?, [2, 2], "the former filesystem keeps its versions until somebody deletes them");
    moving(&shop, &["--forget", "--apply"]).text().await?;
    assert_eq!(versions_at(files)?, [0, 2], "where the versions are once the former place is deleted");
    select(&shop, &one.to_string()).await?;
    reading(&[web], "one").await?;
    shop.converge().await?;
    reading(&[web], "one").await?;

    let dataset = dataset(&next, "1s");
    let train = train("true", &dataset);
    let (backend, production) = (shop.backend().apps(&train), shop.production().shared_filesystems(&next).volumes(&dataset).place(place(&train).on(web)));
    shop.deploy(&backend.clone().environments(production.clone().backup(backups(bucket_of(&stored))))).await?;
    let created = shop.back_up(&[DATASET]).await?;
    assert_eq!(created.len(), 1, "the selected version has one archive: {created:?}");
    let three = publish(&shop, "three").await?.version;
    let expiring = async || {
        select(&shop, &three.to_string()).await?;
        let left = versions(&shop).await?.versions.into_keys().collect_vec();
        Ok((left == [three]).ok_or_else(|| format!("a former version is still there after the second that `keep` gives it: {left:?}"))?)
    };
    eventually(expiring).await?;

    shop.deploy(&backend.environments(production)).await?;
    let told = shop.restore(&[DATASET]).refused(ExitCode::DataErr).await?;
    assert!(told.contains("archive:UUID"), "a restore never changes the files of a published version, and names the way back: {told}");
    let publishing = shop.engine(&["volume", "publish", "production", DATASET, "archive:latest", "--apply"]).text().await;
    publishing.map_err(|failure| format!("its archive is in a store that the environment has left: {failure}"))?;
    let returned = versions(&shop).await?.versions.into_iter().map(|(id, version)| (id, version.selected)).collect::<BTreeMap<_, _>>();
    assert_eq!(returned, BTreeMap::from([(one, true), (three, false)]), "the version of the archive is there under its name");
    reading(&[web], "one").await
}

#[tokio::test]
async fn a_move_cut_on_its_way_there_and_back_leaves_nothing_of_the_copy_on_any_machine() -> Outcome {
    let shop = Deployment::on("cut", ["files", "web", "edge"]).await?;
    let [files, web, edge] = &shop.machines;
    let [former, next] = filesystems(files)?;
    store_at(&shop, [&former, &next], "true", &[web]).await?;
    publish(&shop, "one").await?;
    store_at(&shop, [&next, &former], "true", &[web]).await?;

    let cut = async |machine: &Machine, fault: Fault, is_moment: fn(&Call) -> bool, options: &[&str]| -> Outcome {
        let point = fault.at(0);
        let _interception = machine.intercept(&point, is_moment)?;
        assert_matches!(point.run(moving(&shop, options).text()).await, None, "{options:?} ended before {point}");
        Ok(())
    };
    cut(web, Fault::CrashAfter, Call::is_create_volume, &["--apply"]).await?;
    reading(&[web], "one").await?;
    store_at(&shop, [&next, &former], "true", &[web, edge]).await?;
    let early = moving(&shop, &["--withdraw"]).within(WITHIN).await?;
    assert!(!early.status.success(), "nothing leads a program back to a filesystem that its machine does not mount yet: {early:?}");
    shop.converge().await?;
    reading(&[web, edge], "one").await?;
    assert_eq!((mounts(web)?, mounts(edge)?), ([2, 2], [1, 1]), "the volume stands in both places on one machine, and the other has the copy alone");

    cut(edge, Fault::CrashBefore, Call::is_remove_volume, &["--withdraw", "--apply"]).await?;
    assert_eq!((versions_at(files)?, mounts(edge)?), ([1, 1], [2, 2]), "the programs are back, and the copy is still there");
    moving(&shop, &["--withdraw", "--apply"]).text().await?;
    reading(&[web, edge], "one").await?;
    assert_eq!((versions_at(files)?, mounts(web)?, mounts(edge)?), ([1, 0], [1, 1], [1, 1]), "nothing of the copy is left, on the filesystem or on either machine");
    Ok(())
}
