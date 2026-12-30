use core::assert_matches;
use core::error::Error;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::Path;

use jiff::Timestamp;
use nonempty_collections::nebts;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_certificates::{Authority, Certificate, Scope, SubjectName};
use zirbana_docker_tests::Outage;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_ssh_tests::Container;
use zirbana_volumes::handshake::{self, Identity, Role};
use zirbana_volumes::server::{self, Access, Client, Exclusion, Exports, Presence, Security, State};
use zirbana_volumes::{Export, Host, Network, Obstacle, ServerError, Transport};

use super::machines::{Computer, Computers, MOUNTPOINT, WITHIN};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);

const NEIGHBOR: Uuid = Uuid::from_u128(2);

const WRITER: &str = r#"
    exec 9<>"$1/file"
    flock 9 && printf 1 && read -r text || exit
    printf %s "$text" >&9 && sync --data "$1/file" && printf 1"#;

fn exports(directory: &str, server: impl Into<IpAddr>, clients: &[&Computer], security: Security) -> Exports {
    let host = match server.into() {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    };
    let clients = clients.iter().map(|client| (client.address(), Client { host: host.clone(), access: Access { write: true, root: true } }));
    Exports { directories: [(directory.into(), clients.collect())].into(), security }
}

fn export(exports: &Exports, directory: &str, client: &Computer) -> Result<Export, String> {
    exports.export(Path::new(directory), client.address()).ok_or_else(|| format!("`{directory}` is not exported to {}", client.address()))
}

async fn takes_lock(client: &Machine) -> Result<bool, Box<dyn Error>> {
    let output = client.run(shell(r#"exec 9<>"$1/file" && exec timeout 60 flock --nonblock 9"#).args([MOUNTPOINT])).await?;
    Ok(output.success(|| "flock".to_owned()).is_ok())
}

fn shorten_lease(server: &Computer) -> io::Result<String> { server.sh(r"mkdir -p /etc/nfs.conf.d && printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf") }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_keeps_its_file_and_lock_when_another_machine_takes_over_disk_and_address() -> Result<(), Box<dyn Error>> {
    const DIRECTORY: &str = "/mnt/disk/files";
    let computers = Computers::launch(["former", "successor", "writer", "reader"]).await?;
    let ([former, successor, writer, reader], address) = (&computers.all, computers.service_address()?);
    let exports = exports(DIRECTORY, address, &[writer, reader], Security::Plain(Network::Open));
    let move_address = |computer: &Computer, change: &str| computer.sh(&format!("ip address {change} {address}/{} dev eth0", computers.network.subnet().prefix_len()));
    shorten_lease(former)?;
    shorten_lease(successor)?;
    former.format("disk").await?;
    move_address(former, "add")?;
    server::reconcile(&former.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    writer.mount(&Export { connections: NonZero::new(2), ..export(&exports, DIRECTORY, writer)? }).await?;
    reader.mount(&export(&exports, DIRECTORY, reader)?).await?;
    let connections = |client: &Computer| client.sh("grep -o 'nconnect=[0-9]*' /proc/mounts");
    assert_eq!((connections(writer)?.as_str(), connections(reader)?.as_str()), ("nconnect=2", "nconnect=4"), "four were asked for, and the first export takes two");
    let mut program = writer.machine.hold(shell(WRITER).args([MOUNTPOINT])).await?;
    assert_eq!(program.read_u8().await?, b'1', "the program has the lock");

    let _outage = former.system.interrupt(Outage::PowerLoss)?;
    successor.attach("disk")?;
    server::reconcile(&successor.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    move_address(successor, "add")?;
    [writer, reader].into_iter().try_for_each(|client| client.sh("ip neighbour flush all").map(drop))?;
    assert!(!takes_lock(&reader.machine).await?, "the lock still belongs to the program of the other machine");
    program.write_all(b"written after the move\n").await?;
    assert_eq!(timeout(WITHIN, program.read_u8()).await??, b'1', "the open file takes the write");
    drop(program);
    assert_eq!(successor.sh("cat /mnt/disk/files/file")?, "written after the move");

    let observation = server::observe(&successor.machine, OWNER).await?.ok_or("the successor serves nothing")?;
    let sessions = observation.sessions.into_iter().map(|(client, sessions)| (client, sessions.into_iter().map(|session| (session.name, session.presence)).collect())).collect::<BTreeMap<_, Vec<_>>>();
    let clients = [writer, reader].map(|client| (client.address(), vec![(format!("Linux NFSv4.2 {}", client.system.hostname), Presence::Confirmed)]));
    assert_eq!((observation.state, sessions), (State::Current, clients.into()));
    Ok(())
}

#[tokio::test]
async fn programs_on_two_disks_keep_their_locks_when_another_machine_takes_over_both_in_one_call() -> Result<(), Box<dyn Error>> {
    let computers = Computers::launch(["former", "successor", "first", "second"]).await?;
    let ([former, successor, first, second], address) = (&computers.all, computers.service_address()?);
    let [left, right] = [("/mnt/left/files", first), ("/mnt/right/files", second)].map(|(directory, client)| exports(directory, address, &[client], Security::Plain(Network::Open)));
    let owners = || [(OWNER, Some(&left)), (NEIGHBOR, Some(&right))];
    let move_address = |computer: &Computer, change: &str| computer.sh(&format!("ip address {change} {address}/{} dev eth0", computers.network.subnet().prefix_len()));
    shorten_lease(former)?;
    shorten_lease(successor)?;
    former.format("left").await?;
    former.format("right").await?;
    move_address(former, "add")?;
    for owner in owners() {
        server::reconcile(&former.machine, [owner], WITHIN).await?;
    }
    first.mount(&export(&left, "/mnt/left/files", first)?).await?;
    second.mount(&export(&right, "/mnt/right/files", second)?).await?;
    let mut programs = [first.machine.hold(shell(WRITER).args([MOUNTPOINT])).await?, second.machine.hold(shell(WRITER).args([MOUNTPOINT])).await?];
    for program in &mut programs {
        assert_eq!(program.read_u8().await?, b'1', "each program has its lock");
    }

    server::reconcile(&former.machine, [(OWNER, None), (NEIGHBOR, None)], WITHIN).await?;
    former.sh("umount /mnt/left /mnt/right")?;
    move_address(former, "delete")?;
    successor.attach("left")?;
    successor.attach("right")?;
    server::reconcile(&successor.machine, owners(), WITHIN).await?;
    move_address(successor, "add")?;
    [first, second].into_iter().try_for_each(|client| client.sh("ip neighbour flush all").map(drop))?;
    for program in &mut programs {
        program.write_all(b"written after the move\n").await?;
        assert_eq!(timeout(WITHIN, program.read_u8()).await??, b'1', "the open file takes the write under its lock");
    }
    drop(programs);
    assert_eq!(successor.sh("cat /mnt/left/files/file && echo && cat /mnt/right/files/file")?, "written after the move\nwritten after the move");
    Ok(())
}

#[tokio::test]
async fn a_machine_that_was_shut_out_cannot_write_when_it_returns_until_it_is_let_in_again() -> Result<(), Box<dyn Error>> {
    const DIRECTORY: &str = "/mnt/disk/files";
    let computers = Computers::launch(["server", "former", "successor"]).await?;
    let [server, former, successor] = &computers.all;
    let exports = exports(DIRECTORY, server.address(), &[former, successor], Security::Plain(Network::Open));
    let own_export = export(&exports, DIRECTORY, former)?;
    shorten_lease(server)?;
    server.format("disk").await?;
    server::reconcile(&server.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    former.mount(&own_export).await?;
    successor.mount(&export(&exports, DIRECTORY, successor)?).await?;
    let mut program = former.machine.hold(shell(WRITER).args([MOUNTPOINT])).await?;
    assert_eq!(program.read_u8().await?, b'1', "the former program has the lock");
    let outage = former.system.interrupt(Outage::Freeze)?;

    let exclude = async || server::exclude(&server.machine, Uuid::from_u128(3), Path::new(DIRECTORY), &nebts![former.address()], WITHIN).await;
    server.sh("echo '/mnt/disk *(rw)' >/etc/exports")?;
    assert_matches!(exclude().await, Err(ServerError::Open { client, .. }) if client == "*", "a line of somebody else lets the machine in");
    server.sh("echo '/srv/missing 192.0.2.1(ro)' >/etc/exports")?;
    let exclusion = exclude().await?;
    assert!(takes_lock(&successor.machine).await?, "the lock ended with the exclusion");
    successor.sh(&format!("printf successor >{MOUNTPOINT}/file && sync --data {MOUNTPOINT}/file"))?;
    outage.end()?;
    program.write_all(b"former\n").await?;
    assert_matches!(timeout(Duration::from_secs(30), program.read_u8()).await, Err(_) | Ok(Err(_)), "the program cannot finish its write");
    drop(program);
    former.unmount()?;

    server.sh("systemctl restart nfs-server")?;
    server::reconcile(&server.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    assert!(former.mount(&own_export).await.is_err(), "neither a restart nor the same declaration lets the machine in");
    assert_eq!(server.sh("cat /mnt/disk/files/file")?, "successor");
    let exclusion = zirbana_accounts::http::parse::<Exclusion>(&serde_json::to_vec(&exclusion)?)?;
    assert_eq!((exclusion.directory(), exclusion.clients()), (Path::new("files"), &nebts![former.address()]));
    exclusion.lift(&server.machine).await?;
    former.mount(&own_export).await?;
    assert_eq!(former.sh(&format!("cat {MOUNTPOINT}/file"))?, "successor");
    Ok(())
}

#[tokio::test]
async fn an_encrypted_export_takes_certificates_of_its_authority_alone_and_a_new_one_ends_no_mount() -> Result<(), Box<dyn Error>> {
    const DIRECTORY: &str = "/mnt/disk/files";
    let computers = Computers::launch(["server", "client", "stranger"]).await?;
    let [server, client, stranger] = &computers.all;
    let validity = Timestamp::now() - Duration::from_mins(5)..=Timestamp::now() + Duration::from_hours(1);
    let scope = || nebts![Scope::Range(computers.network.subnet().into())];
    let [authority, next] = [Authority::new("files", scope(), &validity)?, Authority::new("files", scope(), &validity)?];
    let issue = |authority: &Authority, computer: &Computer| authority.issue(&nebts![SubjectName::Ip(computer.address())], &validity);
    let identity = |certificate: Certificate, authorities: &[&Authority]| Identity { certificate, authorities: authorities.iter().map(|authority| authority.certificate()).collect() };
    let encrypted = |identity: Identity| exports(DIRECTORY, server.address(), &[client, stranger], Security::Mutual(identity));

    server.format("disk").await?;
    server.sh("head -c 1M /dev/urandom >/mnt/disk/files/block")?;
    let exports = encrypted(identity(issue(&authority, server)?, &[&authority]));
    server::reconcile(&server.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    handshake::reconcile(&client.machine, Role::Client, OWNER, Some(&identity(issue(&authority, client)?, &[&authority])), WITHIN).await?;
    client.mount(&export(&exports, DIRECTORY, client)?).await?;
    server.sh(&format!("echo '{DIRECTORY} {}(rw)' >/etc/exports", client.address()))?;
    let refusal = server::reconcile(&server.machine, [(OWNER, Some(&exports))], WITHIN).await;
    assert_matches!(refusal, Err(ServerError::Open { client: opened, .. }) if opened == client.address().to_string(), "a line of somebody else lets the same machine in without TLS");
    let observation = server::observe(&server.machine, OWNER).await?.ok_or("the server serves nothing")?;
    assert_eq!(observation.state, State::Changed, "what a client gets is not what was declared");
    server.sh(": >/etc/exports")?;
    server::reconcile(&server.machine, [(OWNER, Some(&exports))], WITHIN).await?;
    handshake::trust(&server.machine, NEIGHBOR, Some(next.certificate()), WITHIN).await?;
    let own_export = export(&exports, DIRECTORY, stranger)?;
    let plain = Export { transport: Transport::Plain { network: Network::Open }, ..own_export.clone() };
    assert!(stranger.mount(&plain).await.is_err(), "the server takes no connection without TLS");
    handshake::reconcile(&stranger.machine, Role::Client, OWNER, Some(&identity(issue(&next, stranger)?, &[&authority, &next])), WITHIN).await?;
    assert!(stranger.mount(&own_export).await.is_err(), "the certificate comes from an authority that the server trusts for mounts of its own alone");

    let renewed = encrypted(identity(issue(&next, server)?, &[&authority, &next]));
    server::reconcile(&server.machine, [(OWNER, Some(&renewed))], WITHIN).await?;
    handshake::reconcile(&stranger.machine, Role::Client, OWNER, Some(&identity(issue(&next, stranger)?, &[&next])), WITHIN).await?;
    stranger.mount(&own_export).await?;
    client.sh(&format!("dd if={MOUNTPOINT}/block of=/dev/null bs=4k iflag=direct status=none"))?;
    assert_eq!(client.sh("grep -c xprtsec=mtls /proc/mounts")?, "1", "the mount from before the renewal is still there");
    Ok(())
}

#[tokio::test]
async fn an_owner_leaves_a_shared_server_without_a_trace_and_the_neighbor_keeps_its_lock() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana-volumes";
    let computers = Computers::launch(["server", "client"]).await?;
    let [server, client] = &computers.all;
    let [first, second] = ["/mnt/first/files", "/mnt/second/files"].map(|directory| exports(directory, server.address(), &[client], Security::Plain(Network::Open)));
    shorten_lease(server)?;
    server.format("first").await?;
    server.format("second").await?;
    server::reconcile(&server.machine, [(OWNER, Some(&first))], WITHIN).await?;
    server::reconcile(&server.machine, [(NEIGHBOR, Some(&second))], WITHIN).await?;
    let contested = server::reconcile(&server.machine, [(NEIGHBOR, Some(&first))], WITHIN).await;
    assert_eq!(contested.map_err(|failure| failure.kind()), Err(ErrorKind::AlreadyExists), "the directory belongs to the first owner");
    client.mount(&export(&second, "/mnt/second/files", client)?).await?;
    let mut program = client.machine.hold(shell(WRITER).args([MOUNTPOINT])).await?;
    assert_eq!(program.read_u8().await?, b'1', "the program has the lock");

    server::reconcile(&server.machine, [(OWNER, None)], WITHIN).await?;
    server.sh("umount /mnt/first")?;
    program.write_all(b"written without the first disk\n").await?;
    assert_eq!(timeout(WITHIN, program.read_u8()).await??, b'1', "the records of the clients moved to the disk that stays");
    drop(program);
    client.unmount()?;
    server.sh("systemctl stop nfs-server nfsdcld && umount /mnt/second")?;
    server::reconcile(&server.machine, [(NEIGHBOR, None)], WITHIN).await?;
    let folders = ["/etc/exports.d", "/etc/nfs.conf.d", "/etc/systemd/system/nfs-server.service.d", "/etc/systemd/system/nfsdcld.service.d"];
    let files = server.machine.read_folders(folders.map(Path::new), NAME).await?;
    assert_eq!((files, server.sh("systemctl is-active nfs-server || :")?), (BTreeMap::new(), "inactive".to_owned()), "the disk had left before its owner did");
    server.attach("second")?;
    assert_eq!(server.sh("cat /etc/nfs.conf.d/lease.conf | wc -l && cat /mnt/second/files/file")?, "3\nwritten without the first disk", "settings of others and all files stay");
    Ok(())
}

#[tokio::test]
async fn a_host_says_what_it_lacks_before_anything_changes() -> Result<(), Box<dyn Error>> {
    let (_container, connection) = Container::on("debian_12").await?;
    let machine = Machine::from(connection);
    machine.root().place([("/etc/exports", Content::file("/srv *(ro)\n", 0o644))]).await?;
    let exports = Exports { directories: [("/srv".into(), BTreeMap::new())].into(), security: Security::Plain(Network::Open) };
    let obstacles = server::obstacles(&machine, OWNER, &exports).await?;
    assert_matches!(obstacles.as_slice(), [.., Obstacle::Overlay, Obstacle::Release { package, .. }, Obstacle::Exports { file }] if package == "nfs-kernel-server" && file == Path::new("/etc/exports"));
    let refusal = server::reconcile(&machine, [(OWNER, Some(&exports))], WITHIN).await;
    assert_eq!(refusal.map_err(|failure| failure.kind()), Err(ErrorKind::Unsupported));
    assert_eq!(machine.packages().await?.iter().filter(|package| package.name == "nfs-kernel-server").count(), 0, "nothing was installed");
    Ok(())
}
