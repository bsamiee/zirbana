use core::assert_matches;
use core::error::Error;
use core::iter;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::net::UdpSocket;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Output, Stdio};

use axum::Router;
use axum::routing::get;
use bollard::models::VolumeCreateRequest;
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::time;
use tokio_util::task::AbortOnDropHandle;
use zirbana::local::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use zirbana_docker::Host;
use zirbana_lima::instances::Status;
use zirbana_lima::{Configuration, Lima};
use zirbana_machine::docker::{INSTALLER, RELEASE};
use zirbana_service_manager::Manager;

use super::until;
use crate::support::{BUSYBOX, home, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const DOCKER_SOCKET: &str = "unix:///var/run/docker.sock";

struct GuestHome {
    _home: TempDir,
    root: PathBuf,
    lima: Lima,
}

impl GuestHome {
    fn new() -> io::Result<Self> {
        let directory = home()?;
        let root = fs_err::canonicalize(directory.path())?;
        let paths = EngineHome::User(&root);
        let lima = Lima::new(paths.path(Location::Limactl), paths.path(Location::Lima), OsStr::new(Manager::Launchd.default_path())).map_err(io::Error::other)?;
        Ok(Self { _home: directory, root, lima })
    }

    fn paths(&self) -> EngineHome<'_> { EngineHome::User(&self.root) }

    async fn output<'args>(&self, args: impl IntoIterator<Item = &'args str>) -> io::Result<Output> {
        let mut command = self.lima.command(&[]);
        command.args(args).stdin(Stdio::null()).kill_on_drop(true);
        time::timeout(Duration::from_secs(60), command.output()).await?
    }

    async fn text<'args>(&self, args: impl IntoIterator<Item = &'args str>) -> io::Result<String> { text(self.output(args).await?) }

    async fn shell(&self, args: &[&str]) -> io::Result<String> { self.text(iter::chain(["shell", "--workdir", "/", LIMA_INSTANCE], args.iter().copied())).await }

    async fn run(&self, options: &[&str], args: &[&str]) -> io::Result<Output> {
        self.output(iter::chain(["shell", "--workdir", "/", LIMA_INSTANCE, "docker", "--host", DOCKER_SOCKET, "run", "--rm"], options.iter().copied()).chain([BUSYBOX]).chain(args.iter().copied()))
            .await
    }

    async fn apply(&self, wanted: &Docker) -> io::Result<()> {
        let configuration = Configuration { cpus: wanted.cpus, memory: wanted.memory.map(|Size(bytes)| bytes), ..Configuration::docker(RELEASE, &INSTALLER, "sock/docker.sock") };
        let observed = self.lima.instance(LIMA_INSTANCE, Duration::from_secs(30)).await.map_err(io::Error::other)?;
        let change = self.lima.change(&configuration, observed.as_ref()).await.map_err(io::Error::other)?;
        time::timeout(Duration::from_secs(120), self.lima.apply(LIMA_INSTANCE, &change, |_| {})).await?.map_err(io::Error::other)
    }

    async fn allocation(&self) -> io::Result<(Status, Docker, usize)> {
        let status = self.lima.instance(LIMA_INSTANCE, Duration::ZERO).await.map_err(io::Error::other)?.ok_or(ErrorKind::NotFound)?.status;
        let listed = self.text(["list", "--format", "[{{.CPUs}},{{.Memory}},{{len .Config.Mounts}}]", LIMA_INSTANCE]).await?;
        let (cpus, memory, mounts) = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&listed)).map_err(io::Error::other)?;
        Ok((status, Docker { cpus: Some(cpus), memory: Some(Size(memory)), start: None }, mounts))
    }
}

impl Drop for GuestHome {
    fn drop(&mut self) {
        let instance = self.paths().path(Location::Guest);
        let deleted = zirbana_filesystem::existing(fs_err::metadata(&instance))
            .and_then(|directory| directory.map(|_| self.lima.command(&["delete", "--force", LIMA_INSTANCE]).into_std().output().and_then(completed)).transpose());
        assert!(deleted.is_ok() || std::thread::panicking(), "deleting {}: {deleted:?}", instance.display());
    }
}

fn completed(output: Output) -> io::Result<Vec<u8>> {
    output.status.exit_ok().map_err(|status| io::Error::other(format!("Lima command exited {status}: {}", String::from_utf8_lossy(&output.stderr))))?;
    Ok(output.stdout)
}

fn text(output: Output) -> io::Result<String> { String::from_utf8(completed(output)?).map_err(io::Error::other).map(|text| text.trim_end().to_owned()) }

async fn prepare(home: &GuestHome) -> io::Result<()> {
    let root = home.paths().path(Location::LimaRelease);
    time::timeout(Duration::from_secs(120), Lima::install(&root)).await?.map_err(io::Error::other)
}

async fn guest_to_host(home: &GuestHome) -> io::Result<()> {
    let peer = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let (resource, answer) = (format!("/{}", unique("host")), unique("mac-response"));
    let url = format!("http://host.docker.internal:{}{resource}", peer.local_addr()?.port());
    let served = Router::new().route(&resource, get(answer.clone()));
    let _serving = AbortOnDropHandle::new(tokio::spawn(axum::serve(peer, served).into_future()));
    let asked = home.run(&[], &["wget", "-q", "-O", "-", "-T", "20", &url]).await?;
    assert_eq!(completed(asked)?, answer.as_bytes(), "a container reaches the Mac at host.docker.internal");
    Ok(())
}

async fn host_to_guest(home: &GuestHome) -> Result<(), Box<dyn Error>> {
    let marker = unique("guest-response");
    let started = home.run(&["--detach", "--publish", "80"], &["sh", "-c", "mkdir /www && printf '%s' \"$1\" > /www/index.html && exec httpd -f -p 80 -h /www", "serve", &marker]).await?;
    let container = text(started)?;
    let mapping = home.shell(&["docker", "--host", DOCKER_SOCKET, "port", &container, "80/tcp"]).await?;
    let port = mapping.lines().find_map(|binding| binding.parse::<SocketAddrV4>().ok()).ok_or_else(|| io::Error::other(format!("missing IPv4 mapping for the guest's HTTP port: {mapping}")))?.port();

    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://127.0.0.1:{port}/");
    let read = async || match client.get(&url).send().await {
        Err(error) if error.is_connect() => Ok::<_, Box<dyn Error>>(None),
        answer => Ok(Some(answer?.error_for_status()?.text().await?)),
    };
    let response = until(Duration::from_secs(30), read).await?;
    assert_eq!(response, marker, "the published port on the Mac forwards to the guest's HTTP server");

    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    outward.connect(("192.0.2.1", 9))?;
    let address = outward.local_addr()?.ip();
    assert!(!address.is_loopback(), "the negative control needs a non-loopback interface");
    let published = time::timeout(Duration::from_secs(3), TcpStream::connect((address, port))).await?;
    assert_matches!(&published, Err(error) if error.kind() == ErrorKind::ConnectionRefused, "{address}:{port}");
    let answered = time::timeout(Duration::from_secs(3), async { client.get(&url).send().await?.error_for_status()?.text().await }).await??;
    assert_eq!(answered, marker, "the port still answers on loopback");
    home.shell(&["docker", "--host", DOCKER_SOCKET, "stop", &container]).await?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_missing_lima_runner_or_stale_receipt_reinstalls_the_release() -> io::Result<()> {
    let home = GuestHome::new()?;
    let runner = home.paths().path(Location::Limactl);
    let receipt = home.paths().path(Location::LimaRelease).join(".sha256");
    prepare(&home).await?;
    let release = home.text(["--version"]).await?;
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
    Ok(())
}

#[tokio::test]
async fn the_managed_guest_routes_traffic_and_keeps_volume_data_through_resize_and_restart() -> Result<(), Box<dyn Error>> {
    const BOOT: &[&str] = &["cat", "/proc/sys/kernel/random/boot_id"];
    let home = GuestHome::new()?;
    let sized = |cpus: u16, memory: u64| Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None };
    let initial = sized(2, 2 << 30);
    let resized = sized(1, 3 << 29);

    prepare(&home).await?;
    home.apply(&initial).await?;
    let socket = home.paths().path(Location::Guest).join("sock/docker.sock");
    let docker = Host::VirtualMachine(socket.into()).ping().await?.with_request_timeout(Duration::from_secs(20));
    assert_eq!(home.allocation().await?, (Status::Running, initial, 0));
    assert_ne!(home.lima.provisioning_log(LIMA_INSTANCE).await?, "", "what the installation of Docker printed");
    assert_eq!(Some(home.shell(&["getconf", "_NPROCESSORS_ONLN"]).await?.parse::<NonZero<u16>>()?), initial.cpus, "initial CPU allocation");

    let boot = home.shell(BOOT).await?;
    home.apply(&initial).await?;
    assert_eq!(home.shell(BOOT).await?, boot, "an unchanged declaration leaves the guest's kernel running");

    assert_eq!(text(home.run(&[], &["uname", "-m"]).await?)?, std::env::consts::ARCH);

    guest_to_host(&home).await?;
    host_to_guest(&home).await?;

    let volume = unique("trial-data");
    let marker = unique("restored");
    let mount = format!("type=volume,source={volume},target=/proof");
    let created = docker.api().create_volume(VolumeCreateRequest { name: Some(volume.clone()), ..VolumeCreateRequest::default() }).await?;
    assert_eq!(created.name, volume);
    let first = docker.api().inspect_volume(&volume).await?.created_at.ok_or_else(|| io::Error::other("Docker returned no creation time for the named volume"))?;
    let append = async |value: &str| completed(home.run(&["--mount", &mount], &["sh", "-c", "printf '%s\\n' \"$1\" >> /proof/marker", "write", value]).await?).map(drop);
    let read = async || completed(home.run(&["--mount", &mount], &["cat", "/proof/marker"]).await?);
    append(&marker).await?;

    home.apply(&resized).await?;
    assert_eq!(home.allocation().await?, (Status::Running, resized, 0));
    assert_eq!(Some(home.shell(&["getconf", "_NPROCESSORS_ONLN"]).await?.parse::<NonZero<u16>>()?), resized.cpus, "resized CPU allocation");
    let next_boot = home.shell(BOOT).await?;
    assert_ne!(next_boot, boot, "changing the VM allocation boots a new kernel");
    assert_eq!(docker.api().inspect_volume(&volume).await?.created_at.as_ref(), Some(&first));
    assert_eq!(read().await?, format!("{marker}\n").as_bytes());
    let later = unique("after-resize");
    append(&later).await?;

    home.lima.stop(LIMA_INSTANCE).await?;
    assert_eq!(home.allocation().await?, (Status::Stopped, resized, 0));
    home.apply(&resized).await?;
    assert_eq!(home.allocation().await?, (Status::Running, resized, 0));
    assert_ne!(home.shell(BOOT).await?, next_boot);
    assert_eq!(docker.api().inspect_volume(&volume).await?.created_at.as_ref(), Some(&first));
    assert_eq!(read().await?, format!("{marker}\n{later}\n").as_bytes());
    Ok(())
}
