use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use axum::Router;
use itertools::Itertools;
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Local, Ready, binary, container, daemon, local, volume};
use zirbana_deployment::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_filesystem::existing;

use crate::support::checkout::Workspace;
use crate::support::fixtures::until;
use crate::support::programs::kill_on_stop;
use crate::support::{BUSYBOX, Invocation, Report, link_sdk, succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
struct Mac(Workspace);

impl Mac {
    fn new(purpose: &str) -> Outcome<Self> {
        let home = Arc::new(TempDir::new_in(fs_err::canonicalize("/tmp")?)?);
        link_sdk(home.path())?;
        Ok(Self(Workspace::local(home, Name::try_new(unique(purpose))?)?))
    }

    fn file(&self, location: Location<'_>) -> PathBuf { EngineHome::User(self.home.path()).path(location) }

    fn agents(&self) -> PathBuf { self.path("Library/LaunchAgents") }

    async fn apply(&self, local: Local) -> Outcome {
        self.declare(&self.backend().local(local))?;
        Report::read(&self.engine(&["apply", "--json"]).within(Duration::from_mins(5)).await?)?.whole()
    }

    fn limactl(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(self.file(Location::Limactl));
        command.args(arguments).env("LIMA_HOME", self.file(Location::Lima)).stdin(Stdio::null());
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
        let guest = existing(fs_err::metadata(self.file(Location::Guest)));
        let deleted = guest.and_then(|guest| guest.map(|_| self.limactl(&["delete", "--force", LIMA_INSTANCE]).output()).transpose());
        let is_gone = deleted.as_ref().is_ok_and(|output| output.as_ref().is_none_or(|output| output.status.success()));
        assert!(is_gone || thread::panicking(), "the guest in {} is still there: {deleted:?}", self.home.path().display());
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_daemon_of_a_checkout_runs_each_build_of_its_program_and_leaves_with_its_declaration() -> Outcome {
    const LOADED: &str = r#"launchctl print "gui/$(id -u)/$1" || launchctl print "user/$(id -u)/$1""#;
    let mac = Mac::new("daemon")?;
    let (program, log, label) = (mac.root.path().join("sample"), mac.path("runs"), format!("{}sample", service_prefix(&mac.project)));
    let build = |word: &str| fs_err::write(&program, format!("#!/bin/sh\necho {word} >>'{}'\nexec sleep 600\n", log.display()));
    let runs = async |last: &str| until(async || Ok(existing(fs_err::read_to_string(&log))?.unwrap_or_default()), |runs| runs.lines().last() == Some(last)).await;
    let installed = || -> io::Result<[bool; 3]> {
        let is_loaded = Command::new("/bin/sh").args(["-c", LOADED, "sh", &label]).output()?.status.success();
        Ok([is_loaded, fs_err::exists(mac.agents().join(format!("{label}.plist")))?, fs_err::exists(mac.file(Location::Programs).join(&label))?])
    };
    let sample = || local().daemons(daemon("sample", ["sample"]).binary(binary("./sample")));
    build("first")?;
    mac.apply(sample()).await?;
    assert_eq!(runs("first").await?, "first\n");
    mac.apply(sample()).await?;
    build("second")?;
    mac.apply(sample()).await?;
    assert_eq!(runs("second").await?, "first\nsecond\n", "an apply that changes nothing starts nothing");
    assert_eq!(installed()?, [true; 3], "its job, its unit and its copy of the program");
    mac.apply(local().daemons(daemon("sample", ["/usr/bin/tail", "-f", "/dev/null"]))).await?;
    assert_eq!((installed()?, fs_err::exists(&program)?), ([true, true, false], true), "a program of the Mac needs no copy, and the file in the checkout stays");

    mac.apply(local()).await?;
    assert_eq!(installed()?, [false; 3], "its job, its unit and its copy of the program");
    Ok(())
}

#[tokio::test]
async fn a_mac_without_docker_gets_a_guest_whose_containers_and_data_outlast_a_resize() -> Outcome {
    const SERVE: &str = r#"echo "$(nproc) $(cat /proc/sys/kernel/random/boot_id) $(wget -qO- -T 20 "$GREETER")" >>/starts/index.html && exec httpd -f -p 8080 -h /starts"#;
    let mac = Mac::new("guest")?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let greeter = format!("http://host.docker.internal:{}/", listener.local_addr()?.port());
    let _greeting = AbortOnDropHandle::new(tokio::spawn(axum::serve(listener, Router::new().fallback(async || "mac")).into_future()));
    let volume = volume("starts");
    let web = container("web", BUSYBOX).command(["sh", "-c", SERVE]).env("GREETER", &greeter).port(8080).mounts("/starts", &volume).keep(kill_on_stop().ready(Ready::http("/")));
    let apply = async |cpus: u16, memory: &str| mac.apply(local().docker(zirbana_declarations::Docker::new().cpus(cpus).memory(memory)).volumes(&volume).containers(&web)).await;
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
    let starts = async || -> Outcome<Vec<(u16, Uuid, String)>> {
        let url = format!("http://{}:{}/", Ipv4Addr::LOCALHOST, mac.port(&web).await?);
        let answer = async || -> Outcome<Option<String>> {
            match client.get(&url).send().await {
                Err(error) if error.is_connect() || error.is_request() => Ok(None),
                answer => Ok(Some(answer?.error_for_status()?.text().await?)),
            }
        };
        let page = until(answer, Option::is_some).await?.ok_or_else(|| format!("nothing answers at {url}"))?;
        let start = |line: &str| -> Outcome<_> {
            let [cpus, boot, greeting] = line.split(' ').collect_array().ok_or_else(|| format!("a start of the container wrote {line:?}"))?;
            Ok((cpus.parse()?, boot.parse()?, greeting.to_owned()))
        };
        page.lines().map(start).collect()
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
    let address = (outward.local_addr()?.ip(), mac.port(&web).await?.get());
    let reached = timeout(Duration::from_secs(5), TcpStream::connect(address)).await?;
    assert_matches!(reached, Err(error) if error.kind() == ErrorKind::ConnectionRefused, "the network of the Mac reaches a container at {address:?}");
    let mounted = succeeded(mac.limactl(&["shell", "--workdir", "/", LIMA_INSTANCE, "findmnt", "--noheadings", "--list", "--output", "FSTYPE"]).output()?)?;
    let shared = mounted.split_ascii_whitespace().filter(|kind| ["9p", "fuse.sshfs", "virtiofs"].contains(kind)).collect::<Vec<_>>();
    assert_eq!(shared, Vec::<&str>::new(), "folders of the Mac in its guest");
    Ok(())
}
