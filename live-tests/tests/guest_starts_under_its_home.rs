use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Command, ExitStatusError, Output, Stdio};
use std::thread;

use bollard::models::VolumeCreateRequest;
use nonempty_collections::nev;
use tempfile::TempDir;
use tokio::time::{self, Instant};
use zirbana_document::Docker;
use zirbana_drivers::docker::guest::{LIMA, Unmet, carried, locked, observed, prepared};
use zirbana_drivers::docker::reached;
use zirbana_drivers::fetch::{Packed, Unfetched, installed};
use zirbana_planner::PlanError;
use zirbana_planner::docker::access::RELEASE;
use zirbana_planner::docker::endpoint;
use zirbana_planner::docker::guest::{Guest, file, guest};
use zirbana_types::{Os, Size};

use crate::support::awaited;

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Debug, thiserror::Error)]
enum Unseen {
    #[error(transparent)]
    Guest(#[from] Unmet),
    #[error(transparent)]
    Fetch(#[from] Unfetched),
    #[error(transparent)]
    Planned(#[from] PlanError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Exited(#[from] ExitStatusError),
    #[error(transparent)]
    Elapsed(#[from] time::error::Elapsed),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[tokio::test]
async fn an_archive_of_another_hash_leaves_nothing_in_the_folder() -> Result<(), Unseen> {
    const PINNED: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let (url, sha256) = LIMA;
    let folder = TempDir::new_in("/tmp")?;
    let fetch = installed(url, PINNED, &folder.path().join("bin/limactl"), Packed::Whole { member: "./bin/limactl", root: folder.path() }).await;
    assert_matches!(fetch, Err(Unfetched::Mismatch { url: _, pinned: PINNED, found }) if found == sha256, "the SHA-256 of Lima's `SHA256SUMS`, against a pin it differs from");
    let mut left = fs_err::tokio::read_dir(folder.path().join("bin")).await?;
    assert_matches!(left.next_entry().await?.map(|entry| entry.file_name()), None, "nothing unpacked, and no partial file or receipt kept");
    Ok(())
}

#[tokio::test]
async fn a_program_at_its_pin_is_fetched_again_once_its_pin_changes() -> Result<(), Unseen> {
    const NOWHERE: &str = "https://zirbana.invalid/lima.tar.gz";
    const CHANGED: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    let (url, pin) = LIMA;
    let folder = TempDir::new_in("/tmp")?;
    let install = async |from, sha256| installed(from, sha256, &folder.path().join("bin/limactl"), Packed::Whole { member: "./bin/limactl", root: folder.path() }).await;
    install(url, pin).await?;
    let (unchanged, changed) = (install(NOWHERE, pin).await, install(NOWHERE, CHANGED).await);
    let program = tokio::process::Command::new(folder.path().join("bin/limactl")).arg("--version").stdin(Stdio::null()).output().await?;
    fs_err::tokio::remove_file(folder.path().join("bin/limactl")).await?;
    let removed = install(NOWHERE, pin).await;
    assert_matches!(unchanged, Ok(()), "the program present is at its pin, so nothing is asked of {NOWHERE}");
    assert_matches!(changed, Err(Unfetched::Request(_)), "a program of another pin is fetched again, here from {NOWHERE}");
    assert_eq!(program.stdout, b"limactl version 2.3.0\n", "the program fetched first stays where a fetch fails");
    assert_matches!(removed, Err(Unfetched::Request(_)), "a program removed beside its receipt is fetched again, here from {NOWHERE}");
    Ok(())
}

struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    fn limactl<I>(&self, arguments: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let folder = self.folder();
        let mut command = Command::new(folder.join("bin/limactl"));
        command.args(arguments).env("LIMA_HOME", folder.join("lima")).env("PATH", PATH).stdin(Stdio::null());
        command
    }

    fn ran<I>(&self, arguments: I) -> Result<Output, Unseen>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let output = self.limactl(arguments).stderr(Stdio::inherit()).output()?;
        output.status.exit_ok()?;
        Ok(output)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let made = fs_err::exists(self.folder().join("bin/limactl")).and_then(|fetched| Ok(fetched && fs_err::exists(self.folder().join("lima/zirbana"))?)).map_err(Unseen::from);
        let deleted = made.and_then(|made| if made { self.ran(["delete", "--force", "zirbana"]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes its guest: {deleted:?}");
    }
}

#[test]
fn the_guest_is_made_restarted_and_started_under_its_home() -> Result<(), Unseen> {
    const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    const MARKER: &str = "zirbana-trial-guest serves";
    let home = Home(TempDir::new_in("/tmp")?);
    let (folder, path, began, mut log) = (home.folder(), OsStr::new(PATH), Instant::now(), io::stdout());
    let resolved = fs_err::canonicalize(home.0.path())?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let sized = |cpus: u16, memory: u64| Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None };
    let page = |address: IpAddr, port: u16| {
        let read = TcpStream::connect((address, port)).and_then(|mut stream| {
            stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
            let mut page = String::new();
            stream.read_to_string(&mut page).map(|_| page)
        });
        read.or_else(|error| if matches!(error.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset) { Ok(String::new()) } else { Err(error) })
    };
    let (small, smaller) = (sized(2, 2 << 30), sized(1, 3 << 29));
    let planned = |docker: &Docker| Ok::<_, Unseen>(guest(docker, &resolved, runtime.block_on(observed(home.0.path(), path))?.as_deref(), true)?);
    let carry = |needed: &Guest, docker: &Docker, script: &str| runtime.block_on(carried(needed, &file(docker, NonZero::<usize>::MIN, NonZero::<u64>::MIN, script), home.0.path(), path));
    let printed = |arguments: &[&str]| home.ran(arguments).map(|output| String::from_utf8_lossy(&output.stdout).trim_end().to_owned());
    let listed = || printed(&["list", "--format", "{{.Status}} {{.CPUs}} {{.Memory}}", "zirbana"]);
    let run = |words: &[&str]| home.limactl(iter::chain(["shell", "--workdir", "/", "zirbana", "docker", "run", "--rm"], words.iter().copied()));
    let _lock = runtime.block_on(locked(home.0.path()))?;

    assert_eq!(planned(&small)?, Some(Guest::Make), "no guest was made under a new home");
    let script = runtime.block_on(prepared(home.0.path()))?;
    writeln!(log, "fetched in {:.1} s", began.elapsed().as_secs_f64())?;
    let version = String::from_utf8(home.ran(["--version"])?.stdout).map_err(io::Error::other)?;
    assert_eq!(
        (version.as_str(), fs_err::exists(folder.join("libexec/lima/lima-driver-krunkit"))?, script.len()),
        ("limactl version 2.3.0\n", true, 23_957),
        "Lima's pinned release runs from the engine's folder, and the script at its pinned commit sits beside it"
    );

    carry(&Guest::Make, &small, &script)?;
    writeln!(log, "made at 2 processors and 2 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    let docker = reached(&endpoint(Os::Macos, home.0.path()))?;
    assert_eq!(
        (planned(&small)?, listed()?, runtime.block_on(docker.version())?.version),
        (Some(Guest::Made { running: true, edits: None }), "Running 2 2147483648".to_owned(), Some(RELEASE.to_string())),
        "a guest at its stated size runs on, and its Docker at the pinned release"
    );
    let (system, mounts) =
        (printed(&["shell", "--workdir", "/", "zirbana", "sh", "-c", ". /etc/os-release && echo \"$PRETTY_NAME\""])?, printed(&["list", "--format", "{{len .Config.Mounts}}", "zirbana"])?);
    assert_eq!((system.as_str(), mounts.as_str()), ("Debian GNU/Linux 13 (trixie)", "0"), "Debian 13, with no folder of the Mac mounted, as `--mount none` gives under Colima");

    let (native, foreign) = (run(&[IMAGE, "uname", "-m"]).output()?, run(&["--platform", "linux/amd64", IMAGE, "uname", "-m"]).output()?);
    let handlers = printed(&["shell", "--workdir", "/", "zirbana", "ls", "/proc/sys/fs/binfmt_misc"])?;
    let said = format!("{}{}", String::from_utf8_lossy(&foreign.stdout), String::from_utf8_lossy(&foreign.stderr));
    writeln!(log, "the amd64 image exited {} and printed {}, handlers registered: {handlers}", foreign.status, said.escape_debug())?;
    assert_eq!(
        (native.status.success(), foreign.status.success(), said.contains("exec format error"), handlers.contains("rosetta") || handlers.contains("qemu")),
        (true, false, true, false),
        "an amd64 image's program refused by the kernel on a guest with no emulator"
    );

    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    listener.set_nonblocking(true)?;
    let mut asking = run(&[IMAGE, "wget", "-q", "-O", "-", "-T", "20", &format!("http://host.docker.internal:{}/", listener.local_addr()?.port())]).stdout(Stdio::piped()).spawn()?;
    while asking.try_wait()?.is_none() {
        match listener.accept() {
            Ok((mut stream, _)) => stream.set_nonblocking(false).and_then(|()| stream.write_all(format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{MARKER}", MARKER.len()).as_bytes()))?,
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
            Err(error) => return Err(error.into()),
        }
    }
    let asked = asking.wait_with_output()?;
    assert_eq!((asked.status.code(), String::from_utf8_lossy(&asked.stdout).as_ref()), (Some(0), MARKER), "a container reaches the Mac's listener at `host.docker.internal`");

    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let served = format!("mkdir /www && echo '{MARKER}' > /www/index.html && exec httpd -f -p 80 -h /www");
    run(&["--detach", "--publish", &format!("{port}:80"), IMAGE, "sh", "-c", &served]).stdout(Stdio::null()).status()?.exit_ok()?;
    let read = awaited(30, || page(Ipv4Addr::LOCALHOST.into(), port), |read| read.contains(MARKER))?;
    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| socket.connect(("192.0.2.1", 9)).and_then(|()| socket.local_addr()))?.ip();
    assert_eq!((read.contains(MARKER), page(outward, port)?), (true, String::new()), "port {port} answers on the Mac's loopback alone, where {outward} reads nothing");
    runtime.block_on(docker.create_volume(VolumeCreateRequest { name: Some("zirbana-trial-guest-kept".to_owned()), ..VolumeCreateRequest::default() }))?;

    let restart = planned(&smaller)?.ok_or_else(|| io::Error::other("no guest planned"))?;
    assert_eq!(
        restart,
        Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned()]) },
        "a smaller stated size restarts the running guest with its edits"
    );
    carry(&restart, &smaller, &script)?;
    writeln!(log, "restarted at 1 processor and 1.5 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    let kept = runtime.block_on(reached(&endpoint(Os::Macos, home.0.path()))?.inspect_volume("zirbana-trial-guest-kept"))?;
    assert_eq!(
        (planned(&smaller)?, listed()?, kept.name),
        (Some(Guest::Made { running: true, edits: None }), "Running 1 1610612736".to_owned(), "zirbana-trial-guest-kept".to_owned()),
        "the restarted guest at its stated size, and its volume kept"
    );

    home.ran(["stop", "zirbana"])?;
    let start = planned(&smaller)?.ok_or_else(|| io::Error::other("no guest planned"))?;
    assert_eq!(start, Guest::Made { running: false, edits: None }, "Lima lists a stopped guest at the size its file states");
    carry(&start, &smaller, &script)?;
    writeln!(log, "started again by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!((planned(&smaller)?, listed()?), (Some(Guest::Made { running: true, edits: None }), "Running 1 1610612736".to_owned()), "the started guest runs on");
    Ok(())
}
