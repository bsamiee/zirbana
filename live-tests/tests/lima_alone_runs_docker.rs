//! The claim of DEC2 of the audit of Docker access: Lima alone, with no Colima and no `docker` client on the Mac, runs the engine's Docker on a
//! Mac, at the release the engine pins through Docker's install script (decision 203), at a size stated in bytes, and loses nothing the engine
//! reads of Colima (decisions 205 to 210, 413 to 416, 426, 427, 429, and 440).
//!
//! Each case fetches `limactl` at its pin through the engine's own fetch into the engine's folder of a home of its own, `zirbana-trial-lima-...`
//! under `/tmp`, since Lima refuses a socket path past 104 bytes, with `LIMA_HOME` at `lima/` of that folder, and Docker's install script at its
//! pin with its SHA-256 checked. Its guest is `zirbana-trial-lima` at 2 processors and 2 GiB, on Ubuntu 26.10 as Lima 2.3.0 pins it, which Lima's
//! cache under `~/Library/Caches/lima` already holds from `docker_installs_on_linux`, save the cases of smaller images, whose `HOME` for Lima is
//! the case's home, so their images arrive cold into a cache of their own. Every command names that home, the guest is deleted on every path out,
//! and each launchd case's agent, `zirbana.zirbana-trial-lima.local.lima`, is booted out first, its property list in that home and never in
//! `~/Library/LaunchAgents`, so the Mac's own Colima, Lima, Docker settings, and launchd jobs stay as they were. The cases run one at a time,
//! each printing the time of each step.
//!
//! The engine's file of the guest is the one `engine_written` gives: Lima's `data` provision places the script the engine fetched, a `system`
//! provision runs it at the release `param.release` names on each boot where Docker's package is at another, `docker.socket` is owned by the
//! guest's user as Lima's `docker-rootful` template owns it, and Docker's socket is forwarded to `sock/docker.sock` of the guest's folder.

#![cfg(target_os = "macos")]

use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::{env, thread};

use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding, SystemVersion, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions};
use futures::TryStreamExt as _;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};
use tokio::runtime::{Builder, Runtime};
use tokio::time::Instant;
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_drivers::docker::reached;
use zirbana_drivers::fetch::{Packed, fetched, installed};
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::guest::{file, pinned};
use zirbana_planner::supervisor::{Own, Status, files, kept, prefixed, status};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{Name, Os, Size};

/// The guest, and the backend of the launchd cases' agent.
const GUEST: &str = "zirbana-trial-lima";

/// The `PATH` a caller passes, holding no Lima and no Docker, and launchd's own search path (decision 232).
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// An image pinned by digest, whose `busybox` serves a folder over HTTP.
const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// Lima's base naming Ubuntu 26.10's server cloud image, 976734208 bytes, which Lima's cache on this Mac already holds.
const SERVER: &str = "template:_images/ubuntu-26.10";

/// What `limactl list --json` prints of the guest, its sizes in bytes as its file states them (`pkg/store/instance.go:130-138` at v2.3.0).
#[derive(Debug, Deserialize)]
struct Listed {
    status: String,
    cpus: u16,
    memory: u64,
    /// Absent where no host agent runs, since Lima writes it under `omitempty`.
    #[serde(rename = "hostAgentPID", default)]
    host_agent: Option<u32>,
    config: Config,
}

/// The guest's file as Lima merged it.
#[derive(Debug, Deserialize)]
struct Config {
    #[serde(default)]
    mounts: Vec<Value>,
}

/// Where Lima keeps the images it fetched.
#[derive(Debug, Clone, Copy)]
enum Cache {
    /// `~/Library/Caches/lima` of the Mac's user, which holds Ubuntu 26.10's server image already.
    Shared,
    /// `Library/Caches/lima` of the case's home, Lima reading `HOME` for it (`pkg/downloader/downloader.go:84-100`), so each image arrives cold.
    Own,
}

/// A home of the case's own, whose guest is deleted when dropped.
struct Home(TempDir, Cache);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    /// Docker's socket on the Mac, as the guest's file forwards it.
    fn socket(&self) -> PathBuf { self.folder().join(format!("lima/{GUEST}/sock/docker.sock")) }

    /// `limactl` of the engine's `bin/` under the engine's `LIMA_HOME` and the caller's `PATH`, with no terminal.
    fn limactl<I>(&self, arguments: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(self.folder().join("bin/limactl"));
        command.args(arguments).env("LIMA_HOME", self.folder().join("lima")).env("PATH", PATH).stdin(Stdio::null());
        if matches!(self.1, Cache::Own) {
            command.env("HOME", self.0.path());
        }
        command
    }

    /// What `limactl` printed, after it exited 0.
    fn ran<I>(&self, arguments: I) -> io::Result<String>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        printed(&mut self.limactl(arguments))
    }

    fn listed(&self) -> io::Result<Listed> {
        let printed = self.ran(["list", "--json", GUEST])?;
        serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&printed)).map_err(io::Error::other)
    }

    /// Fetches `limactl` at its pin, Lima's archive unpacked whole beside `bin` (decisions 413 and 414), and Docker's install script at its pin,
    /// whose text it returns.
    fn prepared(&self, runtime: &Runtime) -> io::Result<String> {
        let (url, sha256) = pinned(include_str!("../../crates/drivers/src/docker/lima.pin"), env::consts::ARCH).ok_or_else(|| io::Error::other("no pin of Lima names this architecture"))?;
        let script = NamedTempFile::new_in(self.0.path())?;
        runtime
            .block_on(async {
                installed(url, sha256, &self.folder(), "bin/limactl", Packed::Whole("./bin/limactl")).await?;
                fetched(SCRIPT, SCRIPT_SHA256, &mut tokio::fs::File::from_std(script.reopen()?)).await
            })
            .map_err(io::Error::other)?;
        fs_err::read_to_string(script.path())
    }

    /// Writes `instance` as the guest's file and runs `limactl <verb>` of it, `start` returning once Lima reads the guest ready.
    fn made(&self, verb: &str, instance: &Value) -> io::Result<()> {
        let file = self.0.path().join(format!("{GUEST}.yaml"));
        fs_err::write(&file, instance.to_string())?;
        self.ran([OsStr::new(verb), OsStr::new("--name"), OsStr::new(GUEST), OsStr::new("--tty=false"), file.as_os_str()]).map(drop)
    }

    /// Makes and starts the guest from the engine's own file of 2 processors and 2 GiB holding `script`, read from standard input as the driver
    /// hands it to `limactl`, and returns its Docker once it answers.
    fn engine_made(&self, runtime: &Runtime, script: &str) -> io::Result<(Docker, SystemVersion)> {
        let sized = zirbana_document::Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None };
        let mut child = self.limactl(["start", "--name", GUEST, "--tty=false", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        if let Some(mut input) = child.stdin.take() {
            input.write_all(file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, script).as_bytes())?;
        }
        let made = child.wait_with_output()?;
        made.status.success().ok_or_else(|| io::Error::other(format!("`limactl start -` exited {}: {}", made.status, String::from_utf8_lossy(&made.stderr))))?;
        self.answered(runtime, 120)
    }

    /// What a command of the guest's Docker printed to both its streams, beside its exit code, as the guest's user runs it.
    fn docker(&self, arguments: &[&str]) -> io::Result<(Option<i32>, String)> {
        let ran = self.limactl(iter::chain(["shell", "--workdir", "/", GUEST, "docker"], arguments.iter().copied())).output()?;
        Ok((ran.status.code(), format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr))))
    }

    /// The guest's Docker at the forwarded socket through the engine's own client, once it answers a version, within `seconds`.
    fn answered(&self, runtime: &Runtime, seconds: u16) -> io::Result<(Docker, SystemVersion)> {
        let docker = reached(&self.socket()).map_err(io::Error::other)?;
        let version = awaited(seconds, || Ok(runtime.block_on(docker.version())), Result::is_ok)?.map_err(io::Error::other)?;
        Ok((docker, version))
    }

    /// The guest kernel's id of its current boot, which a reboot changes.
    fn booted(&self) -> io::Result<String> { self.ran(["shell", "--workdir", "/", GUEST, "cat", "/proc/sys/kernel/random/boot_id"]).map(|id| id.trim_end().to_owned()) }

    /// The last lines journald kept of the guest's boot before this one, which an orderly shutdown ends with `Journal stopped`.
    fn journal(&self) -> io::Result<String> { self.ran(["shell", "--workdir", "/", GUEST, "sudo", "journalctl", "--boot=-1", "--output=cat", "--lines=4", "--no-pager"]) }
}

impl Drop for Home {
    fn drop(&mut self) {
        let deleted = fs_err::exists(self.folder().join("bin/limactl"))
            .and_then(|fetched| if fetched && self.ran(["list", "--quiet"])?.lines().any(|line| line == GUEST) { self.ran(["delete", "--force", GUEST]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

/// The guest's agent in `gui/<uid>`, its property list in the home, booted out when dropped, before the home's guest is deleted.
struct Agent {
    domain: String,
    label: String,
    file: PathBuf,
}

impl Agent {
    fn new(home: &Home) -> io::Result<Self> {
        let label = format!("zirbana.{GUEST}.local.lima");
        fs_err::create_dir_all(kept(Scope::User, home.0.path(), Own::Log { name: &label }).parent().unwrap_or_else(|| home.0.path()))?;
        let domain = format!("gui/{}", printed(Command::new("id").arg("-u"))?.trim_end());
        let file = home.0.path().join(format!("{label}.plist"));
        Ok(Self { domain, label, file })
    }

    fn job(&self) -> String { format!("{}/{}", self.domain, self.label) }

    /// Writes the property list the engine writes for the daemon `lima` running `limactl` with `arguments` under `keep`, as `resolved` gives it on a
    /// Mac for the backend `zirbana-trial-lima`, and bootstraps it.
    fn bootstrapped(&self, home: &Home, arguments: &[&str], keep: &Value) -> io::Result<()> {
        let command = iter::once(home.folder().join("bin/limactl").display().to_string()).chain(arguments.iter().map(|word| (*word).to_owned())).collect::<Vec<_>>();
        let variables = BTreeMap::from([("LIMA_HOME", home.folder().join("lima").display().to_string()), ("PATH", PATH.to_owned())]);
        let document = json!({
            "schema": env!("CARGO_PKG_VERSION"),
            "backend": GUEST,
            "local": { "daemons": [{ "id": "daemon:lima", "command": command, "env": variables, "scope": "user", "keep": keep }] },
        });
        let Resources { containers: _, daemons, instances: _ } =
            resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Macos).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
        let [daemon]: [Daemon<Keep, Scope>; 1] = daemons.try_into().map_err(|daemons: Vec<_>| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
        let prefix = prefixed(&Name::try_new(GUEST).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?);
        let rendered = files(Os::Macos, &prefix, &daemon, home.0.path())?;
        fs_err::write(&self.file, rendered.into_values().next().ok_or(ErrorKind::NotFound)?)?;
        printed(Command::new("launchctl").args([OsStr::new("bootstrap"), OsStr::new(&self.domain), self.file.as_os_str()])).map(drop)
    }

    /// What `launchctl list` prints of the agent, read as its status (decision 233).
    fn supervised(&self) -> io::Result<Status> {
        let printed = Command::new("launchctl").args(["list", &self.label]).stdin(Stdio::null()).output()?;
        let exit = printed.status.code().ok_or_else(|| io::Error::other(format!("`launchctl list {}` ended by a signal", self.label)))?;
        status(Os::Macos, &self.label, exit, str::from_utf8(&printed.stdout).map_err(io::Error::other)?).map_err(io::Error::other)
    }

    fn booted_out(&self) -> io::Result<()> { printed(Command::new("launchctl").args(["bootout", &self.job()])).map(drop) }
}

impl Drop for Agent {
    fn drop(&mut self) {
        // `bootout` of a job no longer loaded exits 3 or 113, and the case ends either way.
        let booted = Command::new("launchctl").args(["bootout", &self.job()]).output();
        assert!(thread::panicking() || booted.is_ok(), "the case boots out {}: {booted:?}", self.job());
    }
}

/// What a program printed, after it exited 0, or its exit and output as an error.
fn printed(command: &mut Command) -> io::Result<String> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(io::Error::other)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// The first reading that `holds` accepts, read once a second for at most `seconds`, or the last reading where none does.
fn awaited<T>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    let mut last = read()?;
    for _ in 0..seconds {
        if holds(&last) {
            break;
        }
        thread::sleep(Duration::from_secs(1));
        last = read()?;
    }
    Ok(last)
}

/// The case's runtime, its home with Lima's cache where `cache` puts it, and the instant it began.
fn begun(cache: Cache) -> io::Result<(Runtime, Home, Instant)> {
    let home = tempfile::Builder::new().prefix("zirbana-trial-lima-").tempdir_in("/tmp")?;
    Ok((Builder::new_current_thread().enable_all().build()?, Home(home, cache), Instant::now()))
}

/// Writes one step of the case and the seconds since it began.
fn logged(began: Instant, step: &str) -> io::Result<()> { writeln!(io::stdout(), "{step} by {:.1} s", began.elapsed().as_secs_f64()) }

/// The guest's file the engine would write for Lima alone, as JSON, which Lima reads as YAML: the system Lima's `base` names, the `images` stated
/// ahead of its own, of which Lima boots the first of this architecture (`pkg/limatmpl/embed.go:201-249` at v2.3.0), `cpus` processors and
/// `memory` bytes, no mount and no containerd, Docker's install script `script` placed by Lima and run at `release` on each boot where Docker's
/// package is at another, `docker.socket` owned by the guest's user, and Docker's socket forwarded to the Mac (`templates/docker-rootful.yaml:28-38`,
/// `:62-64`).
fn engine_written(script: &str, release: &str, (cpus, memory): (u16, u64), base: &str, images: &Value) -> Value {
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    let raised = format!(
        "#!/bin/sh\nset -eu\ncase \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in 5:{{{{.Param.release}}}}-*) exit 0 ;; esac\nsh {INSTALL} --version {{{{.Param.release}}}}\n"
    );
    json!({
        "minimumLimaVersion": "2.0.0",
        "base": [base],
        "images": images,
        "cpus": cpus,
        "memory": memory.to_string(),
        "param": { "release": release },
        "containerd": { "system": false, "user": false },
        "provision": [
            { "mode": "data", "path": INSTALL, "content": script, "permissions": "755" },
            { "mode": "system", "script": raised },
            { "mode": "yq", "path": "/etc/systemd/system/docker.socket.d/override.conf", "format": "ini", "expression": ".Socket.SocketUser=\"{{.User}}\"" },
        ],
        "portForwards": [{ "guestSocket": "/var/run/docker.sock", "hostSocket": "{{.Dir}}/sock/docker.sock" }],
    })
}

/// Starts a container serving `marker` on port 80, published on a port the Mac holds free, and returns that port.
fn published(runtime: &Runtime, docker: &Docker, marker: &str) -> io::Result<u16> {
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let body = ContainerCreateBody {
        image: Some(IMAGE.to_owned()),
        cmd: Some(["sh", "-c", &format!("mkdir /www && echo '{marker}' > /www/index.html && exec httpd -f -p 80 -h /www")].map(str::to_owned).into()),
        exposed_ports: Some(vec!["80/tcp".to_owned()]),
        host_config: Some(HostConfig {
            port_bindings: Some(HashMap::from([("80/tcp".to_owned(), Some(vec![PortBinding { host_ip: None, host_port: Some(port.to_string()) }]))])),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    runtime
        .block_on(async {
            docker.create_image(Some(CreateImageOptions { from_image: Some(IMAGE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
            docker.create_container(Some(CreateContainerOptions { name: Some("zirbana-trial-lima-web".to_owned()), ..CreateContainerOptions::default() }), body).await?;
            docker.start_container("zirbana-trial-lima-web", None).await
        })
        .map_err(io::Error::other)?;
    Ok(port)
}

/// What the Mac reads at `address` and `port`, empty where Lima's forward is not yet in place or closes the connection.
fn page(address: IpAddr, port: u16) -> io::Result<String> {
    let read = TcpStream::connect((address, port)).and_then(|mut stream| {
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
        let mut page = String::new();
        stream.read_to_string(&mut page).map(|_| page)
    });
    read.or_else(|error| if matches!(error.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset) { Ok(String::new()) } else { Err(error) })
}

#[test]
fn the_engine_s_file_installs_the_pinned_release_through_the_pinned_script_on_debian_13() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    logged(began, "fetched")?;
    let (_, version) = home.engine_made(&runtime, &script)?;
    let system = home.ran(["shell", "--workdir", "/", GUEST, "sh", "-c", ". /etc/os-release && echo \"$PRETTY_NAME\""])?;
    logged(began, &format!("{} answered at Docker {} and API {}", system.trim_end(), version.version.as_deref().unwrap_or("unnamed"), version.api_version.as_deref().unwrap_or("unnamed")))?;
    let listed = home.listed()?;
    assert_eq!(
        (version.version.as_deref(), system.trim_end(), (listed.cpus, listed.memory), listed.config.mounts.len()),
        (Some(RELEASE), "Debian GNU/Linux 13 (trixie)", (2, 2 << 30), 0),
        "decisions 203 and 207: Docker {RELEASE} by the script at its pinned commit, on Debian 13 at the size the file states, with no mount"
    );
    Ok(())
}

#[test]
fn a_container_reaches_a_listener_on_the_mac_at_host_docker_internal() -> io::Result<()> {
    const MARKER: &str = "zirbana-trial-lima listens on the Mac";
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.engine_made(&runtime, &script)?;
    logged(began, "made from the engine's file")?;
    // A listener on the Mac at each address, answering one request with its marker while a container asks `host.docker.internal` for it.
    let reached = |address: Ipv4Addr| -> io::Result<(Option<i32>, String, bool)> {
        let listener = TcpListener::bind((address, 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://host.docker.internal:{}/", listener.local_addr()?.port());
        let mut asking =
            home.limactl(["shell", "--workdir", "/", GUEST, "docker", "run", "--rm", IMAGE, "wget", "-q", "-O", "-", "-T", "20", &url]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let mut answered = false;
        while asking.try_wait()?.is_none() {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false)?;
                    stream.write_all(format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{MARKER}", MARKER.len()).as_bytes())?;
                    answered = true;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
                Err(error) => return Err(error),
            }
        }
        let asked = asking.wait_with_output()?;
        Ok((asked.status.code(), format!("{}{}", String::from_utf8_lossy(&asked.stdout), String::from_utf8_lossy(&asked.stderr)), answered))
    };
    let (everywhere, loopback) = (reached(Ipv4Addr::UNSPECIFIED)?, reached(Ipv4Addr::LOCALHOST)?);
    logged(began, &format!("a listener on 0.0.0.0 gave {everywhere:?}, and one on 127.0.0.1 gave {loopback:?}"))?;
    assert_eq!(
        (everywhere.0, everywhere.1.contains(MARKER), everywhere.2),
        (Some(0), true, true),
        "decision 256: `hostResolver.hosts` maps `host.docker.internal` to `host.lima.internal`, which reaches an app on the Mac bound to 0.0.0.0"
    );
    Ok(())
}

#[test]
fn an_amd64_image_says_what_it_prints_in_a_guest_with_rosetta_off() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.engine_made(&runtime, &script)?;
    let (native, _) = home.docker(&["run", "--rm", IMAGE, "uname", "-m"])?;
    let (exit, said) = home.docker(&["run", "--rm", "--platform", "linux/amd64", IMAGE, "uname", "-m"])?;
    let handlers = home.ran(["shell", "--workdir", "/", GUEST, "sh", "-c", "ls /proc/sys/fs/binfmt_misc"])?;
    logged(
        began,
        &format!("the native image exited {native:?}, the amd64 one exited {exit:?} and printed:\n{said}\nhandlers registered: {}", handlers.split_whitespace().collect::<Vec<_>>().join(" ")),
    )?;
    assert_eq!(
        (native, exit != Some(0), said.contains("exec format error"), handlers.contains("rosetta") || handlers.contains("qemu")),
        (Some(0), true, true, false),
        "decision 516: with Rosetta off and no emulator an amd64 program fails as the kernel refuses its format, where the guest's own runs"
    );
    Ok(())
}

#[test]
fn lima_s_own_docker_template_answers_the_engine_with_the_release_docker_serves_that_day() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    home.prepared(&runtime)?;
    logged(began, "fetched")?;
    // Lima's own template on the image the engine's file names, which comes first of the merged images for this architecture: its provision
    // runs `curl -fsSL https://get.docker.com | sh` with no release.
    let template = json!({ "base": [SERVER, "template:docker-rootful"], "cpus": 2, "memory": (2_u64 << 30).to_string() });
    home.made("start", &template)?;
    logged(began, "started by Lima's docker-rootful template")?;
    let (_, version) = home.answered(&runtime, 60)?;
    logged(began, &format!("Docker {} at API {} answered", version.version.as_deref().unwrap_or("unnamed"), version.api_version.as_deref().unwrap_or("unnamed")))?;
    let listed = home.listed()?;
    assert_eq!((listed.status.as_str(), listed.cpus, listed.memory), ("Running", 2, 2 << 30), "the template's guest at the size its file states");
    assert_matches!(version.version, Some(_), "Docker names its release at the forwarded socket");
    Ok(())
}

#[test]
fn the_pinned_release_answers_the_engine_and_a_published_port_answers_on_the_mac() -> io::Result<()> {
    const MARKER: &str = "zirbana-trial-lima serves";
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    logged(began, "fetched")?;
    home.made("start", &engine_written(&script, RELEASE, (2, 2 << 30), SERVER, &json!([])))?;
    logged(began, "started by the engine's file")?;
    let (docker, version) = home.answered(&runtime, 60)?;
    logged(began, &format!("Docker {} at API {} answered", version.version.as_deref().unwrap_or("unnamed"), version.api_version.as_deref().unwrap_or("unnamed")))?;
    assert_eq!(version.version.as_deref(), Some(RELEASE), "decision 203: the release the engine pins, through the engine's client at API 1.53");
    let listed = home.listed()?;
    assert_eq!((listed.status.as_str(), listed.config.mounts.len()), ("Running", 0), "no folder of the Mac mounted, as `--mount none` gives under Colima");
    // A published port, reached from the Mac at `127.0.0.1` as Colima's forward reaches one (`docs/research/reachability.md` section 02).
    let port = published(&runtime, &docker, MARKER)?;
    let served = awaited(30, || page(IpAddr::V4(Ipv4Addr::LOCALHOST), port), |page| page.contains(MARKER))?;
    logged(began, &format!("port {port} answered on the Mac"))?;
    assert!(served.contains(MARKER), "the published port answers at 127.0.0.1:{port} on the Mac: {served:?}");
    Ok(())
}

#[test]
fn a_guest_resized_and_raised_by_its_file_keeps_its_volume_and_image() -> io::Result<()> {
    /// A release of Docker's repository for Ubuntu 26.10 older than the one the engine pins, whose oldest is 29.9.1
    /// (`download.docker.com/linux/ubuntu/dists/stonking/stable/binary-arm64/Packages` on 2026-11-24).
    const OLDER: &str = "29.9.3";
    /// The volume made before a change of the guest, read after it.
    const KEPT: &str = "zirbana-trial-lima-kept";
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.made("start", &engine_written(&script, OLDER, (2, 2 << 30), SERVER, &json!([])))?;
    let (docker, version) = home.answered(&runtime, 60)?;
    logged(began, &format!("started at Docker {}", version.version.as_deref().unwrap_or("unnamed")))?;
    assert_eq!(version.version.as_deref(), Some(OLDER), "a guest whose file names an older release runs it, and answers the engine's API 1.53");
    runtime
        .block_on(async {
            docker.create_image(Some(CreateImageOptions { from_image: Some(IMAGE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
            docker.create_volume(VolumeCreateRequest { name: Some(KEPT.to_owned()), ..VolumeCreateRequest::default() }).await
        })
        .map_err(io::Error::other)?;
    let sizes = |listed: &Listed| (listed.status.clone(), listed.cpus, listed.memory);
    assert_eq!(sizes(&home.listed()?), ("Running".to_owned(), 2, 2 << 30), "Lima lists a running guest's size in the bytes its file states");
    home.ran(["stop", GUEST])?;
    logged(began, "stopped")?;
    assert_eq!(sizes(&home.listed()?), ("Stopped".to_owned(), 2, 2 << 30), "Lima lists a stopped guest's size, where `colima status` exits 1");

    // Apple's Virtualization framework refuses a memory that is no whole MiB, which Lima passes on in bytes (`pkg/driver/vz/vm_darwin.go:379-388`).
    home.ran(["edit", "--tty=false", "--set", ".memory = \"2147483649\"", GUEST])?;
    let refused = home.limactl(["start", "--tty=false", GUEST]).output()?;
    // The host agent writes Apple's reason as its last line, after the start that reads its exit has returned.
    let said = awaited(10, || fs_err::read_to_string(home.folder().join(format!("lima/{GUEST}/ha.stderr.log"))), |said| said.contains("level\":\"fatal"))?;
    assert_eq!(
        (refused.status.success(), said.contains("is not a multiple of 1 megabyte"), sizes(&home.listed()?)),
        (false, true, ("Stopped".to_owned(), 2, (2 << 30) + 1)),
        "decision 426's rounding to whole MiB stays: 2 GiB and one byte is refused, and the guest stays stopped at what its file states, where Lima said\n{said}"
    );

    // One edit of the file, a size of 1.5 GiB and one processor and the engine's release, applied by the next start.
    home.ran(["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "--set", &format!(".param.release = \"{RELEASE}\""), GUEST])?;
    let restarted = Instant::now();
    home.ran(["start", "--tty=false", GUEST])?;
    let (raised, at) = home.answered(&runtime, 60)?;
    logged(began, &format!("restarted in {:.1} s at Docker {}", restarted.elapsed().as_secs_f64(), at.version.as_deref().unwrap_or("unnamed")))?;
    let (info, volume, image) = runtime.block_on(async { (raised.info().await, raised.inspect_volume(KEPT).await, raised.inspect_image(IMAGE).await) });
    let info = info.map_err(io::Error::other)?;
    logged(began, &format!("the guest's Docker reads {} processors and {} bytes", info.ncpu.unwrap_or_default(), info.mem_total.unwrap_or_default()))?;
    assert_eq!(sizes(&home.listed()?), ("Running".to_owned(), 1, 1_610_612_736), "the restarted guest at the size its edited file states");
    assert_eq!((at.version.as_deref(), info.ncpu), (Some(RELEASE), Some(1)), "the edited release raised in place by the next boot's provision, on one processor");
    assert_eq!((volume.map_err(io::Error::other)?.name, image.map_err(io::Error::other)?.id.is_some()), (KEPT.to_owned(), true), "the volume and the image made before the change are there after it");
    Ok(())
}

#[test]
fn two_starts_at_once_leave_one_host_agent_and_one_start_that_does_not_end_well() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.made("create", &engine_written(&script, RELEASE, (2, 2 << 30), SERVER, &json!([])))?;
    let starting = || home.limactl(["start", "--tty=false", GUEST]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
    let mut starts: [Child; 2] = [starting()?, starting()?];
    let running = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 600)?;
    logged(began, "the guest answers")?;
    // Each start's exit, read once a second for 120 seconds after the guest answers, which outlasts the 31 seconds a lone start took past that
    // to read its guest ready, and `None` for a start still waiting then.
    let ended = |child: &mut Child| awaited(120, || child.try_wait(), Option::is_some);
    let [first, second] = &mut starts;
    let exits = [ended(first)?, ended(second)?];
    let mut said = String::new();
    for start in &mut starts {
        if start.try_wait()?.is_none() {
            start.kill()?;
        }
        start.wait()?;
        start.stderr.take().map_or(Ok(0), |mut stderr| stderr.read_to_string(&mut said))?;
    }
    // Lima names the pid file by its resolved path, `/private/tmp` for `/tmp`.
    let pid_file = fs_err::canonicalize(home.folder())?.join(format!("lima/{GUEST}/ha.pid"));
    let agents = Command::new("pgrep").arg("-f").arg(format!("hostagent --pidfile {}", pid_file.display())).output()?;
    let shown = exits.map(|exit| exit.map_or_else(|| "still waiting".to_owned(), |status| status.to_string()));
    writeln!(io::stdout(), "starts {}, host agents {}, what the starts said:\n{said}", shown.join(" and "), String::from_utf8_lossy(&agents.stdout).lines().count())?;
    assert_eq!((running.host_agent.is_some(), String::from_utf8_lossy(&agents.stdout).lines().count()), (true, 1), "Lima's pid file of the host agent keeps one guest of one name");
    assert!(
        exits.iter().any(|exit| exit.is_none_or(|status| !status.success())),
        "decision 415 stays: Lima holds no lock a second start waits on, so one start fails or is still waiting, where they ended {}",
        shown.join(" and ")
    );
    Ok(())
}

#[test]
fn a_killed_agent_s_guest_is_booted_again_by_its_relaunch() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.made("create", &engine_written(&script, RELEASE, (2, 2 << 30), SERVER, &json!([])))?;
    let agent = Agent::new(&home)?;
    logged(began, "fetched and created")?;
    // `limactl start --foreground` runs Lima's host agent in the agent's own process (`pkg/instance/start_unix.go:20-50` at v2.3.0).
    let bootstrapped = || agent.bootstrapped(&home, &["start", "--foreground", "--tty=false", GUEST], &json!({}));

    // The agent's run boots the guest, and the process launchd holds is Lima's host agent.
    bootstrapped()?;
    let first = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 600)?;
    logged(began, "started by the agent")?;
    assert_eq!(agent.supervised()?, Status::Running { pid: NonZero::new(first.host_agent.unwrap_or_default()).ok_or_else(|| io::Error::other("no host agent"))? }, "launchd holds the host agent");

    // A reload with another size: `bootout` sends `SIGTERM`, which the host agent takes as a stop of its guest, and the next bootstrap starts it at
    // the size of its edited file (decision 440).
    let stopping = Instant::now();
    agent.booted_out()?;
    let stopped = awaited(60, || home.listed(), |listed| listed.status == "Stopped")?;
    // The host agent writes its own output to `ha.stderr.log` of the guest's folder, and Lima's vz driver writes `vm state change: stopped` once
    // the guest shut itself down, which it waits 30 seconds for (`pkg/driver/vz/vz_driver_darwin.go:535-566`), where launchd sends `SIGKILL`
    // after the agent's `ExitTimeOut` of 10 seconds.
    let said = fs_err::read_to_string(home.folder().join(format!("lima/{GUEST}/ha.stderr.log")))?;
    let shut = ["Received SIGTERM", "Shutting down VZ", "vm state change: stopped"].map(|line| format!("`{line}` {}", said.matches(line).count()));
    logged(began, &format!("guest {} {:.1} s after `bootout`, the host agent writing {}", stopped.status, stopping.elapsed().as_secs_f64(), shut.join(", ")))?;
    assert_eq!(stopped.status, "Stopped", "launchd's `SIGTERM`, or its `SIGKILL` after `ExitTimeOut`, ends the guest");
    home.ran(["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", GUEST])?;
    bootstrapped()?;
    let reloaded = awaited(120, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 60)?;
    logged(began, "reloaded at 1 processor and 1.5 GiB")?;
    assert_eq!((reloaded.cpus, reloaded.memory), (1, 1_610_612_736), "decision 440: the reloaded agent's guest at its edited size");

    // The claim under trial [18]'s journey: a `SIGKILL` of the agent kills the host agent and the guest inside its process, and launchd's next
    // run boots the guest again under a new host agent, where Colima's guest ran on.
    let (before, killing) = (home.booted()?, Instant::now());
    printed(Command::new("launchctl").args(["kill", "SIGKILL", &agent.job()]))?;
    let relaunched = awaited(120, || home.listed(), |listed| listed.status == "Running" && listed.host_agent.is_some_and(|pid| pid != reloaded.host_agent.unwrap_or_default()))?;
    home.answered(&runtime, 60)?;
    let after = home.booted()?;
    logged(began, &format!("answered again {:.1} s after the kill", killing.elapsed().as_secs_f64()))?;
    assert_eq!(
        (relaunched.status.as_str(), before == after, agent.supervised()?),
        ("Running", false, Status::Running { pid: NonZero::new(relaunched.host_agent.unwrap_or_default()).ok_or_else(|| io::Error::other("no host agent"))? }),
        "the kill ended the guest's boot, and launchd's relaunch holds a new host agent that booted it again"
    );
    Ok(())
}

#[test]
fn an_agent_of_plain_starts_leaves_its_guest_to_its_own_host_agent_and_a_planned_stop_shuts_it_down_in_order() -> io::Result<()> {
    let (runtime, home, began) = begun(Cache::Shared)?;
    let script = home.prepared(&runtime)?;
    home.made("create", &engine_written(&script, RELEASE, (2, 2 << 30), SERVER, &json!([])))?;
    let agent = Agent::new(&home)?;
    // `limactl start` with no `--foreground` starts the host agent under `Setpgid` and no new session, and returns once the guest is ready
    // (`pkg/instance/start.go:298-317`, `pkg/executil/opts_others.go:12-15`), so the host agent holds a process group of its own, which launchd's
    // kill of the job's group at its exit does not reach (`launchd.plist(5)`, `AbandonProcessGroup`). A run that finds the guest running says so and
    // exits 0 (`cmd/limactl/start.go:626-630`), and `restart: 'always'` runs it again after each exit, every 10 seconds at launchd's default
    // `ThrottleInterval`, so a host agent that died is started again.
    let bootstrapped = || agent.bootstrapped(&home, &["start", "--tty=false", GUEST], &json!({ "restart": "always" }));
    bootstrapped()?;
    let first = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    let (started, _) = home.answered(&runtime, 600)?;
    logged(began, "started by the agent")?;
    // A volume made one second before each event, and whether it is there after.
    let written = |docker: &Docker, name: &str| {
        runtime.block_on(docker.create_volume(VolumeCreateRequest { name: Some(name.to_owned()), ..VolumeCreateRequest::default() })).map_err(io::Error::other)?;
        thread::sleep(Duration::from_secs(1));
        io::Result::Ok(())
    };
    let kept_volume = |docker: &Docker, name: &str| runtime.block_on(docker.inspect_volume(name)).is_ok();

    // A kill of the job's own process, caught while one of its runs holds one, every 20 milliseconds for at most two minutes.
    let unkilled = home.booted()?;
    written(&started, "zirbana-trial-lima-job")?;
    let killed = iter::repeat_with(|| {
        thread::sleep(Duration::from_millis(20));
        io::Result::Ok(matches!(agent.supervised()?, Status::Running { pid: _ }) && Command::new("launchctl").args(["kill", "SIGKILL", &agent.job()]).output()?.status.success())
    })
    .take(6000)
    .find(|caught| !matches!(caught, Ok(false)))
    .transpose()?
    .unwrap_or(false);
    thread::sleep(Duration::from_secs(12));
    let (job_killed, after_job) = (home.booted()?, home.listed()?);
    logged(began, &format!("a run of the job killed: {killed}, the guest's boot kept: {}", unkilled == job_killed))?;
    assert_eq!(
        (killed, unkilled == job_killed, after_job.host_agent == first.host_agent, kept_volume(&started, "zirbana-trial-lima-job")),
        (true, true, true, true),
        "a kill of the job's run leaves the host agent, the guest's boot, and a volume written a second before"
    );

    // A kill of the host agent ends the guest with it, and the agent's next run boots it again.
    written(&started, "zirbana-trial-lima-host-agent")?;
    let killing = Instant::now();
    printed(Command::new("kill").args(["-KILL", &first.host_agent.unwrap_or_default().to_string()]))?;
    let again = awaited(120, || home.listed(), |listed| listed.status == "Running" && listed.host_agent.is_some_and(|pid| Some(pid) != first.host_agent))?;
    let (rebooted, _) = home.answered(&runtime, 120)?;
    let (agent_killed, cut) = (home.booted()?, home.journal()?);
    let survived = kept_volume(&rebooted, "zirbana-trial-lima-host-agent");
    logged(began, &format!("answered again {:.1} s after the host agent's kill, the volume kept: {survived}, its last boot ending:\n{cut}", killing.elapsed().as_secs_f64()))?;
    assert_eq!((job_killed == agent_killed, cut.contains("Journal stopped")), (false, false), "the host agent's kill ends the guest's boot unordered, and the agent's next run boots it");

    // `bootout` stops a job that holds no process past its runs, and leaves the host agent and its guest.
    written(&rebooted, "zirbana-trial-lima-bootout")?;
    agent.booted_out()?;
    thread::sleep(Duration::from_secs(12));
    let (left, after_bootout) = (home.booted()?, home.listed()?);
    logged(began, &format!("booted out, the guest's boot kept: {}", agent_killed == left))?;
    assert_eq!(
        (agent.supervised()?, agent_killed == left, after_bootout.host_agent == again.host_agent, kept_volume(&rebooted, "zirbana-trial-lima-bootout")),
        (Status::Unloaded, true, true, true),
        "`bootout` leaves the host agent, the guest's boot, and a volume written a second before"
    );

    // A planned restart under the agent (decision 440): `limactl stop`, which waits for the guest to shut itself down, an edit of the size, and the
    // agent's bootstrap again.
    let stopping = Instant::now();
    home.ran(["stop", GUEST])?;
    let said = fs_err::read_to_string(home.folder().join(format!("lima/{GUEST}/ha.stderr.log")))?;
    logged(began, &format!("stopped in {:.1} s", stopping.elapsed().as_secs_f64()))?;
    home.ran(["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", GUEST])?;
    bootstrapped()?;
    let reloaded = awaited(120, || home.listed(), |listed| listed.status == "Running")?;
    let (restarted, _) = home.answered(&runtime, 120)?;
    let orderly = home.journal()?;
    logged(began, &format!("reloaded at 1 processor and 1.5 GiB, the last boot ending:\n{orderly}"))?;
    assert_eq!(
        (said.contains("vm state change: stopped"), orderly.contains("Journal stopped"), (reloaded.cpus, reloaded.memory), kept_volume(&restarted, "zirbana-trial-lima-bootout")),
        (true, true, (1, 1_610_612_736), true),
        "`limactl stop` waits for the guest to shut down in order, and the reloaded agent's guest holds its edited size and its volumes"
    );
    Ok(())
}

#[rstest]
// Ubuntu 26.10's minimal cloud image as Lima 2.3.0's `_images/ubuntu-26.10` pins it, under that base for its settings.
#[case::ubuntu_26_10_minimal(
    "template:_images/ubuntu-26.10",
    json!([{
        "location": "https://cloud-images.ubuntu.com/minimal/releases/stonking/release-20261019/ubuntu-26.10-minimal-cloudimg-arm64.img",
        "arch": "aarch64",
        "digest": "sha256:f3590bd748db86b9e4fa298fef266105d06eea7e78d63f1a653cd458681f9bfc",
    }])
)]
// Ubuntu 26.04's minimal cloud image, as `_images/ubuntu-26.04` pins it, the release `docker-rootful`'s `ubuntu-lts` names.
#[case::ubuntu_26_04_minimal(
    "template:_images/ubuntu-26.04",
    json!([{
        "location": "https://cloud-images.ubuntu.com/minimal/releases/resolute/release-20261105/ubuntu-26.04-minimal-cloudimg-arm64.img",
        "arch": "aarch64",
        "digest": "sha256:750d9f0c077e64734b664d357859d1de97c29d07fa126ac602ce9a939c94eac7",
    }])
)]
// Debian 13's `genericcloud` image, the first `_images/debian-13` names.
#[case::debian_13_genericcloud("template:_images/debian-13", json!([]))]
#[test]
fn a_smaller_image_gives_the_pinned_release_with_its_ports_on_loopback_alone(#[case] base: &str, #[case] images: Value) -> io::Result<()> {
    const MARKER: &str = "zirbana-trial-lima serves";
    let (runtime, home, began) = begun(Cache::Own)?;
    let script = home.prepared(&runtime)?;
    home.made("start", &engine_written(&script, RELEASE, (2, 2 << 30), base, &images))?;
    let (docker, version) = home.answered(&runtime, 120)?;
    let system = home.ran(["shell", "--workdir", "/", GUEST, "sh", "-c", ". /etc/os-release && echo \"$PRETTY_NAME\""])?;
    // The bytes Lima fetched into the home's own cache, each image's file `data` (`pkg/downloader/downloader.go`).
    let fetched = fs_err::read_dir(home.0.path().join("Library/Caches/lima/download/by-url-sha256"))?
        .map(|entry| entry.and_then(|entry| fs_err::metadata(entry.path().join("data"))).map(|metadata| metadata.len()))
        .sum::<io::Result<u64>>()?;
    logged(began, &format!("{} from {fetched} bytes fetched answered at Docker {}", system.trim_end(), version.version.as_deref().unwrap_or("unnamed")))?;
    let listed = home.listed()?;
    let port = published(&runtime, &docker, MARKER)?;
    let served = awaited(30, || page(IpAddr::V4(Ipv4Addr::LOCALHOST), port), |page| page.contains(MARKER))?;
    // The Mac's own address on its network, the one its route to an outside address leaves from, where Lima forwards no port: its rules name
    // `127.0.0.1` unless a file states a `hostIP` (`templates/default.yaml:540-590`).
    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| socket.connect(("192.0.2.1", 9)).and_then(|()| socket.local_addr()))?.ip();
    let elsewhere = page(outward, port)?;
    logged(began, &format!("port {port} answered on 127.0.0.1, and on {outward} read {:?}", elsewhere.len()))?;
    assert_eq!(
        (version.version.as_deref(), listed.config.mounts.len(), served.contains(MARKER), elsewhere.is_empty()),
        (Some(RELEASE), 0, true, true),
        "{base}: the pinned release, no mount, and a published port on the Mac's loopback alone"
    );
    Ok(())
}

#[test]
fn a_home_passes_lima_s_socket_check_by_the_length_of_its_guest_s_folder() -> io::Result<()> {
    /// Where `LIMA_HOME` sits.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Place {
        /// `<home>/.zirbana/lima`.
        Nested,
        /// A short folder of its own, outside the home.
        Own,
        /// A short link to `<home>/.zirbana/lima`.
        Linked,
    }
    let (runtime, tools, _) = begun(Cache::Shared)?;
    let script = tools.prepared(&runtime)?;
    let file = tools.0.path().join("guest.yaml");
    fs_err::write(&file, engine_written(&script, RELEASE, (2, 2 << 30), SERVER, &json!([])).to_string())?;
    let room = tempfile::Builder::new().prefix("zl").tempdir_in("/private/tmp")?;
    // A home of exactly `length` bytes: a folder under `room` padded with `x`.
    let home = |length: usize| {
        let named = format!("{}/{length}", room.path().display());
        let home = format!("{named}{}", "x".repeat(length.saturating_sub(named.len())));
        fs_err::create_dir_all(format!("{home}/.zirbana/lima")).map(|()| home)
    };
    // Lima refuses a guest whose `<LIMA_HOME>/<name>/ssh.sock` and 17 spare bytes reach 104 bytes, its `LIMA_HOME` read through its links first
    // (`pkg/instance/create.go:41-46`, `pkg/limatype/dirnames/dirnames.go:25-46`, `pkg/limatype/filenames/filenames.go:102-110`), so a home under
    // `.zirbana/lima` serves to 55 bytes with the guest `zirbana` and to 60 with `zb`.
    let rows = [
        (41, Place::Nested, "zirbana", true),
        (55, Place::Nested, "zirbana", true),
        (56, Place::Nested, "zirbana", false),
        (68, Place::Nested, "zirbana", false),
        (100, Place::Nested, "zirbana", false),
        (41, Place::Nested, "zb", true),
        (60, Place::Nested, "zb", true),
        (61, Place::Nested, "zb", false),
        (68, Place::Nested, "zb", false),
        (100, Place::Nested, "zb", false),
        (41, Place::Own, "zirbana", true),
        (68, Place::Own, "zirbana", true),
        (100, Place::Own, "zirbana", true),
        (100, Place::Linked, "zb", false),
    ];
    let seen = rows
        .iter()
        .enumerate()
        .map(|(index, &(length, place, name, _))| {
            let home = home(length)?;
            let lima = match place {
                Place::Nested => format!("{home}/.zirbana/lima"),
                Place::Own => format!("{}/o{index}", room.path().display()),
                Place::Linked => {
                    let link = format!("{}/s{index}", room.path().display());
                    fs_err::os::unix::fs::symlink(format!("{home}/.zirbana/lima"), &link)?;
                    link
                }
            };
            let made = Command::new(tools.folder().join("bin/limactl"))
                .args([OsStr::new("create"), OsStr::new("--name"), OsStr::new(name), OsStr::new("--tty=false"), file.as_os_str()])
                .env("LIMA_HOME", &lima)
                .env("PATH", PATH)
                .stdin(Stdio::null())
                .output()?;
            let said = String::from_utf8_lossy(&made.stderr);
            writeln!(io::stdout(), "home of {length} bytes, `LIMA_HOME` {lima}, guest {name}: created {}", made.status.success())?;
            match (made.status.success(), said.contains("must be less than UNIX_PATH_MAX")) {
                (true, _) => Ok((length, place, name, true)),
                (false, true) => Ok((length, place, name, false)),
                (false, false) => Err(io::Error::other(format!("`limactl create` failed otherwise than by its socket check: {said}"))),
            }
        })
        .collect::<io::Result<Vec<_>>>()?;
    assert_eq!(seen, rows, "Lima creates a guest where its folder and `ssh.sock` with 17 spare bytes stay under 104 bytes");
    Ok(())
}
