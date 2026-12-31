use core::error::Error;
use core::fmt::Display;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use hyper::{Method, Uri};
use itertools::Itertools;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::containers::volumes::versions::Listing;
use zirbana_faults::Fault;

use super::backups::run_in;
use super::lost_machines::copies;
use crate::support::deployment::{APPLY, Deployment, app, eventually, internet, undisturbed};
use crate::support::machines::Machine;
use crate::support::suppliers::Incus;
use crate::support::{Invocation, WITHIN, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const WORK: &str = "app:train/process:work";

pub(super) const EXPORTED: &str = "/var/lib/rancher/media";

// --- [TYPES] ---------------------------------------------------------------------------

struct Reader {
    container: String,
    read: Vec<String>,
}

impl Reader {
    async fn on(machine: &Machine) -> Outcome<Self> {
        let process = WORK.parse::<Address>()?;
        let running = machine.components().await?.into_iter().find(|(component, _)| process.contains(component));
        let (_, container) = running.ok_or_else(|| format!("no worker runs on {}", machine.name()))?;
        Self::of(machine, container).await
    }

    async fn of(machine: &Machine, container: String) -> Outcome<Self> {
        let read = machine.read(&container, "/read").await?.lines().map(str::to_owned).collect();
        Ok(Self { container, read })
    }

    fn versions(&self) -> Vec<&str> { self.read.iter().map(String::as_str).dedup().collect() }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn worker(starts: &str) -> Value {
    let read = format!("{starts} && while :; do cat /data/first /data/last || echo unread; sleep 0.1; done >/read");
    json!({ "entry": ["sh", "-c", read], "mounts": { "/data": "volume:dataset" }, "keep": { "stop": { "signal": "KILL" } } })
}

pub(super) async fn publish<const MACHINES: usize>(shop: &Deployment<MACHINES>, version: &str) -> Outcome {
    let folder = shop.path(version);
    fs_err::create_dir(&folder)?;
    ["first", "last"].iter().try_for_each(|file| fs_err::write(folder.join(file), format!("{version}\n")))?;
    let folder = folder.to_str().ok_or("the folder is no text")?;
    succeeded(timeout(WITHIN, shop.engine(&["volume", "publish", "production", "volume:dataset", folder, "--apply"]).output()).await??).map(drop)
}

async fn select<const MACHINES: usize>(shop: &Deployment<MACHINES>, version: &impl Display) -> Outcome {
    let digits = version.to_string().chars().take(12).collect::<String>();
    succeeded(timeout(WITHIN, shop.engine(&["volume", "select", "production", "volume:dataset", &digits, "--apply"]).output()).await??).map(drop)
}

async fn reading(machine: &Machine, version: &str) -> Outcome {
    eventually(async || {
        let reader = Reader::on(machine).await?;
        Ok((reader.versions() == [version]).ok_or_else(|| format!("the worker on {} reads {:?} in place of {version}", machine.name(), reader.versions()))?)
    })
    .await
}

// --- [MOVES]

fn folder(filesystem: &str) -> String { format!("{EXPORTED}/{filesystem}") }

fn export_both(files: &Machine) -> io::Result<()> {
    files.export(EXPORTED)?;
    files.exec(&["mkdir", "-p", &folder("former"), &folder("next")]).map(drop)
}

async fn store_at<const MACHINES: usize>(shop: &Deployment<MACHINES>, files: &Machine, filesystem: &str, worker: &Value, on: &[&Machine]) -> Outcome {
    let shared = ["former", "next"].map(|name| json!({ "id": format!("shared-filesystem:{name}"), "source": { "nfsExport": { "location": format!("{}:{}", files.address(), folder(name)) } } }));
    let environment = json!({
        "sharedFilesystems": shared,
        "volumes": [{ "id": "volume:dataset", "storage": format!("shared-filesystem:{filesystem}"), "access": { "versions": { "keep": "30d" } } }],
        "place": [{ "workload": WORK, "on": on.iter().map(|machine| format!("machine:{}", machine.name())).collect_vec(), "replicas": on.len() }]
    });
    shop.define(&json!([app("train", &json!({}), &json!({ "work": worker }))]), &environment)?;
    shop.converge().await
}

fn moving<const MACHINES: usize>(shop: &Deployment<MACHINES>, options: &[&str]) -> Command { shop.engine(&[&["volume", "move", "production", "volume:dataset"][..], options].concat()) }

fn versions_at(files: &Machine) -> Outcome<[usize; 2]> {
    let find = |filesystem: &str| files.exec(&["find", &folder(filesystem), "-type", "f", "-name", "first"]);
    Ok(["former", "next"].try_map(find)?.map(|found| found.lines().count()))
}

fn mounts(machine: &Machine) -> Outcome<[usize; 2]> {
    let listed = ["docker volume ls --quiet", "ls /run/zirbana/volumes"].try_map(|list| machine.exec(&["sh", "-c", list]))?;
    Ok(listed.map(|listed| listed.lines().count()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn workers_on_two_hosts_read_one_version_whole_and_the_loss_of_either_host_leaves_the_other_reading() -> Outcome {
    let shop = Deployment::on("dataset", ["files"]).await?;
    let [files] = &shop.machines;
    files.export(EXPORTED)?;
    let incus = Incus::serve(&shop).await?;
    let environment = json!({
        "machines": [files.declaration(), incus.order("web"), incus.order("edge")],
        "sharedFilesystems": [{ "id": "shared-filesystem:media", "source": { "nfsExport": { "location": format!("{}:{EXPORTED}", files.address()) } } }],
        "volumes": [{ "id": "volume:dataset", "storage": "shared-filesystem:media", "access": { "versions": { "keep": "30d" } } }],
        "place": [{ "workload": WORK, "on": ["machine:web", "machine:edge"], "replicas": 2 }]
    });
    shop.define(&json!([app("train", &json!({}), &json!({ "work": worker("true") }))]), &environment)?;
    let unpublished = shop.apply().await?;
    let host = |name: &str| shop.machine(incus.server(name)?);
    let hosts = [host("web")?, host("edge")?];
    let [web, edge] = &hosts;
    assert_eq!((unpublished.failures.as_slice(), copies(&[web, edge], WORK).await?), (&[][..], vec![0, 0]), "workers wait for the first version of what they read");

    publish(&shop, "one").await?;
    for machine in &hosts {
        reading(machine, "one").await?;
    }
    let whole = async || {
        for machine in &hosts {
            let versions = Reader::on(machine).await.map_or_default(|reader| reader.versions().join(" "));
            ["", "one", "two"].contains(&versions.as_str()).ok_or_else(|| format!("one worker read {versions:?}"))?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(whole, publish(&shop, "two")).await?;
    for machine in &hosts {
        reading(machine, "two").await?;
    }

    let Listing { versions, .. } = shop.answer(&["volume", "versions", "production", "volume:dataset"]).await?;
    let (selected, former): (Vec<_>, Vec<_>) = versions.into_iter().partition(|(_, version)| version.selected);
    let ([(two, read)], [(one, unread)]) = (selected.as_slice(), former.as_slice()) else { return Err(format!("two versions were published: {selected:?}, {former:?}").into()) };
    assert_eq!((&read.readers, &unread.readers), (&BTreeSet::from([WORK.parse()?]), &BTreeSet::new()), "who reads which version");
    for (version, word) in [(one, "one"), (two, "two")] {
        select(&shop, version).await?;
        for machine in &hosts {
            reading(machine, word).await?;
        }
    }

    for (lost, kept) in [("web", "edge"), ("edge", "web")] {
        let survivor = host(kept)?;
        let before = Reader::on(&survivor).await?;
        incus.lose(lost).await?;
        let goes_on = async || {
            let reader = Reader::of(&survivor, before.container.clone()).await?;
            Ok((reader.versions() == ["two"]).ok_or_else(|| format!("the worker beside the lost {lost} reads {:?}", reader.versions()))?)
        };
        let replacing = async {
            let machine = format!("machine:{lost}");
            succeeded(timeout(WITHIN, shop.engine(&["machine", "replace", "production", &machine, "--apply", "--json"]).output()).await??)?;
            reading(&host(lost)?, "two").await
        };
        undisturbed(goes_on, replacing).await?;
        let successor = host(lost)?;
        let spread = async || {
            let counts = copies(&[&survivor, &successor], WORK).await?;
            Ok((counts == [1, 1]).ok_or_else(|| format!("{counts:?} workers on {kept} and the new {lost}"))?)
        };
        eventually(spread).await?;
        let after = Reader::of(&survivor, before.container.clone()).await?;
        assert!(after.read.len() > before.read.len(), "the worker beside {lost} read nothing while that host was replaced");
    }
    Ok(())
}

#[tokio::test]
async fn a_disk_serves_programs_on_two_machines_and_they_get_their_files_back_from_its_next_server() -> Outcome {
    const LEASE: &str = r"mkdir -p /etc/nfs.conf.d && printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf";
    const TOLD: &str = "journalctl --no-pager --lines=30 --unit='var-lib-zirbana-*.mount' --unit=tlshd --unit=nfs-server";
    let shop = Deployment::exporting("served", ["files", "vault", "web", "edge"]).await?;
    let [files, vault, web, edge] = &shop.machines;
    let servers = [files, vault];
    servers.iter().try_for_each(|server| server.exec(&["sh", "-ec", LEASE]).map(drop))?;
    let incus = Incus::serve(&shop).await?;
    let serve = async |server: &Machine| -> Outcome {
        let environment = json!({
            "machines": shop.machines.each_ref().map(|machine| incus.declaration(machine, "adopt")).as_slice(),
            "networks": shop.networks(),
            "disks": [{ "id": "disk:media", "on": format!("machine:{}", server.name()), "size": "1GiB", "filesystem": "ext4", "placement": { "storagePool": Incus::POOL } }],
            "sharedFilesystems": [{ "id": "shared-filesystem:media", "source": { "nfs": { "disk": "disk:media" } } }],
            "volumes": [{ "id": "volume:uploads", "storage": "shared-filesystem:media", "access": "shared" }],
            "place": [{ "workload": WORK, "on": ["machine:web", "machine:edge"], "replicas": 2 }]
        });
        let writer = json!({ "entry": ["sleep", "infinity"], "mounts": { "/data": "volume:uploads" }, "keep": { "stop": { "signal": "KILL" } } });
        shop.define(&json!([app("train", &json!({}), &json!({ "work": writer }))]), &environment)?;
        let applied = shop.applied(shop.engine(APPLY).envs(internet()), Duration::from_mins(4)).await?.whole();
        applied.map_err(|failure| {
            let told = |machine: &Machine| machine.exec(&["sh", "-c", TOLD]).unwrap_or_else(|unread| unread.to_string());
            format!("{failure}\n{}", shop.machines.iter().map(|machine| format!("{}:\n{}", machine.name(), told(machine))).join("\n")).into()
        })
    };
    let add = async |machine: &Machine, word: &str| run_in(machine, WORK, &format!("echo {word} >>/data/words")).await.map(drop);
    let hold = async |words: &[&str]| -> Outcome {
        for machine in [web, edge] {
            let reads = async || {
                let read = run_in(machine, WORK, "cat /data/words").await?;
                Ok(read.lines().eq(words.iter().copied()).ok_or_else(|| format!("the program on {} reads {read:?} in place of {words:?}", machine.name()))?)
            };
            eventually(reads).await?;
        }
        Ok(())
    };
    let exporting = || servers.try_map(|server| Ok::<_, Box<dyn Error>>(!server.exec(&["sh", "-c", "command -v exportfs >/dev/null && exportfs -s"])?.is_empty()));

    serve(files).await?;
    add(web, "web").await?;
    add(edge, "edge").await?;
    hold(&["web", "edge"]).await?;
    assert_eq!(exporting()?, [true, false], "the disk is at the first server");

    serve(vault).await?;
    hold(&["web", "edge"]).await?;
    add(web, "later").await?;
    hold(&["web", "edge", "later"]).await?;
    assert_eq!(exporting()?, [false, true], "the disk is at its next server, and the former one serves nothing");
    Ok(())
}

#[tokio::test]
async fn a_volume_moves_to_another_filesystem_with_every_version_while_a_worker_reads_it() -> Outcome {
    let shop = Deployment::on("moved", ["files", "web"]).await?;
    let [files, web] = &shop.machines;
    export_both(files)?;
    store_at(&shop, files, "former", &worker("true"), &[web]).await?;
    for version in ["one", "two"] {
        publish(&shop, version).await?;
        reading(web, version).await?;
    }
    store_at(&shop, files, "next", &worker("true"), &[web]).await?;
    reading(web, "two").await?;
    assert_eq!(versions_at(files)?, [2, 0], "an `apply` moves no version by itself");

    let whole = async || {
        let versions = Reader::on(web).await.map_or_default(|reader| reader.versions().join(" "));
        Ok(["", "two"].contains(&versions.as_str()).ok_or_else(|| format!("the worker read {versions:?}"))?)
    };
    undisturbed(whole, moving(&shop, &["--apply"]).text()).await?;
    reading(web, "two").await?;
    assert_eq!(versions_at(files)?, [2, 2], "the former filesystem keeps its versions until somebody deletes them");
    moving(&shop, &["--forget", "--apply"]).text().await?;
    assert_eq!(versions_at(files)?, [0, 2], "where the versions are once the former place is deleted");

    let Listing { versions, .. } = shop.answer(&["volume", "versions", "production", "volume:dataset"]).await?;
    let (one, _) = versions.iter().find(|(_, version)| !version.selected).ok_or("the former version did not move")?;
    select(&shop, one).await?;
    reading(web, "one").await?;
    shop.converge().await?;
    reading(web, "one").await
}

#[tokio::test]
async fn a_program_that_does_not_start_at_the_new_place_reads_on_at_the_former_one_and_the_move_is_taken_back() -> Outcome {
    let shop = Deployment::on("withdrawn", ["files", "web"]).await?;
    let [files, web] = &shop.machines;
    export_both(files)?;
    let local = worker("! grep -Eq '/next[/ ]' /proc/self/mountinfo");
    store_at(&shop, files, "former", &local, &[web]).await?;
    publish(&shop, "one").await?;
    store_at(&shop, files, "next", &local, &[web]).await?;
    reading(web, "one").await?;

    let Reader { container, .. } = Reader::on(web).await?;
    let reads_on = async || {
        let reader = Reader::of(web, container.clone()).await?;
        Ok((reader.versions() == ["one"]).ok_or_else(|| format!("the worker read {:?}", reader.versions()))?)
    };
    let failed = undisturbed(&reads_on, moving(&shop, &["--apply"]).within(WITHIN)).await?;
    assert!(!failed.status.success(), "a move after which no program starts: {failed:?}");
    assert_eq!((versions_at(files)?, mounts(web)?), ([1, 1], [2, 2]), "both places stay until somebody decides");

    undisturbed(&reads_on, moving(&shop, &["--withdraw", "--apply"]).text()).await?;
    assert_eq!((versions_at(files)?, mounts(web)?), ([1, 0], [1, 1]), "nothing of the copy is left");
    reads_on().await
}

#[tokio::test]
async fn a_move_cut_on_its_way_there_and_back_leaves_nothing_of_the_copy_on_any_machine() -> Outcome {
    let shop = Deployment::on("cut", ["files", "web", "edge"]).await?;
    let [files, web, edge] = &shop.machines;
    export_both(files)?;
    store_at(&shop, files, "former", &worker("true"), &[web]).await?;
    publish(&shop, "one").await?;
    store_at(&shop, files, "next", &worker("true"), &[web]).await?;

    let cut = async |machine: &Machine, fault: Fault, is_effect: fn(&Method, &Uri) -> bool, options: &[&str]| -> Outcome {
        let point = fault.at(0);
        let _interception = machine.intercept(&point, is_effect)?;
        match timeout(WITHIN, point.run(moving(&shop, options).output())).await? {
            None => Ok(()),
            Some(ended) => Err(format!("{options:?} ended before {point}: {:?}", ended?).into()),
        }
    };
    cut(web, Fault::CrashAfter, |method, uri| *method == Method::POST && uri.path().ends_with("/volumes/create"), &["--apply"]).await?;
    reading(web, "one").await?;
    store_at(&shop, files, "next", &worker("true"), &[web, edge]).await?;
    let early = moving(&shop, &["--withdraw"]).within(WITHIN).await?;
    assert!(!early.status.success(), "nothing leads a program back to a filesystem that its machine does not mount yet: {early:?}");
    shop.converge().await?;
    for machine in [web, edge] {
        reading(machine, "one").await?;
    }
    assert_eq!((mounts(web)?, mounts(edge)?), ([2, 2], [1, 1]), "the volume stands in both places on one machine, and the other has the copy alone");

    cut(edge, Fault::CrashBefore, |method, uri| *method == Method::DELETE && uri.path().contains("/volumes/"), &["--withdraw", "--apply"]).await?;
    assert_eq!((versions_at(files)?, mounts(edge)?), ([1, 1], [2, 2]), "the programs are back, and the copy is still there");
    moving(&shop, &["--withdraw", "--apply"]).text().await?;
    for machine in [web, edge] {
        reading(machine, "one").await?;
        assert_eq!(mounts(machine)?, [1, 1], "what {} has of the volume", machine.name());
    }
    assert_eq!(versions_at(files)?, [1, 0], "nothing of the copy is left");
    Ok(())
}
