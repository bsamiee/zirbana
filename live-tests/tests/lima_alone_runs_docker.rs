#![cfg(target_os = "macos")]

use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;

use bollard::models::{SystemVersion, VolumeCreateRequest};
use bollard::query_parameters::CreateImageOptions;
use futures::TryStreamExt as _;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};
use tokio::runtime::{Builder, Runtime};
use tokio::time::Instant;
use zirbana_drivers::docker::guest::LIMA;
use zirbana_drivers::docker::{Docker, reached};
use zirbana_drivers::fetch::{Packed, fetched, installed};
use zirbana_planner::docker::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::docker::guest::file;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{Status, files, prefixed, status};
use zirbana_types::{Name, Os, Scope, Size};

use crate::support::{awaited, daemon};

const GUEST: &str = "zirbana-trial-lima";

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Debug, Deserialize)]
struct Listed {
    status: String,
    cpus: u16,
    memory: u64,
    #[serde(rename = "hostAgentPID", default)]
    host_agent: Option<u32>,
}

struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    fn socket(&self) -> PathBuf { self.folder().join(format!("lima/{GUEST}/sock/docker.sock")) }

    fn limactl<I>(&self, arguments: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(self.folder().join("bin/limactl"));
        command.args(arguments).env("LIMA_HOME", self.folder().join("lima")).env("PATH", PATH).stdin(Stdio::null());
        command
    }

    fn ran<I>(&self, arguments: I) -> io::Result<String>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        printed(&mut self.limactl(arguments))
    }

    fn listed(&self) -> io::Result<Listed> {
        let printed = self.ran(["list", "--json", GUEST])?;
        serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&printed)).map_err(io::Error::other)
    }

    fn prepared(&self, runtime: &Runtime) -> io::Result<String> {
        let (url, sha256) = LIMA;
        let script = NamedTempFile::new_in(self.0.path())?;
        runtime
            .block_on(async {
                installed(url, sha256, &kept(Scope::User, self.0.path(), Own::Limactl), Packed::Whole { member: "./bin/limactl", root: &self.folder() }).await?;
                fetched(SCRIPT, SCRIPT_SHA256, &mut fs_err::tokio::File::from_std(fs_err::File::from_parts(script.reopen()?, script.path()))).await
            })
            .map_err(io::Error::other)?;
        fs_err::read_to_string(script.path())
    }

    fn made(&self, script: &str) -> io::Result<()> {
        let file = self.0.path().join(format!("{GUEST}.yaml"));
        fs_err::write(&file, engine_file(script))?;
        self.ran([OsStr::new("create"), OsStr::new("--name"), OsStr::new(GUEST), OsStr::new("--tty=false"), file.as_os_str()]).map(drop)
    }

    fn answered(&self, runtime: &Runtime, seconds: u16) -> io::Result<(Docker, SystemVersion)> {
        let docker = reached(&self.socket()).map_err(io::Error::other)?;
        let version = awaited(seconds, || Ok(runtime.block_on(docker.version())), Result::is_ok)?.map_err(io::Error::other)?;
        Ok((docker, version))
    }

    fn booted(&self) -> io::Result<String> { self.ran(["shell", "--workdir", "/", GUEST, "cat", "/proc/sys/kernel/random/boot_id"]).map(|id| id.trim_end().to_owned()) }

    fn journal(&self) -> io::Result<String> { self.ran(["shell", "--workdir", "/", GUEST, "sudo", "journalctl", "--boot=-1", "--output=cat", "--lines=4", "--no-pager"]) }
}

impl Drop for Home {
    fn drop(&mut self) {
        let deleted = fs_err::exists(self.folder().join("bin/limactl"))
            .and_then(|fetched| if fetched && self.ran(["list", "--quiet"])?.lines().any(|line| line == GUEST) { self.ran(["delete", "--force", GUEST]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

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

    fn bootstrapped(&self, home: &Home, arguments: &[&str], keep: &Value) -> io::Result<()> {
        let command = iter::once(home.folder().join("bin/limactl").display().to_string()).chain(arguments.iter().map(|word| (*word).to_owned())).collect::<Vec<_>>();
        let variables = BTreeMap::from([("LIMA_HOME", home.folder().join("lima").display().to_string()), ("PATH", PATH.to_owned())]);
        let daemon = daemon(Os::Macos, GUEST, &json!([{ "id": "daemon:lima", "command": command, "env": variables, "scope": "user", "keep": keep }]))?;
        let prefix = prefixed(&Name::try_new(GUEST).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?);
        let rendered = files(Os::Macos, &prefix, &daemon, home.0.path()).map_err(io::Error::other)?;
        fs_err::write(&self.file, rendered.into_values().next().ok_or(ErrorKind::NotFound)?)?;
        printed(Command::new("launchctl").args([OsStr::new("bootstrap"), OsStr::new(&self.domain), self.file.as_os_str()])).map(drop)
    }

    fn supervised(&self) -> io::Result<Status> {
        let printed = Command::new("launchctl").args(["list", &self.label]).stdin(Stdio::null()).output()?;
        let exit = printed.status.code().ok_or_else(|| io::Error::other(format!("`launchctl list {}` ended by a signal", self.label)))?;
        status(Os::Macos, &self.label, exit, str::from_utf8(&printed.stdout).map_err(io::Error::other)?).map_err(io::Error::other)
    }

    fn booted_out(&self) -> io::Result<()> { printed(Command::new("launchctl").args(["bootout", &self.job()])).map(drop) }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let booted = Command::new("launchctl").args(["bootout", &self.job()]).output();
        assert!(thread::panicking() || booted.is_ok(), "the case boots out {}: {booted:?}", self.job());
    }
}

fn printed(command: &mut Command) -> io::Result<String> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(io::Error::other)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

fn begun() -> io::Result<(Runtime, Home, Instant)> {
    let home = tempfile::Builder::new().prefix("zirbana-trial-lima-").tempdir_in("/tmp")?;
    Ok((Builder::new_current_thread().enable_all().build()?, Home(home), Instant::now()))
}

fn logged(began: Instant, step: &str) -> io::Result<()> { writeln!(io::stdout(), "{step} by {:.1} s", began.elapsed().as_secs_f64()) }

fn engine_file(script: &str) -> String {
    let sized = zirbana_document::Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None };
    file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, script)
}

#[test]
fn a_guest_resized_and_raised_by_its_file_keeps_its_volume_and_image() -> io::Result<()> {
    const OLDER: &str = "29.9.3";
    const KEPT: &str = "zirbana-trial-lima-kept";
    const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let (runtime, home, began) = begun()?;
    let script = home.prepared(&runtime)?;
    home.made(&script)?;
    home.ran(["edit", "--tty=false", "--set", &format!(".param.release = \"{OLDER}\""), GUEST])?;
    home.ran(["start", "--tty=false", GUEST])?;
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

    home.ran(["edit", "--tty=false", "--set", ".memory = \"2147483649\"", GUEST])?;
    let refused = home.limactl(["start", "--tty=false", GUEST]).output()?;
    let said = awaited(10, || fs_err::read_to_string(home.folder().join(format!("lima/{GUEST}/ha.stderr.log"))), |said| said.contains("level\":\"fatal"))?;
    assert_eq!(
        (refused.status.success(), said.contains("is not a multiple of 1 megabyte"), sizes(&home.listed()?)),
        (false, true, ("Stopped".to_owned(), 2, (2 << 30) + 1)),
        "Lima still refuses a size of no whole MiB: 2 GiB and one byte is refused, and the guest stays stopped at what its file states, where Lima said\n{said}"
    );

    home.ran(["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "--set", &format!(".param.release = \"{RELEASE}\""), GUEST])?;
    let restarted = Instant::now();
    home.ran(["start", "--tty=false", GUEST])?;
    let (raised, at) = home.answered(&runtime, 60)?;
    logged(began, &format!("restarted in {:.1} s at Docker {}", restarted.elapsed().as_secs_f64(), at.version.as_deref().unwrap_or("unnamed")))?;
    let (info, volume, image) = runtime.block_on(async { (raised.info().await, raised.inspect_volume(KEPT).await, raised.inspect_image(IMAGE).await) });
    let info = info.map_err(io::Error::other)?;
    logged(began, &format!("the guest's Docker reads {} processors and {} bytes", info.ncpu.unwrap_or_default(), info.mem_total.unwrap_or_default()))?;
    assert_eq!(sizes(&home.listed()?), ("Running".to_owned(), 1, 1_610_612_736), "the restarted guest at the size its edited file states");
    assert_eq!((at.version, info.ncpu), (Some(RELEASE.to_string()), Some(1)), "the edited release raised in place by the next boot's provision, on one processor");
    assert_eq!((volume.map_err(io::Error::other)?.name, image.map_err(io::Error::other)?.id.is_some()), (KEPT.to_owned(), true), "the volume and the image made before the change are there after it");
    Ok(())
}

#[test]
fn two_starts_at_once_leave_one_host_agent_and_one_start_that_does_not_end_well() -> io::Result<()> {
    let (runtime, home, began) = begun()?;
    let script = home.prepared(&runtime)?;
    home.made(&script)?;
    let starting = || home.limactl(["start", "--tty=false", GUEST]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
    let mut starts: [Child; 2] = [starting()?, starting()?];
    let running = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 600)?;
    logged(began, "the guest answers")?;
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
    let pid_file = fs_err::canonicalize(home.folder())?.join(format!("lima/{GUEST}/ha.pid"));
    let agents = Command::new("pgrep").arg("-f").arg(format!("hostagent --pidfile {}", pid_file.display())).output()?;
    let shown = exits.map(|exit| exit.map_or_else(|| "still waiting".to_owned(), |status| status.to_string()));
    writeln!(io::stdout(), "starts {}, host agents {}, what the starts said:\n{said}", shown.join(" and "), String::from_utf8_lossy(&agents.stdout).lines().count())?;
    assert_eq!((running.host_agent.is_some(), String::from_utf8_lossy(&agents.stdout).lines().count()), (true, 1), "Lima's pid file of the host agent keeps one guest of one name");
    assert!(
        exits.iter().any(|exit| exit.is_none_or(|status| !status.success())),
        "Lima still holds no lock a second start waits on, so one start fails or is still waiting, where they ended {}",
        shown.join(" and ")
    );
    Ok(())
}

#[test]
fn a_killed_agent_s_guest_is_booted_again_by_its_relaunch() -> io::Result<()> {
    let (runtime, home, began) = begun()?;
    let script = home.prepared(&runtime)?;
    home.made(&script)?;
    let agent = Agent::new(&home)?;
    logged(began, "fetched and created")?;
    let bootstrapped = || agent.bootstrapped(&home, &["start", "--foreground", "--tty=false", GUEST], &json!({}));

    bootstrapped()?;
    let first = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 600)?;
    logged(began, "started by the agent")?;
    assert_eq!(agent.supervised()?, Status::Running { pid: NonZero::new(first.host_agent.unwrap_or_default()).ok_or_else(|| io::Error::other("no host agent"))? }, "launchd holds the host agent");

    let stopping = Instant::now();
    agent.booted_out()?;
    let stopped = awaited(60, || home.listed(), |listed| listed.status == "Stopped")?;
    let said = fs_err::read_to_string(home.folder().join(format!("lima/{GUEST}/ha.stderr.log")))?;
    let shut = ["Received SIGTERM", "Shutting down VZ", "vm state change: stopped"].map(|line| format!("`{line}` {}", said.matches(line).count()));
    logged(began, &format!("guest {} {:.1} s after `bootout`, the host agent writing {}", stopped.status, stopping.elapsed().as_secs_f64(), shut.join(", ")))?;
    assert_eq!(stopped.status, "Stopped", "launchd's `SIGTERM`, or its `SIGKILL` after `ExitTimeOut`, ends the guest");
    home.ran(["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", GUEST])?;
    bootstrapped()?;
    let reloaded = awaited(120, || home.listed(), |listed| listed.status == "Running")?;
    home.answered(&runtime, 60)?;
    logged(began, "reloaded at 1 processor and 1.5 GiB")?;
    assert_eq!((reloaded.cpus, reloaded.memory), (1, 1_610_612_736), "the reloaded agent's guest at its edited size");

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
    let (runtime, home, began) = begun()?;
    let script = home.prepared(&runtime)?;
    home.made(&script)?;
    let agent = Agent::new(&home)?;
    let bootstrapped = || agent.bootstrapped(&home, &["start", "--tty=false", GUEST], &json!({ "restart": "always" }));
    bootstrapped()?;
    let first = awaited(600, || home.listed(), |listed| listed.status == "Running")?;
    let (started, _) = home.answered(&runtime, 600)?;
    logged(began, "started by the agent")?;
    let written = |docker: &Docker, name: &str| {
        runtime.block_on(docker.create_volume(VolumeCreateRequest { name: Some(name.to_owned()), ..VolumeCreateRequest::default() })).map_err(io::Error::other)?;
        thread::sleep(Duration::from_secs(1));
        io::Result::Ok(())
    };
    let kept_volume = |docker: &Docker, name: &str| runtime.block_on(docker.inspect_volume(name)).is_ok();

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

    written(&started, "zirbana-trial-lima-host-agent")?;
    let killing = Instant::now();
    printed(Command::new("kill").args(["-KILL", &first.host_agent.unwrap_or_default().to_string()]))?;
    let again = awaited(120, || home.listed(), |listed| listed.status == "Running" && listed.host_agent.is_some_and(|pid| Some(pid) != first.host_agent))?;
    let (rebooted, _) = home.answered(&runtime, 120)?;
    let (agent_killed, cut) = (home.booted()?, home.journal()?);
    let survived = kept_volume(&rebooted, "zirbana-trial-lima-host-agent");
    logged(began, &format!("answered again {:.1} s after the host agent's kill, the volume kept: {survived}, its last boot ending:\n{cut}", killing.elapsed().as_secs_f64()))?;
    assert_eq!((job_killed == agent_killed, cut.contains("Journal stopped")), (false, false), "the host agent's kill ends the guest's boot unordered, and the agent's next run boots it");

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

#[test]
fn a_home_passes_lima_s_socket_check_by_the_length_of_its_guest_s_folder() -> io::Result<()> {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Place {
        Nested,
        Own,
        Linked,
    }
    let (runtime, tools, _) = begun()?;
    let script = tools.prepared(&runtime)?;
    let file = tools.0.path().join("guest.yaml");
    fs_err::write(&file, engine_file(&script))?;
    let room = tempfile::Builder::new().prefix("zl").tempdir_in("/private/tmp")?;
    let home = |length: usize| {
        let named = format!("{}/{length}", room.path().display());
        let home = format!("{named}{}", "x".repeat(length.saturating_sub(named.len())));
        fs_err::create_dir_all(format!("{home}/.zirbana/lima")).map(|()| home)
    };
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
