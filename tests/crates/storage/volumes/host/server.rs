use core::net::{IpAddr, Ipv4Addr};
use core::{assert_matches, error::Error, iter, time::Duration};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_certificates::{Authority, AuthorityError, Scope, SubjectName};
use zirbana_docker_tests::Outage;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Duplex, Machine};
use zirbana_ssh_tests::Container;
use zirbana_volumes::handshake::{self, Identity, Role};
use zirbana_volumes::server::{self, Access, Exports, Presence, State};
use zirbana_volumes::{Export, HandshakeError, Network, Obstacle, ServerError, Transport};

use super::machines::{Computer, Computers, DIRECTORY, MOUNTPOINT, WITHIN, export, exports, losing_power};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);
const NEIGHBOR: Uuid = Uuid::from_u128(2);

const OWN: &str = "/mnt/first/files";
const BESIDE: &str = "/mnt/second/files";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn locking(client: &Computer, file: &str) -> Result<Box<dyn Duplex>, Box<dyn Error>> {
    const WRITER: &str = r#"
        exec 9<>"$1/$2"
        flock 9 && printf 1 && read -r text || exit
        printf %s "$text" >&9 && sync --data "$1/$2" && printf 1"#;
    let mut program = client.machine.hold(shell(WRITER).args([MOUNTPOINT, file])).await?;
    assert_eq!(program.read_u8().await?, b'1', "the program has its lock");
    Ok(Box::new(program))
}

async fn writes(program: &mut Box<dyn Duplex>, text: &str) -> Result<bool, Box<dyn Error>> {
    program.write_all(format!("{text}\n").as_bytes()).await?;
    Ok(timeout(WITHIN, program.read_u8()).await?.is_ok_and(|sign| sign == b'1'))
}

async fn takes_lock(client: &Computer, file: &str) -> Result<bool, Box<dyn Error>> {
    let output = client.machine.run(shell(r#"exec 9<>"$1/$2" && exec timeout 60 flock --nonblock 9"#).args([MOUNTPOINT, file])).await?;
    Ok(output.success("flock").is_ok())
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn two_owners_and_a_lock() -> Result<(Computers<2>, [Exports; 2], Box<dyn Duplex>), Box<dyn Error>> {
    let computers = Computers::launch(["server", "client"]).await?;
    let [server, client] = &computers.all;
    let declared = [OWN, BESIDE].map(|directory| exports(directory, [client]));
    server.shorten_lease()?;
    server.format("first").await?;
    server.format("second").await?;
    for (owner, exports) in iter::zip([OWNER, NEIGHBOR], &declared) {
        server::reconcile(&server.machine, [(owner, Some(exports))], WITHIN).await?;
    }
    let [_, beside] = &declared;
    client.mount(&export(beside, BESIDE, server.system.address)?).await?;
    let program = locking(client, "file").await?;
    Ok((computers, declared, program))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_disk_of_a_machine_without_power(&["left"], true)]
#[case::two_disks_that_leave_in_one_call(&["left", "right"], false)]
#[tokio::test]
async fn programs_keep_their_files_and_locks_when_another_machine_takes_over(#[case] disks: &[&str], #[case] loses_power: bool) -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["former", "successor", "first", "second"]).await?;
    let ([former, successor, clients @ ..], address) = (&computers.all, computers.service_address()?);
    let move_address = |computer: &Computer, change: &str| computer.sh(&format!("ip address {change} {address}/{} dev eth0", computers.network.subnet().prefix_len()));
    let serve = |(owner, disk)| {
        let directory = format!("/mnt/{disk}/files");
        (owner, exports(&directory, clients), directory)
    };
    let served = iter::zip([OWNER, NEIGHBOR], disks).map(serve).collect::<Vec<_>>();
    let owners = || served.iter().map(|(owner, exports, _)| (*owner, Some(exports)));
    former.shorten_lease()?;
    successor.shorten_lease()?;
    for disk in disks {
        former.format(disk).await?;
    }
    move_address(former, "add")?;
    for owner in owners() {
        server::reconcile(&former.machine, [owner], WITHIN).await?;
    }
    let mut programs = Vec::new();
    for (client, (_, exports, directory)) in iter::zip(clients, served.iter().cycle()) {
        client.mount(&export(exports, directory, address)?).await?;
        programs.push((format!("{directory}/{}", client.system.hostname), locking(client, &client.system.hostname).await?));
    }

    let _outage = if loses_power {
        Some(former.system.interrupt(Outage::PowerLoss)?)
    } else {
        server::reconcile(&former.machine, served.iter().map(|(owner, ..)| (*owner, None)), WITHIN).await?;
        disks.iter().try_for_each(|disk| former.sh(&format!("umount /mnt/{disk}")).map(drop))?;
        move_address(former, "delete")?;
        None
    };
    disks.iter().try_for_each(|disk| successor.attach(disk))?;
    server::reconcile(&successor.machine, owners(), WITHIN).await?;
    move_address(successor, "add")?;
    clients.iter().try_for_each(|client| client.sh("ip neighbour flush all").map(drop))?;
    let [first, second] = clients;
    assert_eq!(takes_lock(second, &first.system.hostname).await?, disks.len() > 1, "the lock of a program still counts for whoever has the same disk");
    for (file, program) in &mut programs {
        assert!(writes(program, "written after the move").await?, "the open file takes the write under its lock");
        assert_eq!(successor.sh(&format!("cat {file}"))?, "written after the move");
    }
    drop(programs);
    let observation = server::observe(&successor.machine, OWNER).await?.ok_or("the successor serves nothing")?;
    let sessions = observation.sessions.into_iter().map(|(client, sessions)| (client, sessions.into_iter().map(|session| (session.name, session.presence)).collect())).collect::<BTreeMap<_, Vec<_>>>();
    let expected = clients.iter().map(|client| (client.address(), vec![(format!("Linux NFSv4.2 {}", client.system.hostname), Presence::Confirmed)])).collect();
    assert_eq!((observation.state, sessions), (State::Current, expected));
    Ok(())
}

#[tokio::test]
async fn a_machine_that_was_shut_out_cannot_write_when_it_returns_until_it_is_let_in_again() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["server", "former", "successor"]).await?;
    let [server, former, successor] = &computers.all;
    let declared = exports(DIRECTORY, [former, successor]);
    let mounted = export(&declared, DIRECTORY, server.system.address)?;
    server.shorten_lease()?;
    successor.shorten_lease()?;
    server.format("disk").await?;
    server::reconcile(&server.machine, [(OWNER, Some(&declared))], WITHIN).await?;
    former.mount(&mounted).await?;
    successor.mount(&mounted).await?;
    let mut program = locking(former, "file").await?;
    let outage = former.system.interrupt(Outage::Freeze)?;

    let exclude = async || server::exclude(&server.machine, OWNER, "former", &nebts![former.address()], WITHIN).await;
    server.sh("echo '/mnt/disk *(rw)' >/etc/exports")?;
    assert_matches!(exclude().await, Err(ServerError::Open { client, .. }) if client == "*", "a line of somebody else lets the machine in");
    server.sh("echo '/srv/missing 192.0.2.1(ro)' >/etc/exports")?;
    exclude().await?;
    assert!(takes_lock(successor, "file").await?, "the lock ended with the exclusion");
    successor.sh(&format!("printf successor >{MOUNTPOINT}/file && sync --data {MOUNTPOINT}/file"))?;
    outage.end()?;
    assert!(!matches!(timeout(Duration::from_secs(30), writes(&mut program, "former")).await, Ok(Ok(true))), "the program cannot finish its write");
    drop(program);
    former.unmount()?;
    server.sh(": >/etc/exports && systemctl restart nfs-server")?;
    server::reconcile(&server.machine, [(OWNER, Some(&declared))], WITHIN).await?;
    assert!(former.mount(&mounted).await.is_err(), "neither a restart nor the same declaration lets the machine in");

    successor.unmount()?;
    server::reconcile(&server.machine, [(OWNER, None)], WITHIN).await?;
    server.sh("umount /mnt/disk")?;
    successor.attach("disk")?;
    server::reconcile(&successor.machine, [(OWNER, Some(&declared))], WITHIN).await?;
    let moved = export(&declared, DIRECTORY, successor.system.address)?;
    assert!(former.mount(&moved).await.is_err(), "the exclusion came along with the disk");
    let excluded = BTreeMap::from([("former".to_owned(), nebts![former.address()])]);
    assert_eq!(server::lift(&successor.machine, OWNER, |client| client == "server").await?, excluded, "another machine is let in again");
    assert_eq!(server::observe(&successor.machine, OWNER).await?.map(|observation| observation.exclusions), Some(excluded));
    assert_eq!(server::lift(&successor.machine, OWNER, |client| client == "former").await?, BTreeMap::new());
    former.mount(&moved).await?;
    assert_eq!(former.sh(&format!("cat {MOUNTPOINT}/file"))?, "successor");
    Ok(())
}

#[tokio::test]
async fn an_encrypted_export_takes_certificates_of_its_authority_alone_and_a_new_one_ends_no_mount() -> Result<(), Box<dyn Error>> {
    const MORE: &str = "/mnt/disk/more";
    let computers = Computers::launch(["server", "client", "stranger"]).await?;
    let [server, client, stranger] = &computers.all;
    let validity = Timestamp::now() - Duration::from_mins(5)..=Timestamp::now() + Duration::from_hours(1);
    let scope = || nebts![Scope::Range(computers.network.subnet().into())];
    let [authority, next] = [Authority::new("files", scope(), &validity)?, Authority::new("files", scope(), &validity)?];
    let identity = |issuer: &Authority, computer: &Computer, trusted: &[&Authority]| {
        let certificate = issuer.issue(&nebts![SubjectName::Ip(computer.address())], &validity)?;
        Ok::<_, AuthorityError>(Identity { certificate, authorities: trusted.iter().map(|authority| authority.certificate()).collect() })
    };
    let declared = |issuer: &Authority| {
        let identity = identity(issuer, server, &[issuer])?;
        Ok::<_, AuthorityError>([DIRECTORY, MORE].map(|directory| Exports { identity: Some(identity.clone()), ..exports(directory, [client, stranger]) }))
    };

    server.format("disk").await?;
    server.sh(&format!("mkdir {MORE} && head -c 1M /dev/urandom >{DIRECTORY}/block"))?;
    let [own, beside] = declared(&authority)?;
    let reconcile = async || server::reconcile(&server.machine, [(OWNER, Some(&own)), (NEIGHBOR, Some(&beside))], WITHIN).await;
    reconcile().await?;
    handshake::reconcile(&client.machine, Role::Client, [(OWNER, Some(&identity(&authority, client, &[&authority])?))], WITHIN).await?;
    let mounted = export(&own, DIRECTORY, server.system.address)?;
    client.mount(&mounted).await?;
    server.sh(&format!("echo '{DIRECTORY} {}(rw)' >/etc/exports", client.address()))?;
    assert_matches!(reconcile().await, Err(ServerError::Open { client: opened, .. }) if opened == client.address().to_string(), "a line of somebody else lets the same machine in without TLS");
    let observation = server::observe(&server.machine, OWNER).await?.ok_or("the server serves nothing")?;
    assert_eq!(observation.state, State::Changed, "what a client gets is not what was declared");
    server.sh(": >/etc/exports")?;
    reconcile().await?;
    handshake::trust(&server.machine, NEIGHBOR, Some(next.certificate()), WITHIN).await?;
    let plain = Export { transport: Transport::Plain { network: Network::Open }, ..mounted.clone() };
    assert!(stranger.mount(&plain).await.is_err(), "the server takes no connection without TLS");
    handshake::reconcile(&stranger.machine, Role::Client, [(OWNER, Some(&identity(&next, stranger, &[&authority, &next])?))], WITHIN).await?;
    assert!(stranger.mount(&mounted).await.is_err(), "the certificate comes from an authority that the server trusts for mounts of its own alone");

    let [own, beside] = declared(&next)?;
    let alone = server::reconcile(&server.machine, [(OWNER, Some(&own))], WITHIN).await;
    assert_matches!(alone, Err(ServerError::Handshake(HandshakeError::Authorities { role: Role::Server, .. })), "the neighbor accepts no certificate of the new authority");
    server::reconcile(&server.machine, [(OWNER, Some(&own)), (NEIGHBOR, Some(&beside))], WITHIN).await?;
    stranger.mount(&mounted).await?;
    client.sh(&format!("dd if={MOUNTPOINT}/block of=/dev/null bs=4k iflag=direct status=none"))?;
    assert_eq!(client.sh("grep -c xprtsec=mtls /proc/mounts")?, "1", "the mount from before the renewal is still there");
    Ok(())
}

#[tokio::test]
async fn an_owner_leaves_a_shared_server_without_a_trace_and_the_neighbor_keeps_its_lock() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana-volumes";
    let (computers, [own, _], mut program) = two_owners_and_a_lock().await?;
    let [server, client] = &computers.all;
    let contested = server::reconcile(&server.machine, [(NEIGHBOR, Some(&own))], WITHIN).await;
    assert_matches!(contested, Err(ServerError::Owned { owner, .. }) if owner == OWNER, "the directory belongs to the first owner");
    server::reconcile(&server.machine, [(OWNER, None)], WITHIN).await?;
    server.sh("umount /mnt/first")?;
    assert!(writes(&mut program, "written without the first disk").await?, "the records of the clients moved to the disk that stays");
    drop(program);
    client.unmount()?;
    server.sh("systemctl stop nfs-server nfsdcld && umount /mnt/second")?;
    server::reconcile(&server.machine, [(NEIGHBOR, None)], WITHIN).await?;
    let folders = ["/etc/exports.d", "/etc/nfs.conf.d", "/etc/systemd/system/nfs-server.service.d", "/etc/systemd/system/nfsdcld.service.d"];
    let files = server.machine.read_folders(folders, NAME).await?;
    assert_eq!((files, server.sh("systemctl is-active nfs-server || :")?), (BTreeMap::new(), "inactive".to_owned()), "the disk had left before its owner did");
    server.attach("second")?;
    assert_eq!(server.sh(&format!("cat /etc/nfs.conf.d/lease.conf | wc -l && cat {BESIDE}/file"))?, "3\nwritten without the first disk", "settings of others and all files stay");
    Ok(())
}

#[rstest]
#[case::of_an_export(false)]
#[case::of_an_exclusion(true)]
#[tokio::test]
async fn a_change_and_its_opposite_that_both_stopped_anywhere_are_taken_back_by_the_next_call_and_end_no_lock_of_a_neighbor(#[case] is_exclusion: bool) -> Result<(), Box<dyn Error>> {
    const LOST: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
    let (computers, _, mut program) = two_owners_and_a_lock().await?;
    let [server, client] = &computers.all;
    let clients = [client.address(), LOST].map(|address| (address, Access { write: true, root: true }));
    let own = Exports { directories: [(OWN.into(), clients.into())].into(), .. };
    let export = async |is_exported: bool| server::reconcile(&server.machine, [(OWNER, is_exported.then_some(&own))], WITHIN).await;
    let change = async |adds: bool| match (is_exclusion, adds) {
        (false, _) => export(adds).await,
        (true, true) => server::exclude(&server.machine, OWNER, "lost", &nebts![LOST], WITHIN).await,
        (true, false) => server::lift(&server.machine, OWNER, |client| client == "lost").await.map(drop),
    };
    export(is_exclusion).await?;
    for programs in (0..).step_by(2) {
        let mut is_whole = true;
        for adds in [true, false] {
            is_whole &= losing_power(&server.machine, programs, Box::pin(change(adds))).await?.transpose()?.is_some();
        }
        Box::pin(change(false)).await.map_err(|failure| format!("after {programs} programs: {failure}"))?;
        let observed = server::observe(&server.machine, OWNER).await?.map(|observation| (observation.state, observation.exclusions.len()));
        let admitted = server.sh(&format!("grep -c {LOST} /var/lib/nfs/etab || :"))?;
        assert_eq!((observed, admitted), (is_exclusion.then_some((State::Current, 0)), u8::from(is_exclusion).to_string()), "each stopped after {programs} programs");
        if is_whole {
            assert_ne!(programs, 0, "no change ran a program that could stop it");
            break;
        }
    }
    assert!(writes(&mut program, "kept").await?, "the program of the neighbor kept its lock");
    Ok(())
}

#[tokio::test]
async fn a_host_says_what_it_lacks_before_anything_changes() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::on("debian_12").await?;
    let machine = Machine::from(connection);
    machine.root().place([("/etc/exports", Content::file("/srv *(ro)\n", 0o644))]).await?;
    let exports = Exports { directories: [("/srv".into(), BTreeMap::new())].into(), .. };
    let obstacles = server::obstacles(&machine, [(OWNER, Some(&exports))]).await?;
    assert_matches!(
        obstacles.as_slice(),
        [.., Obstacle::Overlay, Obstacle::Release { package, .. }, Obstacle::Exports { file }] if package == "nfs-kernel-server" && file == Path::new("/etc/exports")
    );
    let refusal = server::reconcile(&machine, [(OWNER, Some(&exports))], WITHIN).await;
    assert_eq!(refusal.map_err(|failure| failure.kind()), Err(ErrorKind::Unsupported));
    assert_eq!(machine.packages().await?.iter().filter(|package| package.name == "nfs-kernel-server").count(), 0, "nothing was installed");
    Ok(())
}
