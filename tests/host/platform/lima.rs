use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bollard::models::VolumeCreateRequest;
use tempfile::TempDir;
use tiny_http::{Method, Response, Server};
use tokio::net::TcpStream;
use tokio::time;
use zirbana_docker::endpoint::{self, Reach};
use zirbana_docker::guest::{carried, file, guest, listing, prepared};
use zirbana_document::host::Os;
use zirbana_document::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_document::local::Docker;
use zirbana_document::measure::Size;

use crate::support::{home, unique};

// --- [FIXTURE] ---------------------------------------------------------------------------

const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
const DOCKER_SOCKET: &str = "unix:///var/run/docker.sock";

struct GuestHome(TempDir);

impl GuestHome {
    fn path(&self) -> &Path { self.0.path() }

    fn runner(&self) -> PathBuf { EngineHome::User(self.path()).path(Location::Limactl) }

    fn command(&self) -> Command {
        let mut command = Command::new(self.runner());
        command.env("LIMA_HOME", EngineHome::User(self.path()).path(Location::Directory(Directory::Lima)))
            .env("PATH", Os::Macos.default_path())
            .stdin(Stdio::null());
        command
    }

    async fn output<'args>(&self, args: impl IntoIterator<Item = &'args str>) -> io::Result<Output> {
        let mut command = tokio::process::Command::from(self.command());
        command.args(args).kill_on_drop(true);
        time::timeout(Duration::from_secs(60), command.output()).await?
    }

    async fn text<'args>(&self, args: impl IntoIterator<Item = &'args str>) -> io::Result<String> {
        text(self.output(args).await?)
    }

    async fn shell(&self, args: &[&str]) -> io::Result<String> {
        self.text(iter::chain(["shell", "--workdir", "/", LIMA_INSTANCE], args.iter().copied())).await
    }

    async fn run(&self, options: &[&str], args: &[&str]) -> io::Result<Output> {
        self.output(iter::chain(["shell", "--workdir", "/", LIMA_INSTANCE, "docker", "--host", DOCKER_SOCKET, "run", "--rm"], options.iter().copied())
            .chain([IMAGE]).chain(args.iter().copied())).await
    }

    async fn apply(&self, wanted: &Docker, script: &str) -> io::Result<()> {
        let path = OsStr::new(Os::Macos.default_path());
        let observed = time::timeout(Duration::from_secs(30), listing(self.path(), path)).await?.map_err(io::Error::other)?;
        let plan = guest(wanted, &fs_err::canonicalize(self.path())?, observed.as_deref(), true)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("a requested guest has no action"))?;
        time::timeout(Duration::from_secs(120), carried(&plan, &file(wanted, script).map_err(io::Error::other)?, self.path(), path)).await?.map_err(io::Error::other)
    }

    async fn size(&self) -> io::Result<String> {
        self.text(["list", "--format", "{{.Status}} {{.CPUs}} {{.Memory}}", LIMA_INSTANCE]).await
    }
}

impl Drop for GuestHome {
    fn drop(&mut self) {
        let instance = EngineHome::User(self.path()).path(Location::Guest);
        let deleted = fs_err::exists(&instance).and_then(|present| match present {
            true => self.command().args(["delete", "--force", LIMA_INSTANCE]).output().and_then(text).map(drop),
            false => Ok(()),
        });
        assert!(deleted.is_ok() || std::thread::panicking(), "deleting {}: {deleted:?}", instance.display());
    }
}

fn completed(output: Output) -> io::Result<Vec<u8>> {
    let status = output.status;
    match status.success() {
        true => Ok(output.stdout),
        false => Err(io::Error::other(format!("Lima command exited {status}: {}", String::from_utf8_lossy(&output.stderr)))),
    }
}

fn text(output: Output) -> io::Result<String> {
    String::from_utf8(completed(output)?).map_err(io::Error::other).map(|text| text.trim_end().to_owned())
}

async fn prepare(home: &GuestHome) -> io::Result<String> {
    time::timeout(Duration::from_secs(120), prepared(home.path())).await?.map_err(|errors| io::Error::other(format!("{errors:?}")))
}

// --- [CASES] -----------------------------------------------------------------------------

#[tokio::test]
async fn a_missing_lima_runner_or_stale_receipt_reinstalls_the_release() -> io::Result<()> {
    let home = GuestHome(home()?);
    let runner = home.runner();
    let receipt = runner.with_added_extension("sha256");
    let release = "limactl version 2.3.1";
    let script = prepare(&home).await?;
    assert_eq!(home.text(["--version"]).await?, release);
    let original = fs_err::File::open(&runner)?;
    let stamp = fs_err::read(&receipt)?;

    prepare(&home).await?;
    assert_eq!(fs_err::metadata(&runner)?.ino(), original.metadata()?.ino(), "a current installation remains in place");

    let stale = stamp.iter().map(|byte| !byte).collect::<Vec<_>>();
    fs_err::write(&receipt, stale)?;
    prepare(&home).await?;
    assert_eq!(home.text(["--version"]).await?, release);
    assert_ne!(fs_err::metadata(&runner)?.ino(), original.metadata()?.ino(), "a stale receipt causes replacement of the runnable binary");
    assert_eq!(fs_err::read(&receipt)?, stamp);

    fs_err::remove_file(&runner)?;
    prepare(&home).await?;
    assert_eq!(home.text(["--version"]).await?, release);

    let installer = EngineHome::User(home.path()).path(Location::Install);
    let current = fs_err::File::open(&runner)?;
    fs_err::remove_file(&installer)?;
    assert_eq!(prepare(&home).await?, script, "the missing installer is restored beside a current runner");
    assert_eq!(fs_err::metadata(&installer)?.permissions().mode() & 0o777, 0o755);
    assert_eq!(fs_err::metadata(&runner)?.ino(), current.metadata()?.ino());
    Ok(())
}

#[tokio::test]
async fn the_managed_guest_routes_traffic_and_keeps_volume_data_through_resize_and_restart() -> Result<(), Box<dyn std::error::Error>> {
    const BOOT: &[&str] = &["cat", "/proc/sys/kernel/random/boot_id"];
    let home = GuestHome(home()?);
    let sized = |cpus: u16, memory: u64| Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None };
    let initial = sized(2, 2 << 30);
    let resized = sized(1, 3 << 29);

    let script = prepare(&home).await?;
    home.apply(&initial, &script).await?;
    let socket = endpoint::endpoint(Os::Macos, EngineHome::User(home.path()));
    let docker = endpoint::Docker::connect(Reach::Lima(socket.into()))?.with_request_timeout(Duration::from_secs(20));
    assert_eq!(docker.version().await?.version.as_deref(), Some("29.10.2"));
    assert_eq!(home.size().await?, "Running 2 2147483648");
    assert_eq!(home.shell(&["getconf", "_NPROCESSORS_ONLN"]).await?, "2");
    assert_eq!(home.shell(&["sh", "-c", ". /etc/os-release && printf '%s %s' \"$ID\" \"$VERSION_ID\""]).await?, "debian 13");
    assert_eq!(home.text(["list", "--format", "{{len .Config.Mounts}}", LIMA_INSTANCE]).await?, "0");

    let boot = home.shell(BOOT).await?;
    home.apply(&initial, &script).await?;
    assert_eq!(home.shell(BOOT).await?, boot, "an unchanged declaration leaves the guest's kernel running");

    let (machine, other) = match std::env::consts::ARCH {
        "aarch64" => ("aarch64", "linux/amd64"),
        _ => ("x86_64", "linux/arm64"),
    };
    assert_eq!(text(home.run(&[], &["uname", "-m"]).await?)?, machine);
    let foreign = home.run(&["--platform", other], &["uname", "-m"]).await?;
    let failure = String::from_utf8_lossy(&foreign.stderr);
    assert!(!foreign.status.success() && failure.contains("exec format error"), "{other}: {} {failure}", foreign.status);

    guest_to_host(&home).await?;
    host_to_guest(&home).await?;

    let volume = unique("trial-data");
    let marker = unique("restored");
    let mount = format!("type=volume,source={volume},target=/proof");
    let created = docker.create_volume(VolumeCreateRequest { name: Some(volume.clone()), ..VolumeCreateRequest::default() }).await?;
    assert_eq!(created.name, volume);
    let first = docker.inspect_volume(&volume).await?.created_at.ok_or_else(|| io::Error::other("Docker returned no creation time for the named volume"))?;
    let append = async |value: &str| completed(home.run(&["--mount", &mount], &["sh", "-c", "printf '%s\\n' \"$1\" >> /proof/marker", "write", value]).await?).map(drop);
    let read = async || completed(home.run(&["--mount", &mount], &["cat", "/proof/marker"]).await?);
    append(&marker).await?;

    home.apply(&resized, &script).await?;
    assert_eq!(home.size().await?, "Running 1 1610612736");
    assert_eq!(home.shell(&["getconf", "_NPROCESSORS_ONLN"]).await?, "1");
    let next_boot = home.shell(BOOT).await?;
    assert_ne!(next_boot, boot, "changing the VM allocation boots a new kernel");
    assert_eq!(docker.inspect_volume(&volume).await?.created_at.as_ref(), Some(&first));
    assert_eq!(read().await?, format!("{marker}\n").as_bytes());
    let later = unique("after-resize");
    append(&later).await?;

    home.text(["stop", LIMA_INSTANCE]).await?;
    assert_eq!(home.size().await?, "Stopped 1 1610612736");
    home.apply(&resized, &script).await?;
    assert_eq!(home.size().await?, "Running 1 1610612736");
    assert_ne!(home.shell(BOOT).await?, next_boot);
    assert_eq!(docker.inspect_volume(&volume).await?.created_at.as_ref(), Some(&first));
    assert_eq!(read().await?, format!("{marker}\n{later}\n").as_bytes());
    Ok(())
}

// --- [NETWORK PEERS] ---------------------------------------------------------------------

async fn guest_to_host(home: &GuestHome) -> io::Result<()> {
    let peer = Server::http((Ipv4Addr::UNSPECIFIED, 0)).map_err(io::Error::other)?;
    let address = peer.server_addr().to_ip().ok_or_else(|| io::Error::other("host peer did not open TCP"))?;
    let challenge = unique("host");
    let resource = format!("/{challenge}");
    let url = format!("http://host.docker.internal:{}{resource}", address.port());
    let answer = unique("mac-response");
    let body = answer.clone();
    let serving = tokio::task::spawn_blocking(move || {
        let request = peer.recv_timeout(Duration::from_secs(25))?.ok_or_else(|| io::Error::new(ErrorKind::TimedOut, "no request from host.docker.internal"))?;
        assert_eq!((request.method(), request.url()), (&Method::Get, resource.as_str()));
        request.respond(Response::from_string(body))
    });
    let words = ["wget", "-q", "-O", "-", "-T", "20", &url];
    let (asked, served) = tokio::join!(home.run(&[], &words), serving);
    served??;
    assert_eq!(completed(asked?)?, answer.as_bytes(), "a container reaches the Mac at host.docker.internal");
    Ok(())
}

async fn host_to_guest(home: &GuestHome) -> Result<(), Box<dyn std::error::Error>> {
    let marker = unique("guest-response");
    let started = home.run(&["--detach", "--publish", "80"], &["sh", "-c", "mkdir /www && printf '%s' \"$1\" > /www/index.html && exec httpd -f -p 80 -h /www", "serve", &marker]).await?;
    let container = text(started)?;
    let mapping = home.shell(&["docker", "--host", DOCKER_SOCKET, "port", &container, "80/tcp"]).await?;
    let port = mapping.lines().find_map(|binding| binding.parse::<SocketAddrV4>().ok()).ok_or_else(|| io::Error::other(format!("missing IPv4 mapping for the guest's HTTP port: {mapping}")))?.port();

    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://127.0.0.1:{port}/");
    let ready = async {
        loop {
            match client.get(&url).send().await {
                Err(error) if error.is_connect() => time::sleep(Duration::from_millis(100)).await,
                answer => break answer?.error_for_status()?.text().await,
            }
        }
    };
    let response = time::timeout(Duration::from_secs(30), ready).await??;
    assert_eq!(response, marker, "the published port on the Mac forwards to the guest's HTTP server");

    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    outward.connect(("192.0.2.1", 9))?;
    let address = outward.local_addr()?.ip();
    assert!(!address.is_loopback(), "the negative control needs a non-loopback interface");
    let published = time::timeout(Duration::from_secs(3), TcpStream::connect((address, port))).await?;
    assert!(matches!(&published, Err(error) if error.kind() == ErrorKind::ConnectionRefused), "{address}:{port}: {published:?}");
    assert_eq!(time::timeout(Duration::from_secs(3), async { client.get(&url).send().await?.error_for_status()?.text().await }).await??, marker);
    home.shell(&["docker", "--host", DOCKER_SOCKET, "stop", &container]).await?;
    Ok(())
}
