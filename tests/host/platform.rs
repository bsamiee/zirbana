use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::{env, thread};

use axum::Router;
use itertools::Itertools;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::process;
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL};
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::Project;
use zirbana_filesystem::existing;
use zirbana_state::Files;

use crate::support::{BUSYBOX, ENGINE, Report, home, link_sdk, succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

struct Mac {
    home: PathBuf,
    root: PathBuf,
    backend: Name,
    project: Project,
    _folder: TempDir,
}

impl Mac {
    fn new(purpose: &str) -> Result<Self, Box<dyn Error>> {
        let folder = home()?;
        let home = fs_err::canonicalize(folder.path())?;
        let (root, backend) = (home.join("checkout"), Name::try_new(unique(purpose))?);
        fs_err::create_dir(&root)?;
        link_sdk(&home)?;
        let project = checkout(&backend, &root);
        Ok(Self { home, root, backend, project, _folder: folder })
    }

    fn path(&self, location: Location<'_>) -> PathBuf { EngineHome::User(&self.home).path(location) }

    fn agents(&self) -> PathBuf { self.home.join("Library/LaunchAgents") }

    async fn apply(&self, local: &Value) -> Result<(), Box<dyn Error>> {
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "local": local });
        fs_err::write(self.root.join("backend.ts"), format!("export default {document};\n"))?;
        let mut command = process::Command::new(ENGINE);
        command.args(["apply", "--json"]).current_dir(&self.root).stdin(Stdio::null()).kill_on_drop(true);
        command.env_clear().envs(env::var_os("PATH").map(|path| ("PATH", path))).env("HOME", &self.home);
        Report::read(&timeout(Duration::from_mins(5), command.output()).await??)?.whole()
    }

    async fn port(&self, container: &str) -> Result<NonZero<u16>, Box<dyn Error>> {
        let (container, files) = (container.parse::<Address>()?, Files::new(self.path(Location::Checkout { project: &self.project.name })));
        let state = ClaimStore::new(files, &self.backend, None).read(&literal!(Name, LOCAL)).await?;
        let recorded = state.checkout.and_then(|checkout| checkout.container_ports.get(&container).copied());
        Ok(recorded.ok_or_else(|| format!("no port of {container} is recorded"))?)
    }

    fn limactl(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(self.path(Location::Limactl));
        command.args(arguments).env("LIMA_HOME", self.path(Location::Lima)).stdin(Stdio::null());
        command
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        const LEAVE: &str = r#"for agent in "$1"/*.plist; do
            job=$(basename "$agent" .plist)
            launchctl bootout --wait "gui/$(id -u)/$job" || launchctl bootout --wait "user/$(id -u)/$job"
        done"#;
        drop(Command::new("/bin/sh").args(["-c", LEAVE, "sh"]).arg(self.agents()).output());
        let guest = existing(fs_err::metadata(self.path(Location::Guest)));
        let deleted = guest.and_then(|guest| guest.map(|_| self.limactl(&["delete", "--force", LIMA_INSTANCE]).output()).transpose());
        let is_gone = deleted.as_ref().is_ok_and(|output| output.as_ref().is_none_or(|output| output.status.success()));
        assert!(is_gone || thread::panicking(), "the guest in {} is still there: {deleted:?}", self.home.display());
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn until<T>(observe: impl AsyncFn() -> Result<Option<T>, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let observing = async {
        loop {
            match observe().await? {
                Some(value) => break Ok(value),
                None => sleep(Duration::from_millis(100)).await,
            }
        }
    };
    timeout(Duration::from_secs(30), observing).await?
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_daemon_of_a_checkout_runs_each_build_of_its_program_and_leaves_with_its_declaration() -> Result<(), Box<dyn Error>> {
    const LOADED: &str = r#"launchctl print "gui/$(id -u)/$1" || launchctl print "user/$(id -u)/$1""#;
    let mac = Mac::new("daemon")?;
    let (program, log, label) = (mac.root.join("sample"), mac.home.join("runs"), format!("{}sample", service_prefix(&mac.project)));
    let build = |word: &str| fs_err::write(&program, format!("#!/bin/sh\necho {word} >>'{}'\nexec sleep 600\n", log.display()));
    let runs = async |last: &str| until(async || Ok::<_, Box<dyn Error>>(existing(fs_err::read_to_string(&log))?.filter(|runs| runs.lines().last() == Some(last)))).await;
    let installed = || -> io::Result<[bool; 3]> {
        let is_loaded = Command::new("/bin/sh").args(["-c", LOADED, "sh", &label]).output()?.status.success();
        Ok([is_loaded, fs_err::exists(mac.agents().join(format!("{label}.plist")))?, fs_err::exists(mac.path(Location::Programs).join(&label))?])
    };
    let sample = json!({ "daemons": [{ "id": "daemon:sample", "command": ["sample"], "binary": { "file": "./sample" } }] });
    build("first")?;
    mac.apply(&sample).await?;
    assert_eq!(runs("first").await?, "first\n");
    mac.apply(&sample).await?;
    build("second")?;
    mac.apply(&sample).await?;
    assert_eq!(runs("second").await?, "first\nsecond\n", "an apply that changes nothing starts nothing");
    assert_eq!(installed()?, [true; 3], "its job, its unit and its copy of the program");
    mac.apply(&json!({ "daemons": [{ "id": "daemon:sample", "command": ["/usr/bin/tail", "-f", "/dev/null"] }] })).await?;
    assert_eq!((installed()?, fs_err::exists(&program)?), ([true, true, false], true), "a program of the Mac needs no copy, and the file in the checkout stays");

    mac.apply(&json!({})).await?;
    assert_eq!(installed()?, [false; 3], "its job, its unit and its copy of the program");
    Ok(())
}

#[tokio::test]
async fn a_mac_without_docker_gets_a_guest_whose_containers_and_data_outlast_a_resize() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = r#"echo "$(nproc) $(cat /proc/sys/kernel/random/boot_id) $(wget -qO- -T 20 "$GREETER")" >>/starts/index.html && exec httpd -f -p 8080 -h /starts"#;
    let mac = Mac::new("guest")?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let greeter = format!("http://host.docker.internal:{}/", listener.local_addr()?.port());
    let _greeting = AbortOnDropHandle::new(tokio::spawn(axum::serve(listener, Router::new().fallback(async || "mac")).into_future()));
    let apply = async |cpus: u16, memory: &str| {
        let keep = json!({ "ready": { "http": "/" }, "stop": { "signal": "KILL" } });
        let web =
            json!({ "id": "container:web", "image": BUSYBOX, "command": ["sh", "-c", SERVE], "env": { "GREETER": greeter }, "port": 8080, "mounts": { "/starts": "volume:starts" }, "keep": keep });
        mac.apply(&json!({ "docker": { "cpus": cpus, "memory": memory }, "volumes": [{ "id": "volume:starts" }], "containers": [web] })).await
    };
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
    let starts = async || -> Result<Vec<(u16, Uuid, String)>, Box<dyn Error>> {
        let url = format!("http://{}:{}/", Ipv4Addr::LOCALHOST, mac.port("container:web").await?);
        let page = until(async || match client.get(&url).send().await {
            Err(error) if error.is_connect() || error.is_request() => Ok::<_, Box<dyn Error>>(None),
            answer => Ok(Some(answer?.error_for_status()?.text().await?)),
        });
        let start = |line: &str| -> Result<_, Box<dyn Error>> {
            let [cpus, boot, greeting] = line.split(' ').collect_array().ok_or_else(|| format!("a start of the container wrote {line:?}"))?;
            Ok((cpus.parse()?, boot.parse()?, greeting.to_owned()))
        };
        page.await?.lines().map(start).collect()
    };
    apply(2, "2GiB").await?;
    let created = starts().await?;
    assert_matches!(created.as_slice(), [(2, _, greeting)] if greeting == "mac", "{created:?}");
    apply(2, "2GiB").await?;
    assert_eq!(starts().await?, created, "an apply that changes nothing restarts nothing");
    apply(1, "1536MiB").await?;
    let resized = starts().await?;
    assert_eq!(resized.first(), created.first(), "the volume outlasts the resize");
    assert_matches!(resized.as_slice(), [(_, former, _), (1, boot, greeting)] if boot != former && greeting == "mac", "{resized:?}");

    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    outward.connect(("192.0.2.1", 9))?;
    let address = (outward.local_addr()?.ip(), mac.port("container:web").await?.get());
    let reached = timeout(Duration::from_secs(5), TcpStream::connect(address)).await?;
    assert_matches!(reached, Err(error) if error.kind() == ErrorKind::ConnectionRefused, "the network of the Mac reaches a container at {address:?}");
    let mounted = succeeded(mac.limactl(&["shell", "--workdir", "/", LIMA_INSTANCE, "findmnt", "--noheadings", "--list", "--output", "FSTYPE"]).output()?)?;
    let shared = mounted.split_ascii_whitespace().filter(|kind| ["9p", "fuse.sshfs", "virtiofs"].contains(kind)).collect::<Vec<_>>();
    assert_eq!(shared, Vec::<&str>::new(), "folders of the Mac in its guest");
    Ok(())
}
