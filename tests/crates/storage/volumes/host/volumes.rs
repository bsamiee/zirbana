use core::future::{pending, ready};
use core::{assert_matches, error::Error, slice, time::Duration};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::future::join;
use futures::stream::{self, StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::nebts;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, duplex};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana_certificates::{Authority, AuthorityError, Scope, SubjectName};
use zirbana_docker_tests::Outage;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_volumes::catalog::{Catalog, Entry, OwnedEntry, Volume};
use zirbana_volumes::handshake::{self, Identity, Role};
use zirbana_volumes::mounts::{self, Mount};
use zirbana_volumes::server::{self, Access, Client, Exports, Security};
use zirbana_volumes::{Authentication, Contents, Export, Host, Look, MountRefusal, Network, Permissions, Summary, Transport, Tree, Version, VolumeError, VolumeRefusal, Writers};

use super::machines::{Computer, Computers, MOUNTPOINT, WITHIN};

// --- [FIXTURES] ------------------------------------------------------------------------

const DIRECTORY: &str = "/mnt/disk/files";

const VOLUME: Uuid = Uuid::from_u128(7);

async fn mount(client: &Computer, path: &str, export: Export, identity: Option<&Identity>) -> Result<Mount, VolumeError> {
    Mount::share(&client.machine, Path::new(path), export, identity, WITHIN).await.map(|(mount, _)| mount)
}

async fn share<const COUNT: usize>(server: &Computer, clients: [&Computer; COUNT]) -> Result<[Mount; COUNT], Box<dyn Error>> {
    let host = Host::Ipv4(server.system.address);
    let admitted = clients.iter().map(|client| (client.address(), Client { host: host.clone(), access: Access { write: true, root: true } })).collect();
    let exports = Exports { directories: [(DIRECTORY.into(), admitted)].into(), security: Security::Plain(Network::Open) };
    server.format("disk").await?;
    server::reconcile(&server.machine, [(Uuid::from_u128(1), Some(&exports))], WITHIN).await?;
    let mounting = stream::iter(clients).then(async |client| {
        let export = exports.export(Path::new(DIRECTORY), client.address()).ok_or("the client is not admitted")?;
        Ok::<_, Box<dyn Error>>(mount(client, MOUNTPOINT, export, None).await?)
    });
    Ok(mounting.try_collect::<Vec<_>>().await?.try_into().map_err(|_| "a mount is missing")?)
}

async fn open(mount: &Mount, computer: &Computer, name: &str, contents: Contents) -> Result<Volume, Box<dyn Error>> {
    let permissions = Permissions { owner: Some("1000:1000".parse()?), mode: Some(0o750) };
    let opening = async |catalog: Catalog<u32>| match catalog.entry(name).await? {
        Entry::Vacant(entry) => entry.create(VOLUME, contents, &permissions, 0).await,
        entry => entry.owned().map(OwnedEntry::volume),
    };
    Ok(mount.catalog::<_, _, VolumeError>(&computer.machine, opening).await?)
}

async fn assign(catalog: Catalog<u32>, name: &str, owner: u32) -> Result<Volume, VolumeError> { catalog.entry(name).await?.owned()?.assign(owner).await }

fn folders(server: &Computer) -> io::Result<String> { server.sh(&format!("find {DIRECTORY}/.volumes/{VOLUME} -mindepth 1 -maxdepth 1 -type d | wc -l")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn two_machines_go_forward_and_back_between_versions_and_a_restore_brings_an_expired_one_back() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "publisher", "reader"]).await?;
    let [server, publisher, reader] = &computers.all;
    let mounts = share(server, [publisher, reader]).await?;
    let (Volume::Versions(published), Volume::Versions(read)) = (open(&mounts[0], publisher, "dataset", Contents::Versions).await?, open(&mounts[1], reader, "dataset", Contents::Versions).await?)
    else {
        return Err("the volume holds no versions".into());
    };
    let (folder, now) = (TempDir::new()?, Timestamp::UNIX_EPOCH);
    let source = Tree::new(Machine::LOCAL, folder.path());
    fs_err::write(folder.path().join("same"), "same")?;
    fs_err::write(folder.path().join("words"), "first")?;
    let first = published.publish(&source, now).await?;
    assert_eq!(published.publish(&source, now).await?, first, "unchanged files are the same version");
    fs_err::write(folder.path().join("words"), "second")?;
    published.permit(&Permissions { owner: Some("1000:1000".parse()?), mode: Some(0o700) }).await?;
    let second = published.publish(&source, now + SignedDuration::from_secs(1)).await?;

    let words = async |version| Ok::<_, Box<dyn Error>>(reader.sh(&format!("cat {}/words", read.tree(version).await?.path().display()))?);
    assert_eq!((read.list().await?.into_keys().collect::<BTreeSet<_>>(), words(first).await?, words(second).await?), ([first, second].into(), "first".to_owned(), "second".to_owned()));
    let shared = reader.sh(&format!("stat -c '%h %u:%g' {}/same", read.tree(second).await?.path().display()))?;
    assert_eq!(shared, "2 1000:1000", "both versions share the file that did not change, whatever the mode of their folders");

    let mut archive = Vec::new();
    read.capture(first).await?.read().await?.read_to_end(&mut archive).await?;
    reader.sh(&format!("mkdir /program && mount --bind {} /program", read.tree(first).await?.path().display()))?;
    let retained = read.retain(|id, _| *id == second, SignedDuration::ZERO, now).await?;
    assert_eq!(retained.expired, BTreeSet::new(), "a program of this machine reads the first version, whatever the caller knows");
    reader.sh("umount /program")?;
    let before = folders(server)?;
    let (day, later) = (SignedDuration::from_hours(24), now + SignedDuration::from_hours(24));
    read.retain(|id, _| *id == second, day, now).await?;
    read.renew(first).await?;
    assert_eq!(read.retain(|id, _| *id == second, day, later).await?.expired, BTreeSet::new(), "somebody took the first version right before its time ended");
    assert_eq!(read.retain(|id, _| *id == second, SignedDuration::ZERO, later).await?.expired, [first].into());
    assert_eq!((before.as_str(), folders(server)?.as_str()), ("2", "1"), "the files of the expired version are gone, those of the second one stay");

    let restoration = published.restoration(Uuid::from_u128(1));
    assert_eq!(restoration.stage(archive.as_slice()).await?, first, "the archive holds the version it was made of");
    assert_eq!(restoration.install(now).await?, first);
    restoration.discard().await?;
    assert_eq!((words(first).await?, words(second).await?), ("first".to_owned(), "second".to_owned()));
    Ok(())
}

#[tokio::test]
async fn a_capture_has_what_another_machine_wrote_and_a_restore_waits_until_its_programs_let_go() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &str = r#"exec 9>"$1/entry" && printf unsynced >&9 && printf 1 && exec cat"#;
    let computers = Computers::launch(["server", "writer"]).await?;
    let [server, writer] = &computers.all;
    let [mount] = share(server, [writer]).await?;
    let Volume::Data(data) = open(&mount, writer, "uploads", Contents::Data).await? else { return Err("the volume holds no data".into()) };
    let mut program = writer.machine.hold(shell(PROGRAM).args([data.path()])).await?;
    assert_eq!(timeout(WITHIN, program.read_u8()).await??, b'1', "the program wrote and keeps its file open");
    let mut archive = Vec::new();
    let snapshots = data.snapshots().at_server(&server.machine, Path::new(DIRECTORY));
    let capture = snapshots.capture::<VolumeError>(Uuid::from_u128(1), &[(&writer.machine, &mount)], WITHIN, WITHIN, async { Ok(()) }).await?;
    capture.read().await?.read_to_end(&mut archive).await?;
    capture.discard().await?;
    drop(program);
    writer.sh(&format!("printf later >{}/entry", data.path().display()))?;

    let restoration = data.restoration(Uuid::from_u128(2));
    restoration.stage(archive.as_slice()).await?;
    writer.sh(&format!("mkdir /program && mount --bind {} /program", data.path().display()))?;
    assert_matches!(restoration.install().await, Err(VolumeError::InUse { mounts, .. }) if mounts.contains(Path::new("/program")));
    writer.sh("umount /program")?;
    let restored = restoration.install().await?;
    let former = restoration.former().await?.ok_or("the former files are gone")?;
    let read = |path: &Path| writer.sh(&format!("cat {}/entry", path.display()));
    assert_eq!((restoration.install().await?.path(), former.as_path()), (restored.path(), data.path().as_path()), "a repeated call installs nothing else");
    assert_eq!((read(&restored.path())?, read(&former)?), ("unsynced".to_owned(), "later".to_owned()));
    restoration.discard().await?;
    assert_eq!(folders(server)?, "2", "the copy stays for the next capture");
    Ok(())
}

#[tokio::test]
async fn owners_changed_from_two_machines_at_once_are_all_counted() -> Result<(), Box<dyn Error>> {
    const CHANGES: u32 = 5;
    const NAME: &str = "counted";
    let computers = Computers::launch(["server", "first", "second"]).await?;
    let [server, first, second] = &computers.all;
    let [one, other] = share(server, [first, second]).await?;
    open(&one, first, NAME, Contents::Data).await?;
    let count = async |mount: &Mount, computer: &Computer| {
        for _ in 0..CHANGES {
            let raising = async |catalog: Catalog<u32>| {
                let next = catalog.owner(NAME).copied().unwrap_or_default() + 1;
                assign(catalog, NAME, next).await
            };
            mount.catalog::<_, _, VolumeError>(&computer.machine, raising).await?;
        }
        Ok::<_, VolumeError>(())
    };
    let (left, right) = Box::pin(join(count(&one, first), count(&other, second))).await;
    left.and(right)?;
    let owner = other.catalog::<_, _, VolumeError>(&second.machine, async |catalog: Catalog<u32>| Ok(catalog.owner(NAME).copied())).await?;
    assert_eq!(owner, Some(2 * CHANGES));
    Ok(())
}

#[tokio::test]
async fn a_machine_that_lost_its_lock_in_an_outage_changes_nothing_when_it_returns() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "former", "successor"]).await?;
    let [server, former, successor] = &computers.all;
    server.sh(r"mkdir -p /etc/nfs.conf.d && printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf")?;
    let [cut_off, standing] = share(server, [former, successor]).await?;
    open(&standing, successor, "uploads", Contents::Data).await?;
    let (locked, returned) = (Notify::new(), Notify::new());
    let late = async |catalog: Catalog<u32>| {
        locked.notify_one();
        returned.notified().await;
        assign(catalog, "uploads", 1).await
    };
    let taking_over = async {
        locked.notified().await;
        let outage = former.system.interrupt(Outage::Partition(vec![server.system.address.into()]))?;
        let assigned = standing.catalog::<_, _, VolumeError>(&successor.machine, async |catalog: Catalog<u32>| assign(catalog, "uploads", 2).await).await;
        outage.end()?;
        returned.notify_one();
        assigned.map_err(Box::<dyn Error>::from)
    };
    let (refused, assigned) = timeout(WITHIN, Box::pin(join(cut_off.catalog::<_, _, VolumeError>(&former.machine, late), taking_over))).await?;
    assigned?;
    assert_matches!(refused, Err(VolumeError::Superseded { .. }));
    let owner = async |mount: &Mount, computer: &Computer| mount.catalog::<_, _, VolumeError>(&computer.machine, async |catalog: Catalog<u32>| Ok(catalog.owner("uploads").copied())).await;
    assert_eq!((owner(&standing, successor).await?, owner(&cut_off, former).await?), (Some(2), Some(2)), "the owner of the successor stays, for both of them");
    Ok(())
}

#[tokio::test]
async fn a_removal_refuses_a_volume_that_another_machine_fills_and_takes_everything_afterwards() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "writer", "remover"]).await?;
    let [server, writer, remover] = &computers.all;
    let [writing, removing] = share(server, [writer, remover]).await?;
    let Volume::Data(data) = open(&writing, writer, "uploads", Contents::Data).await? else { return Err("the volume holds no data".into()) };
    let remove = async || removing.catalog::<_, _, VolumeError>(&remover.machine, async |catalog: Catalog<u32>| catalog.entry("uploads").await?.removal().await?.run().await).await;
    let (input, archive) = duplex(64);
    let restoration = data.restoration(Uuid::from_u128(2));
    let interfering = async {
        server.machine.exec(shell(r#"until test "$(find "$1" -mindepth 1 -maxdepth 1 -type d | wc -l)" = 2; do sleep 0.1; done"#).args([format!("{DIRECTORY}/.volumes/{VOLUME}")])).await?;
        let refused = remove().await;
        drop(input);
        Ok::<_, Box<dyn Error>>(refused)
    };
    let (staged, refused) = timeout(WITHIN, Box::pin(join(restoration.stage(archive), interfering))).await?;
    assert_matches!((staged, refused?), (Err(VolumeError::Machine(_)), Err(VolumeError::Busy { .. })), "an archive that ends early restores nothing");
    remove().await?;
    assert_matches!(data.empty().await, Err(VolumeError::Volume { refusal: VolumeRefusal::Missing, .. }));
    assert_eq!(server.sh(&format!("find {DIRECTORY}/.volumes -mindepth 1 -type d"))?, "", "nothing of the volume is left, and the late call made nothing again");
    Ok(())
}

#[tokio::test]
async fn a_program_starts_on_the_machine_that_has_the_volume_and_nobody_takes_it_away_meanwhile() -> Result<(), Box<dyn Error>> {
    const SILENCE: Duration = Duration::from_secs(15);
    let computers = Computers::launch(["server", "holder", "other"]).await?;
    let [server, holder, other] = &computers.all;
    let [held, beside] = share(server, [holder, other]).await?;
    let Volume::Data(data) = open(&held, holder, "uploads", Contents::Data).await? else { return Err("the volume holds no data".into()) };
    let Volume::Data(seen) = open(&beside, other, "uploads", Contents::Data).await? else { return Err("the volume holds no data".into()) };
    let asks = async |mount: &Mount, computer: &Computer| mount.while_assigned(&computer.machine, VOLUME, WITHIN, ready(())).await;
    assert_eq!(asks(&held, holder).await?, None, "nobody has it yet");
    data.assign().await?;
    assert_eq!((asks(&held, holder).await?, asks(&beside, other).await?), (Some(()), None), "one of both machines has the volume");

    let (started, ended) = (Notify::new(), Notify::new());
    let starting = async {
        started.notify_one();
        ended.notified().await;
        Instant::now()
    };
    let taking = async {
        started.notified().await;
        let taken = async {
            seen.unassign().await?;
            Ok::<_, VolumeError>(Instant::now())
        };
        let ending = async {
            let beside = asks(&held, holder).await;
            ended.notify_one();
            beside
        };
        join(taken, ending).await
    };
    let (start, (taken, reader)) = timeout(WITHIN, Box::pin(join(held.while_assigned(&holder.machine, VOLUME, WITHIN, starting), taking))).await?;
    assert_eq!(reader?, Some(()), "a start keeps no other reader out");
    let (start, taken) = (start?.ok_or("the machine that has the volume did not start")?, taken?);
    assert!(start <= taken, "the volume changed its machine during a start");
    assert_eq!(asks(&held, holder).await?, None, "nobody has it now");

    data.assign().await?;
    let late = held.while_assigned(&holder.machine, VOLUME, Duration::from_secs(5), pending::<()>()).await;
    assert_matches!(late, Err(failure) if failure.kind() == ErrorKind::TimedOut);
    let outage = server.system.interrupt(Outage::Partition(vec![computers.network.subnet()]))?;
    let started = Instant::now();
    let silent = held.while_assigned(&holder.machine, VOLUME, SILENCE, ready(())).await;
    let elapsed = started.elapsed();
    outage.end()?;
    assert_eq!((silent.is_err(), elapsed < 2 * SILENCE), (true, true), "{silent:?} after {elapsed:?}");
    Ok(())
}

#[tokio::test]
async fn the_last_copy_has_what_another_machine_changed_since_the_one_before() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "writer", "mover"]).await?;
    let [server, writer, mover] = &computers.all;
    let [writing, moving] = share(server, [writer, mover]).await?;
    let (Volume::Data(written), Volume::Data(source)) = (open(&writing, writer, "uploads", Contents::Data).await?, open(&moving, mover, "uploads", Contents::Data).await?) else {
        return Err("the volume holds no data".into());
    };
    let creating = async |catalog: Catalog<u32>| match catalog.entry("moved").await? {
        Entry::Vacant(entry) => entry.create(Uuid::from_u128(8), Contents::Data, &Permissions { .. }, 0).await,
        entry => entry.owned().map(OwnedEntry::volume),
    };
    let Volume::Data(target) = moving.catalog::<_, _, VolumeError>(&mover.machine, creating).await? else { return Err("the volume holds no data".into()) };
    let write = |script: &str| writer.sh(&format!("cd {} && {script}", written.path().display()));
    let restoration = target.restoration(Uuid::from_u128(9));
    write("printf first >log && touch former")?;
    restoration.copy(&source.path(), Writers::Running, WITHIN).await?;
    write("printf second >>log && mv former renamed && touch new")?;
    restoration.copy(&source.path(), Writers::Stopped(&[(&writer.machine, &writing)]), WITHIN).await?;
    let moved = restoration.install().await?;
    assert_eq!(mover.sh(&format!("cd {} && cat log && ls", moved.path().display()))?, "firstsecondlog\nnew\nrenamed", "the mover had just looked at the files");
    Ok(())
}

#[tokio::test]
async fn a_capture_without_clones_pauses_for_a_look_alone_and_nobody_when_that_takes_too_long() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "writer", "archivist"]).await?;
    let [server, writer, archivist] = &computers.all;
    let [writing, reading] = share(server, [writer, archivist]).await?;
    let (Volume::Data(written), Volume::Data(data)) = (open(&writing, writer, "uploads", Contents::Data).await?, open(&reading, archivist, "uploads", Contents::Data).await?) else {
        return Err("the volume holds no data".into());
    };
    let write = |script: &str| writer.sh(&format!("cd {} && {script}", written.path().display()));
    write("printf first >log")?;
    let (snapshots, writers) = (data.snapshots(), [(&writer.machine, &writing)]);
    let refused = snapshots.capture::<Box<dyn Error>>(Uuid::from_u128(1), &writers, Duration::ZERO, WITHIN, async { Err("nobody may stop for this".into()) }).await;
    assert_matches!(refused.err().and_then(|failure| failure.downcast::<VolumeError>().ok()).as_deref(), Some(VolumeError::Slow { look: Some(Look { files: 1, .. }), .. }));

    let pausing = async { write("printf second >>log && touch new").map(drop).map_err(Box::<dyn Error>::from) };
    let capture = snapshots.capture(Uuid::from_u128(1), &writers, WITHIN, WITHIN, pausing).await?;
    write("printf third >>log")?;
    let mut archive = Vec::new();
    capture.read().await?.read_to_end(&mut archive).await?;
    capture.discard().await?;
    let summary = Summary::read(archive.as_slice())?;
    assert_eq!((summary.files, summary.bytes), (2, 11), "it has what was written right before the pause, and nothing from after it");
    assert_eq!((snapshots.list().await?.len(), folders(server)?.as_str()), (0, "2"), "the copy stands for the next one");
    Ok(())
}

#[tokio::test]
async fn a_machine_leaves_a_server_that_does_not_answer_and_can_come_back() -> Result<(), Box<dyn Error>> {
    const SILENCE: Duration = Duration::from_secs(15);
    let computers = Computers::launch(["server", "client"]).await?;
    let [server, client] = &computers.all;
    let [mount] = share(server, [client]).await?;
    let outage = server.system.interrupt(Outage::Partition(vec![computers.network.subnet()]))?;
    let started = Instant::now();
    mounts::release(&client.machine, slice::from_ref(&mount), SILENCE).await.map_err(|failures| failures.first().to_string())?;
    let elapsed = started.elapsed();
    let left = client.sh("grep -c nfs4 /proc/mounts || :; ls /etc/systemd/system/*mnt-shared* 2>/dev/null || :")?;
    outage.end()?;
    assert_eq!((left.as_str(), elapsed < 4 * SILENCE), ("0", true), "left after {elapsed:?}");
    let mounts::Source::Nfs(export) = mount.source else { return Err("the mount is no export".into()) };
    let again = self::mount(client, MOUNTPOINT, export, None).await?;
    assert_matches!(again.observe(&client.machine).await?, mounts::Observation { filesystem: Ok(_), encryption: None, persists: true });
    Ok(())
}

#[tokio::test]
async fn a_mount_that_would_travel_in_the_clear_is_refused_with_the_one_that_has_the_connection() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "client"]).await?;
    let [server, client] = &computers.all;
    let validity = Timestamp::now() - Duration::from_mins(5)..=Timestamp::now() + Duration::from_hours(1);
    let authority = Authority::new("files", nebts![Scope::Range(computers.network.subnet().into())], &validity)?;
    let identity = |computer: &Computer| {
        Ok::<_, AuthorityError>(Identity { certificate: authority.issue(&nebts![SubjectName::Ip(computer.address())], &validity)?, authorities: authority.certificate().to_owned() })
    };
    server.format("disk").await?;
    handshake::reconcile(&server.machine, Role::Server, Uuid::from_u128(1), Some(&identity(server)?), WITHIN).await?;
    server.sh(&format!("echo '{DIRECTORY} *(rw,no_root_squash,no_subtree_check,xprtsec=none:mtls)' >/etc/exports && systemctl start nfs-server && exportfs -ra"))?;
    let export = |transport| Export { host: Host::Ipv4(server.system.address), path: DIRECTORY.to_owned(), version: Version::V4_2, transport, .. };
    let encrypted = Transport::Rpc { authentication: Authentication::Mutual, authority: Some(authority.certificate().to_owned()) };
    mount(client, MOUNTPOINT, export(Transport::Plain { network: Network::Open }), None).await?;
    let refused = mount(client, "/mnt/encrypted", export(encrypted), Some(&identity(client)?)).await;
    assert_matches!(refused, Err(VolumeError::Mount { refusal: MountRefusal::OtherTransport { expected: Some(Authentication::Mutual), holder: Some(holder) }, .. }) if holder == Path::new(MOUNTPOINT));
    assert_eq!(client.sh("grep nfs4 /proc/mounts | cut -d ' ' -f 2")?, MOUNTPOINT, "the refused mount is gone, and the other one stays");
    Ok(())
}
