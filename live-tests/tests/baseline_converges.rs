//! Trial 21 of `docs/ARCHITECTURE.md` section 09, slice S6 of `docs/research/phase-07-plan.md`: one SSH converge path brings a machine to its
//! baseline, and a hand edit of a unit the engine wrote there is seen by the next plan (`docs/DESIGN.md` sections 07.1, 07.2, and 08.5,
//! decisions 203, 205, 225, 232, 251, 488, 489, and 514).
//!
//! The stand-in is a Lima guest of this computer's own, Debian 13 by the image the engine's guest names, on Apple's virtualization with a
//! `vzNAT` network that gives it an address this computer reaches at port 22. Root logs in first, as a rented machine's does, and its converge
//! installs Docker at the pinned release by Docker's own script and Git; the user Lima makes, who runs any command through `sudo -n` as an owned
//! machine's stated user does, then joins group `docker` and connects again. The engine's own Linux copy, built for static musl, and its system
//! timer are installed and edited by hand, the timer's service sweeps `/var/lib/zirbana`, and two daemons of unqualified programs, one of each
//! scope, are loaded once their probes pass over the connection, edited, and removed. Lima runs from its pin under a home of the case's own,
//! `zirbana-trial-s6-...` under `/tmp`, short enough for the guest's SSH socket, with the guest `zirbana-trial-s6`, deleted with that home on
//! every path out, so the Mac's own Colima, Lima, Docker settings, and launchd stay as they were.
//!
//! The owned machine is one its owner holds and reaches over a tailnet alone, as `ssh_reaches_docker_on_a_machine.rs` reaches it: its Docker
//! and its owner's services stay as they are, so its case reads its baseline and goes no further where any step of Docker, the group, or Git
//! would run, then installs a stand-in of the engine's copy, a shell script that exits 0, and the `tend` timer, edits the timer's unit by hand,
//! sees it planned again, and removes the timer and `/var/lib/zirbana`, which it reads as absent first. A person runs it with
//! `ZIRBANA_TRIAL_MACHINE` and `ZIRBANA_TRIAL_HOST_KEY` set as that case states, and `cargo nextest run -P live -E 'test(/^baseline_converges::/)'`.

use core::num::NonZero;
use core::{assert_matches, iter};
use std::env::VarError;
use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::{env, panic, thread};

use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey, PublicKey, load_secret_key};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_document::{Scope, Ssh};
use zirbana_drivers::docker::{DriverError, dialed};
use zirbana_drivers::fetch::{Packed, Unfetched, installed as fetched};
use zirbana_drivers::machine::{converged, held};
use zirbana_drivers::ssh::{Machine, MachineError, Ran, connected, ran};
use zirbana_drivers::supervisor::{JobError, On, changed, contents, found, observed, observed_status, placed, same, timed};
use zirbana_planner::access::RELEASE;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::guest::{file, pinned};
use zirbana_planner::machine::{Step, baseline};
use zirbana_planner::plan::{Install, installed};
use zirbana_planner::supervisor::{Act, Change, Status, folder, located, path, planned, prefixed, tend, timer};
use zirbana_types::{Host, Name, Os, Refusal, Size};

use crate::support::{daemons, musl};

/// The version the stand-in copy is installed under, `/var/lib/zirbana/engine/<version>/zirbana`.
const VERSION: &str = "0.0.0-zirbana-trial-s6";
/// The guest of the stand-in.
const GUEST: &str = "zirbana-trial-s6";
/// The home a machine's timer sweeps, root's, which runs it.
const ROOT: &str = "/root";

/// What fails a case before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("the owned machine needs {steps:?} of its baseline, which this case leaves to its owner")]
    Owned { steps: Vec<Step> },
    #[error("`{command}` exited {status} on the machine: {err}")]
    Exited { command: String, status: u32, err: String },
    #[error("`limactl` exited {status}: {err}")]
    Lima { status: ExitStatus, err: String },
    #[error("no pin of Lima names this architecture")]
    Unpinned,
    #[error("the guest holds no address on `lima0`")]
    Unaddressed,
    #[error(transparent)]
    Fetch(#[from] Unfetched),
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error(transparent)]
    Key(#[from] russh::keys::Error),
    #[error(transparent)]
    SshKey(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Job(#[from] JobError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error("refused: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What a command printed on the machine, after it exited 0.
async fn printed(machine: &Machine, command: &str) -> Result<String, Untried> {
    let Ran { out, err, status } = ran(machine, command, &b""[..]).await?;
    (status == 0).then(|| String::from_utf8_lossy(&out).trim_end().to_owned()).ok_or_else(|| Untried::Exited { command: command.to_owned(), status, err: String::from_utf8_lossy(&err).into_owned() })
}

/// The engine's copy of a machine and its timer from nothing, a hand edit of the timer's unit seen and reloaded, and a plan after each
/// changing nothing.
async fn installed_and_edited(machine: &Machine, engine: &Path) -> Result<(), Untried> {
    let (on, home) = (On::Machine(machine), Path::new(ROOT));
    let (name, wanted, copy) = (tend(Scope::System, home), timer(Os::Linux, Scope::System, home, VERSION)?, kept(Scope::System, home, Own::Engine { version: VERSION }));
    // The engine's install on the machine from what it holds, its own copy of `VERSION` against `engine` and the system timer that runs it.
    let install = async || -> Result<Install, Untried> {
        let differs = !same(on, engine, &copy).await?;
        let held = contents(on, wanted.keys().map(PathBuf::as_path)).await?;
        Ok(installed(VERSION, differs, Scope::System, name.clone(), wanted.clone(), &held, timed(on, Os::Linux, Scope::System, &name).await?))
    };
    // The install carried out as `apply` carries out a computer's: the copy, then its timer (decision 488).
    let installing = async |planned: &Install| -> Result<(), Untried> {
        if planned.differs {
            placed(on, true, Some(&(copy.clone(), engine.to_owned()))).await?;
        }
        Ok(changed(on, Os::Linux, home, &planned.timer).await?)
    };
    let first = install().await?;
    assert_eq!(first, Install { version: VERSION.to_owned(), differs: true, timer: change(&name, Act::Load(wanted.clone())) }, "decision 488: a first plan writes the copy and loads the timer");
    installing(&first).await?;
    assert_eq!(printed(machine, &format!("stat -c '%a %U' {}", copy.display())).await?, "755 root", "decision 488: the copy is written at mode 0755, owned by root");
    let states = [printed(machine, &format!("systemctl is-enabled {name}.timer")).await?, printed(machine, &format!("systemctl is-active {name}.timer")).await?];
    assert_eq!(states, ["enabled", "active"], "decision 489: the timer is enabled and started");
    assert_eq!(install().await?, Install { version: VERSION.to_owned(), differs: false, timer: change(&name, Act::Unchanged) }, "a second plan changes nothing");

    let service = folder(Os::Linux, Scope::System, home).join(format!("{name}.service"));
    printed(machine, &format!("sudo -n sed -i 's/^Nice=1$/Nice=5/' {}", service.display())).await?;
    assert_eq!(install().await?.timer, change(&name, Act::Reload(wanted.clone())), "trial 21: a hand edit of the timer's unit is seen by the next plan");
    installing(&install().await?).await?;
    assert_eq!(printed(machine, &format!("systemctl show --property=Nice --value {name}.service")).await?, "1", "decision 514: the reload takes the engine's bytes again");
    assert_eq!(install().await?.timer, change(&name, Act::Unchanged), "after the reload nothing is left to change");
    Ok(())
}

/// A change of the timer under system scope.
fn change(name: &str, act: Act) -> Change { Change { name: name.to_owned(), scope: Scope::System, act, upload: None, ready: None } }

/// A home of the case's own under `/tmp`, holding Lima at its pin, whose guest is deleted when dropped.
struct Stand(TempDir);

impl Stand {
    fn limactl<I>(&self, arguments: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(self.0.path().join("bin/limactl"));
        command.args(arguments).env("LIMA_HOME", self.0.path().join("lima")).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").stdin(Stdio::null());
        command
    }

    /// What `limactl` printed, after it exited 0.
    fn ran<I>(&self, arguments: I) -> Result<String, Untried>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let output = self.limactl(arguments).output()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
            .ok_or_else(|| Untried::Lima { status: output.status, err: String::from_utf8_lossy(&output.stderr).into_owned() })
    }

    /// One command run in the guest by `limactl shell`.
    fn shell(&self, words: &[&str]) -> Result<String, Untried> { self.ran(iter::chain(&["shell", "--workdir", "/", GUEST], words)) }
}

impl Drop for Stand {
    fn drop(&mut self) {
        let deleted = fs_err::exists(self.0.path().join("bin/limactl")).map_err(Untried::from).and_then(|fetched| if fetched { self.ran(["delete", "--force", GUEST]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

/// The images of the engine's own guest file, by architecture.
#[derive(Debug, serde::Deserialize)]
struct Guest {
    images: Vec<Image>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct Image {
    location: String,
    arch: String,
    digest: String,
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn on_a_stand_in_one_path_brings_a_bare_machine_to_its_baseline_and_its_daemons_and_sweep_run_there() -> Result<(), Untried> {
    // The engine's own Linux copy, built before the guest starts, since one heavy build or guest runs at a time.
    let engine = tokio::task::spawn_blocking(|| musl("zirbana", &["--package", "zirbana-cli"])).await.unwrap_or_else(|failed| panic::resume_unwind(failed.into_panic()))?;
    let stand = Stand(tempfile::Builder::new().prefix("zirbana-trial-s6-").tempdir_in("/tmp")?);
    let logged = |step: &str| writeln!(io::stdout(), "{step}");
    let (url, sha256) = pinned(include_str!("../../crates/drivers/src/docker/lima.pin"), env::consts::ARCH).ok_or(Untried::Unpinned)?;
    fetched(url, sha256, stand.0.path(), "bin/limactl", Packed::Whole("./bin/limactl")).await?;
    // The images of the engine's own guest file, 2 processors, 2 GiB, no mount, no containerd, and a `vzNAT` network.
    let sized = zirbana_document::Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None };
    let guest = file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "");
    let Guest { images } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&guest))?;
    let stand_in = json!({
        "vmType": "vz",
        "images": images,
        "cpus": 2,
        "memory": "2GiB",
        "disk": "20GiB",
        "mounts": [],
        "containerd": { "system": false, "user": false },
        "networks": [{ "vzNAT": true }],
    });
    let yaml = stand.0.path().join(format!("{GUEST}.yaml"));
    fs_err::tokio::write(&yaml, stand_in.to_string()).await?;
    stand.ran([OsStr::new("start"), OsStr::new("--tty=false"), OsStr::new("--name"), OsStr::new(GUEST), yaml.as_os_str()])?;
    logged("guest started")?;
    let address = stand.shell(&["ip", "-4", "-o", "addr", "show", "lima0"])?;
    let address = address.split_whitespace().skip_while(|word| *word != "inet").nth(1).and_then(|cidr| cidr.split_once('/')).map(|(address, _)| address.to_owned());
    let host = Host::try_new(address.ok_or(Untried::Unaddressed)?)?;
    let user = stand.shell(&["id", "-un"])?;
    let host_key = PublicKey::from_openssh(&stand.shell(&["cat", "/etc/ssh/ssh_host_ed25519_key.pub"])?)?;
    let key = Arc::new(load_secret_key(stand.0.path().join("lima/_config/user"), None)?);
    // Root logs in by the key its user holds, as a rented machine's does (decision 186), so the first converge runs as root.
    stand.shell(&["sh", "-c", r#"sudo install -D -m 0600 "$HOME/.ssh/authorized_keys" /root/.ssh/authorized_keys"#])?;
    let reach = async |login: &str| connected(&Ssh { host: host.clone(), user: Some(login.to_owned()) }, Arc::clone(&key), host_key.clone()).await;

    let root = reach("root").await?;
    let bare = held(&root).await?;
    assert_eq!((bare.docker.as_deref(), bare.root, bare.grouped), (None, true, false), "the stand-in holds no Docker, and root logs in");
    let steps = baseline(&bare);
    assert_eq!(steps.first(), Some(&Step::Docker), "DESIGN 07.1: Docker first, and root joins no group");
    assert!(!steps.contains(&Step::Group), "root reaches Docker's socket with no group: {steps:?}");
    let root = converged(root, &steps).await?;
    logged("baseline converged as root")?;
    let now = held(&root).await?;
    assert_eq!((now.docker.as_deref(), now.git), (Some(RELEASE), true), "decision 203: Docker at the pin and Git found");
    assert_eq!(baseline(&now), vec![], "a second plan of the baseline as root has nothing to do");

    let machine = reach(&user).await?;
    assert_eq!(baseline(&held(&machine).await?), vec![Step::Group], "DESIGN 07.1: the user joins `docker` where root's converge left nothing else");
    let machine = converged(machine, &[Step::Group]).await?;
    let version = dialed(&machine)?.version().await?;
    assert_eq!(version.version.as_deref(), Some(RELEASE), "DESIGN 07.1: the new connection holds the group, and reaches Docker as the user");

    installed_and_edited(&machine, Path::new(engine.as_std_path())).await?;
    // One run of the system timer's service, the engine's own Linux copy's `tend --system`, on a folder holding a copy and a log no unit names,
    // which it removes, and the copy the timer runs, which it keeps (decisions 241, 251, and 486).
    let (timer, folder) = (tend(Scope::System, Path::new(ROOT)), kept(Scope::System, Path::new(ROOT), Own::Folder));
    let (stale, orphan) = (folder.join("engine/0.0.0-zirbana-trial-stale/zirbana"), folder.join("logs/zirbana.zirbana-trial-s6.local.gone.log"));
    printed(&machine, &format!("sudo -n install -D -m 0755 /dev/null {} && sudo -n install -D -m 0600 /dev/null {}", stale.display(), orphan.display())).await?;
    printed(&machine, &format!("sudo -n systemctl start {timer}.service")).await?;
    assert_eq!(printed(&machine, &format!("systemctl show --property=Result --value {timer}.service")).await?, "success", "the sweep exits 0");
    let left = format!(
        "for file in {} {} {}; do test -e \"$file\" && echo held || echo absent; done",
        stale.display(),
        orphan.display(),
        kept(Scope::System, Path::new(ROOT), Own::Engine { version: VERSION }).display()
    );
    assert_eq!(printed(&machine, &left).await?.lines().collect::<Vec<_>>(), ["absent", "absent", "held"], "decisions 241, 486: what no unit names goes, the copy the timer runs stays");
    logged("the system timer's sweep ran")?;

    // Two declared daemons with unqualified programs found on the machine (decisions 232 and 419), each loaded once its probe passes over the
    // connection (decision 225): `web` of system scope, Python's own server bound to `[::1]` alone under `{ http }`, and `napper` of user scope
    // under the login user's manager, with `{ exec }`. A hand edit of `web`'s unit is seen and reloaded, and both go with their rows (decisions 235,
    // 240).
    let (on, home) = (On::Machine(&machine), PathBuf::from(printed(&machine, "printf %s \"$HOME\"").await?));
    let backend = "zirbana-trial-s6";
    let (named, local) = (Name::try_new(backend)?, Name::try_new("local")?);
    let applied = async |rows: &Value| -> Result<Vec<(String, Scope, String)>, Untried> {
        let stated = daemons(Os::Linux, backend, rows)?;
        let programs = found(on, path(Os::Linux), &stated).await?;
        let wanted = located(stated, &programs).map_err(Untried::Refused)?;
        let (held, loaded) = observed(on, Os::Linux, &home, &named, &local, &wanted).await?;
        let plan = planned(Os::Linux, &prefixed(&named, &local), &home, &wanted, &held, &loaded)?;
        for change in &plan {
            changed(on, Os::Linux, &home, change).await?;
        }
        let word = |act: &Act| match act {
            Act::Load(_) => "Load",
            Act::Reload(_) => "Reload",
            Act::Write(_) => "Write",
            Act::Unchanged => "Unchanged",
            Act::Remove(_) => "Remove",
        };
        Ok(plan.into_iter().map(|Change { name, scope, act, upload: _, ready: _ }| (name, scope, word(&act).to_owned())).collect())
    };
    let rows = json!([
        { "id": "daemon:web", "command": ["python3", "-m", "http.server", "--bind", "::1", "8765"], "scope": "system", "keep": { "ready": { "http": ":8765/", "within": "30s" } } },
        { "id": "daemon:napper", "command": ["sleep", "600"], "scope": "user", "keep": { "ready": { "exec": ["true"], "within": "10s" } } },
    ]);
    let [napper, web] = ["napper", "web"].map(|daemon| format!("zirbana.{backend}.local.{daemon}"));
    let plan = |acts: [&str; 2]| vec![(napper.clone(), Scope::User, acts[0].to_owned()), (web.clone(), Scope::System, acts[1].to_owned())];
    assert_eq!(applied(&rows).await?, plan(["Load", "Load"]), "a first plan loads both, each once its probe passed");
    for (daemon, scope) in [(&napper, Scope::User), (&web, Scope::System)] {
        assert_matches!(observed_status(on, Os::Linux, scope, daemon).await?, Status::Running { pid: _ }, "{daemon} runs");
    }
    let unit = printed(&machine, &format!("cat /etc/systemd/system/{web}.service")).await?;
    assert!(unit.contains("ExecStart=/usr/bin/python3 -m http.server --bind ::1 8765"), "decision 232: the program as the machine holds it from `/`: {unit}");
    assert_eq!(applied(&rows).await?, plan(["Unchanged", "Unchanged"]), "a second plan changes nothing");
    printed(&machine, &format!("printf '# edited by hand\\n' | sudo -n tee -a /etc/systemd/system/{web}.service > /dev/null")).await?;
    assert_eq!(applied(&rows).await?, plan(["Unchanged", "Reload"]), "trial 21: a hand edit of a daemon's unit is seen and reloaded");
    assert_eq!(applied(&json!([])).await?, plan(["Remove", "Remove"]), "decision 240: units no row wants are removed");
    assert_eq!(printed(&machine, &format!("ls /etc/systemd/system {}/.config/systemd/user | grep -c '^zirbana.{backend}' || true", home.display())).await?, "0", "their files are gone");
    Ok(())
}

#[tokio::test]
async fn on_an_owned_machine_the_baseline_is_read_and_the_engines_own_install_is_made_edited_and_removed() -> Result<(), Untried> {
    #[expect(clippy::disallowed_methods, reason = "A machine reaches a trial through the variables its person set, which no argument of a test carries")]
    let variable = |name: &'static str| env::var(name).map_err(|source| Untried::Unset { name, source });
    let ssh = Ssh { host: Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?, user: None };
    let machine = connected(&ssh, Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?), PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?).await?;
    let steps = baseline(&held(&machine).await?);
    if !steps.is_empty() {
        return Err(Untried::Owned { steps });
    }
    let units = "systemctl list-unit-files --no-legend 'zirbana.*' | wc -l; test -e /var/lib/zirbana && echo held || echo absent";
    let before = printed(&machine, units).await?;
    assert_eq!(before.lines().collect::<Vec<_>>(), ["0", "absent"], "the owned machine holds none of the engine's units or files before the case");
    let folder = tempfile::tempdir()?;
    // A stand-in of the engine's copy, a script that exits 0, since the owner's machine runs no copy of this engine.
    let engine = folder.path().join("zirbana");
    fs_err::tokio::write(&engine, "#!/bin/sh\nexit 0\n").await?;
    let reached = machine.clone();
    // The work runs as a task of its own, so a failed assertion inside it still reaches the removal below.
    let made = tokio::spawn(async move { installed_and_edited(&reached, &engine).await }).await;
    let name = tend(Scope::System, Path::new(ROOT));
    let removal = change(&name, Act::Remove(timer(Os::Linux, Scope::System, Path::new(ROOT), VERSION)?.into_keys().collect()));
    let removed = async {
        changed(On::Machine(&machine), Os::Linux, Path::new(ROOT), &removal).await?;
        printed(&machine, "sudo -n rm -rf /var/lib/zirbana").await
    };
    let removed = removed.await;
    made.unwrap_or_else(|failed| panic::resume_unwind(failed.into_panic()))?;
    removed?;
    assert_eq!(printed(&machine, units).await?, before, "the case leaves the owned machine as it found it");
    Ok(())
}
