use core::{assert_matches, error::Error, future::ready, slice, time::Duration};
use std::collections::BTreeSet;
use std::path::Path;

use futures::future::join;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::nebts;
use tokio::io::{AsyncReadExt, duplex};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana_certificates::{Authority, AuthorityError, Scope, SubjectName};
use zirbana_docker_tests::Outage;
use zirbana_machine::commands::shell;
use zirbana_volumes::handshake::{self, Identity, Role};
use zirbana_volumes::mounts::{self, Mount, Source};
use zirbana_volumes::{Authentication, Data, Dataset, Export, Host, MountRefusal, Network, Pause, Summary, Transport, Version, VolumeError, VolumeRefusal};

use super::machines::{Computer, Computers, DIRECTORY, MOUNTPOINT, Site, WITHIN, is_in_use, refusal};

// --- [VALUES] --------------------------------------------------------------------------

const VOLUME: Uuid = Uuid::from_u128(7);
const FIRST: Uuid = Uuid::from_u128(1);
const SECOND: Uuid = Uuid::from_u128(2);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn versions_that_two_machines_publish_at_once_stay_while_somebody_needs_them_and_come_back_from_an_archive() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "publisher", "reader"]).await?;
    let [publisher, reader] = &computers.share().await?;
    let now = Timestamp::UNIX_EPOCH;
    let publish = async |site: &Site, word: &str| {
        let (mut dataset, tree) = (site.create::<Dataset>(VOLUME, 0).await?, site.tree(word).await?);
        site.sh(r#"printf same >"$1/same""#, &[tree.path()]).await?;
        let version = dataset.publish(&tree, now).await?;
        assert_eq!(dataset.publish(&tree, now).await?, version, "unchanged files are the same version");
        Ok::<_, Box<dyn Error>>((dataset, version))
    };
    let (first, second) = Box::pin(join(publish(publisher, "first"), publish(reader, "second"))).await;
    let ((mut published, version), (mut seen, next)) = (first?, second?);
    assert_eq!(seen.read().await?.versions.keys().copied().collect::<BTreeSet<_>>(), [version, next].into(), "one of them created the volume, and the other took it up");
    let [former, present] = [seen.tree(version)?, seen.tree(next)?];
    assert_eq!((reader.entry(former.path()).await?.as_str(), reader.entry(present.path()).await?.as_str()), ("first", "second"));

    let mut archive = Vec::new();
    former.archive().await?.read_to_end(&mut archive).await?;
    let mounted = reader.while_mounted(former.path(), seen.retain(|id, _| *id == next, SignedDuration::ZERO, now)).await??;
    assert_eq!(mounted, BTreeSet::new(), "a program of this machine reads the first version, whatever the caller knows");
    let (day, after) = (SignedDuration::from_hours(24), |hours| now + SignedDuration::from_hours(hours));
    for (hours, is_needed) in [(600, false), (623, true), (624, false)] {
        assert_eq!(seen.retain(|id, _| is_needed || *id == next, day, after(hours)).await?, BTreeSet::new(), "its publication is {hours} hours past, and its last use is not");
    }
    seen.renew(version).await?;
    for (hours, expired) in [(648, BTreeSet::new()), (671, BTreeSet::new()), (672, [version].into())] {
        assert_eq!(seen.retain(|id, _| *id == next, day, after(hours)).await?, expired, "{hours} hours after its publication, when nobody has needed it since hour 648");
    }
    let [folders, named] = reader.folders().await?;
    assert_eq!((folders.len(), folders), (2, named), "the volume has the folder of the second version alone");

    published.unpack(version, archive.as_slice(), now).await?;
    seen.read().await?;
    assert_eq!((reader.entry(seen.tree(version)?.path()).await?.as_str(), reader.entry(seen.tree(next)?.path()).await?.as_str()), ("first", "second"));

    let (dataset, later) = Box::pin(publish(publisher, "third")).await?;
    let links = publisher.sh(r#"stat -c %h -- "$1/same""#, &[dataset.tree(later)?.path()]).await?;
    assert_eq!(links, "2", "a version links the file it has in common with the one before");
    Ok(())
}

#[tokio::test]
async fn a_capture_has_what_another_machine_wrote_and_a_restore_waits_until_its_programs_let_go() -> Result<(), Box<dyn Error>> {
    const PROGRAM_WRITES: &str = r#"exec 9>"$1/entry" && printf unsynced >&9 && printf 1 && exec cat"#;
    let computers = Computers::launch(["server", "writer"]).await?;
    let ([server, _], [writer]) = (&computers.all, &computers.share().await?);
    let mut data = writer.create::<Data>(VOLUME, 0).await?.at_server(&server.machine, Path::new(DIRECTORY));
    let present = data.path();
    let mut program = writer.machine.hold(shell(PROGRAM_WRITES).args([&present])).await?;
    assert_eq!(timeout(WITHIN, program.read_u8()).await??, b'1', "the program wrote and keeps its file open");
    let mut archive = Vec::new();
    data.capture::<VolumeError>(FIRST, Pause { writers: &[(&writer.machine, &writer.mount)], .. }, async { Ok(()) }).await?.archive().await?.read_to_end(&mut archive).await?;
    data.discard(FIRST).await?;
    drop(program);

    writer.write(&present, "later").await?;
    data.stage(SECOND, archive.as_slice()).await?;
    let (uses, refused) = writer.while_mounted(&present, Box::pin(async { (data.uses().await, data.install(SECOND).await) })).await?;
    assert!(!uses?.iter().any(|held| held.program.is_empty()) && is_in_use(&refused), "a caller learns which programs have the files: {refused:?}");
    let installed = data.install(SECOND).await?;
    let former = data.former(SECOND).ok_or("the former files are gone")?;
    assert_eq!((data.install(SECOND).await?, &former), (installed.clone(), &present), "a repeated call installs nothing else");
    assert_eq!((writer.entry(&installed).await?.as_str(), writer.entry(&former).await?.as_str()), ("unsynced", "later"));
    data.discard(SECOND).await?;
    let [folders, named] = writer.folders_on(&server.machine, Path::new(DIRECTORY)).await?;
    assert_eq!((folders.len(), folders), (3, named), "the copy stays for the next capture");
    Ok(())
}

#[tokio::test]
async fn a_machine_that_lost_its_lock_in_an_outage_deletes_nothing_when_it_returns() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "former", "successor"]).await?;
    let [server, former, _] = &computers.all;
    server.shorten_lease()?;
    let [cut_off, standing] = &computers.share().await?;
    let present = standing.create::<Data>(VOLUME, 1).await?.path();
    standing.write(&present, "kept").await?;
    let (locked, returned) = (Notify::new(), Notify::new());
    let late = async |_: Option<u32>| {
        locked.notify_one();
        returned.notified().await;
        Ok::<_, VolumeError>(())
    };
    let taking_over = async {
        locked.notified().await;
        let outage = former.system.interrupt(Outage::Partition(vec![server.system.address.into()]))?;
        let assigned = standing.open::<Data>(VOLUME).await?.change_owner(&2).await;
        outage.end()?;
        returned.notify_one();
        assigned.map_err(Box::<dyn Error>::from)
    };
    let (refused, assigned) = timeout(WITHIN, Box::pin(join(cut_off.mount.remove(&cut_off.machine, VOLUME, late), taking_over))).await?;
    assigned?;
    assert_eq!(refusal(refused), Ok(VolumeRefusal::Superseded));
    let owned = Some((Some(2), None));
    assert_eq!((standing.record(VOLUME).await?, cut_off.record(VOLUME).await?), (owned.clone(), owned), "the owner of the successor stays, for both of them");
    assert_eq!(standing.entry(&present).await?, "kept");
    Ok(())
}

#[tokio::test]
async fn a_removal_refuses_a_volume_that_another_machine_fills_and_takes_everything_afterwards() -> Result<(), Box<dyn Error>> {
    const FILLS: &str = r#"until test "$(ls "$1" | wc -l)" = 2; do sleep 0.1; done"#;
    let computers = Computers::launch(["server", "writer", "remover"]).await?;
    let ([server, ..], [writer, remover]) = (&computers.all, &computers.share().await?);
    let mut data = writer.create::<Data>(VOLUME, 0).await?;
    let directory = Path::new(DIRECTORY).join(".volumes").join(VOLUME.to_string());
    let (input, archive) = duplex(64);
    let interfering = async {
        server.machine.exec(shell(FILLS).args([&directory])).await?;
        let refused = remover.remove(VOLUME).await;
        drop(input);
        Ok::<_, Box<dyn Error>>(refused)
    };
    let (staged, refused) = timeout(WITHIN, Box::pin(join(data.stage(FIRST, archive), interfering))).await?;
    assert_matches!((staged, refusal(refused?)), (Err(VolumeError::Machine(_)), Ok(VolumeRefusal::Busy)), "an archive that ends early restores nothing");
    remover.remove(VOLUME).await?;
    assert_eq!(refusal(data.empty(SECOND).await), Ok(VolumeRefusal::Vacant));
    let left = server.sh(&format!("find {DIRECTORY}/.volumes -mindepth 1 ! -name '.nfs*' -printf '%P %s'"))?;
    assert_eq!(left, format!("{VOLUME}.lock 0"), "nothing but the empty lock is left, and the late call made nothing again");
    Ok(())
}

#[tokio::test]
async fn a_program_starts_on_the_machine_that_has_the_volume_and_nobody_takes_it_away_meanwhile() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "holder", "other"]).await?;
    let [holder, other] = &computers.share().await?;
    let mut data = holder.create::<Data>(VOLUME, 0).await?;
    let asks = async |site: &Site| site.mount.while_assigned(&site.machine, VOLUME, WITHIN, ready(())).await;
    assert_eq!(asks(holder).await?, None, "nobody has it yet");
    data.assign().await?;
    assert_eq!((asks(holder).await?, asks(other).await?), (Some(()), None), "one of both machines has the volume");

    let (started, ended) = (Notify::new(), Notify::new());
    let starting = async {
        started.notify_one();
        ended.notified().await;
        Instant::now()
    };
    let taking = async {
        started.notified().await;
        let taken = async {
            other.open::<Data>(VOLUME).await?.unassign().await?;
            Ok::<_, Box<dyn Error>>(Instant::now())
        };
        let ending = async {
            let beside = asks(holder).await;
            ended.notify_one();
            beside
        };
        join(taken, ending).await
    };
    let (start, (taken, reader)) = timeout(WITHIN, Box::pin(join(holder.mount.while_assigned(&holder.machine, VOLUME, WITHIN, starting), taking))).await?;
    assert_eq!(reader?, Some(()), "a start keeps no other reader out");
    let (start, taken) = (start?.ok_or("the machine that has the volume did not start")?, taken?);
    assert!(start <= taken, "the volume changed its machine during a start");
    assert_eq!(asks(holder).await?, None, "nobody has it now");
    Ok(())
}

#[tokio::test]
async fn a_capture_without_clones_pauses_for_a_look_alone_and_nobody_when_that_takes_too_long() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "writer", "archivist"]).await?;
    let [writer, archivist] = &computers.share().await?;
    let source = writer.create::<Data>(VOLUME, 0).await?.path();
    let mut data = archivist.open::<Data>(VOLUME).await?;
    writer.sh(r#"cd -- "$1" && printf first >log && touch former"#, &[&source]).await?;
    let pause = Pause { writers: &[(&writer.machine, &writer.mount)], .. };
    let refused = data.capture::<Box<dyn Error>>(FIRST, Pause { limit: Duration::ZERO, ..pause }, async { Err("nobody may stop for this".into()) }).await;
    assert_matches!(refused.err().and_then(|failure| failure.downcast::<VolumeError>().ok()).as_deref(), Some(VolumeError::Volume { refusal: VolumeRefusal::Slow { look: Some(_), .. }, .. }));

    let pausing = async { writer.sh(r#"cd -- "$1" && printf second >>log && mv former renamed && touch new"#, &[&source]).await.map(drop).map_err(VolumeError::from) };
    let captured = data.capture(FIRST, pause, pausing).await?;
    writer.sh(r#"printf third >>"$1/log""#, &[&source]).await?;
    let mut archive = Vec::new();
    captured.archive().await?.read_to_end(&mut archive).await?;
    data.discard(FIRST).await?;
    let summary = Summary::read(archive.as_slice())?;
    assert_eq!((summary.files, summary.bytes), (3, 11), "it has what was written right before the pause, and nothing from after it");
    let [folders, named] = archivist.folders().await?;
    assert_eq!((data.contents.captures.len(), folders.len(), folders), (0, 3, named), "the copy stands for the next one");
    Ok(())
}

#[tokio::test]
async fn a_machine_says_that_its_server_is_silent_ends_a_start_leaves_and_can_come_back() -> Result<(), Box<dyn Error>> {
    const SILENCE: Duration = Duration::from_secs(15);
    let computers = Computers::launch(["server", "client"]).await?;
    let ([server, computer], [client]) = (&computers.all, &computers.share().await?);
    client.create::<Data>(VOLUME, 0).await?.assign().await?;
    let outage = server.system.interrupt(Outage::Partition(vec![computers.network.subnet()]))?;
    let began = Instant::now();
    let observed = client.mount.observe(&client.machine).await?.filesystem;
    let start = client.mount.while_assigned(&client.machine, VOLUME, SILENCE, ready(())).await;
    mounts::release(&client.machine, slice::from_ref(&client.mount), SILENCE).await.map_err(|failures| failures.first().to_string())?;
    let took = began.elapsed();
    let left = client.sh("grep -c nfs4 /proc/mounts || :; ls /etc/systemd/system/*mnt-shared* 2>/dev/null || :", &[]).await?;
    outage.end()?;
    assert_eq!((observed.err(), start.is_err(), left.as_str()), (Some(MountRefusal::Unresponsive), true, "0"), "{start:?}");
    assert!(took < 6 * SILENCE, "it left after {took:?}");
    let Source::Nfs(export) = &client.mount.source else { return Err("the mount is no export".into()) };
    let again = computer.share(export.clone()).await?;
    assert_matches!(again.mount.observe(&again.machine).await?, mounts::Observation { filesystem: Ok(_), persists: true });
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
    handshake::reconcile(&server.machine, Role::Server, [(FIRST, Some(&identity(server)?))], WITHIN).await?;
    server.sh(&format!("echo '{DIRECTORY} *(rw,no_root_squash,no_subtree_check,xprtsec=none:mtls)' >/etc/exports && systemctl start nfs-server && exportfs -ra"))?;
    let export = |transport| Export { host: Host::Ipv4(server.system.address), path: DIRECTORY.to_owned(), version: Version::V4_2, transport, .. };
    let encrypted = Transport::Rpc { authentication: Authentication::Mutual, authority: Some(authority.certificate().to_owned()) };
    let plain = export(Transport::Plain { network: Network::Open });
    let missing = Export { path: "/mnt/disk/missing".to_owned(), ..plain.clone() };
    assert!(client.share(missing).await.is_err(), "the server has no such directory");
    client.share(plain).await?;
    let refused = Mount::share(&client.machine, Path::new("/mnt/encrypted"), export(encrypted), Some(&identity(client)?), WITHIN).await;
    assert_matches!(refused, Err(VolumeError::Mount { refusal: MountRefusal::OtherTransport { expected: Some(Authentication::Mutual), holder: Some(holder) }, .. }) if holder == Path::new(MOUNTPOINT));
    assert_eq!(client.sh("grep nfs4 /proc/mounts | cut -d ' ' -f 2")?, MOUNTPOINT, "the refused mount is gone, and the other one stays");
    Ok(())
}

#[tokio::test]
async fn a_move_to_a_share_that_keeps_no_extended_attributes_brings_the_files_and_says_what_is_missing() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "mover"]).await?;
    let [server, mover] = &computers.all;
    server.format("disk").await?;
    server.sh(&format!("echo '{DIRECTORY} *(rw,no_root_squash,no_subtree_check)' >/etc/exports && systemctl start nfs-server && exportfs -ra"))?;
    mover.machine.ensure_program("setfattr", "attr", WITHIN).await?;
    mover.sh("mkdir /source && printf first >/source/entry && setfattr -n user.team -v media /source/entry")?;
    let transport = Transport::Plain { network: Network::Open };
    let share = mover.share(Export { host: Host::Ipv4(server.system.address), path: DIRECTORY.to_owned(), version: Version::V4_1, transport, .. }).await?;
    let mut data = share.create::<Data>(VOLUME, 0).await?;
    let remarks = data.copy(FIRST, Path::new("/source"), Pause { writers: &[], .. }, ready(Ok::<_, VolumeError>(()))).await?;
    assert!(remarks.contains("extended attributes"), "NFS 4.1 has none, as at Amazon EFS: {remarks}");
    assert_eq!(share.entry(&data.install(FIRST).await?).await?, "first");
    Ok(())
}
