//! Trial 21 of `docs/ARCHITECTURE.md` section 09, slice S6 of `docs/research/phase-07-plan.md`: one SSH converge path brings a machine to its
//! baseline, and a hand edit of a unit the engine wrote there is seen by the next plan (`docs/DESIGN.md` sections 07.1 and 07.2, decisions
//! 203, 205, 251, 488, 489, and 514).
//!
//! The stand-in is a Lima guest of this computer's own, Debian 13 by the image the engine's guest names, on Apple's virtualization with a
//! `vzNAT` network that gives it an address this computer reaches at port 22, reached as the user Lima makes, who runs any command through
//! `sudo -n`, as an owned machine's stated user does. It holds no Docker, so the baseline installs it at the pinned release by Docker's own
//! script, adds the user to group `docker`, connects again, and installs Git. Lima runs from its pin under a home of the case's own,
//! `zirbana-trial-front-07-s6-...` under `/tmp`, with the guest `zirbana-trial-s6`, deleted with that home on every path out, so the Mac's own
//! Colima, Lima, Docker settings, and launchd stay as they were.
//!
//! The owned machine is one its owner holds and reaches over a tailnet alone, as `ssh_reaches_docker_on_a_machine.rs` reaches it: its Docker
//! and its owner's services stay as they are, so its case reads its baseline and goes no further where any step of Docker, the group, or Git
//! would run, then installs the engine's copy and the `tend` timer, edits the timer's unit by hand, sees it planned again, and removes the
//! timer and `/var/lib/zirbana`, which it reads as absent first. A person runs it with `ZIRBANA_TRIAL_MACHINE` and `ZIRBANA_TRIAL_HOST_KEY`
//! set as that case states, and `cargo nextest run -P live -E 'test(/^baseline_converges::/)'`.
//!
//! Each case installs a stand-in of the engine's Linux copy, a shell script that exits 0, since the copy's bytes and its path are what the
//! baseline reads back, and the engine's musl build is a case of `engine_binary_arrives.rs`.

use core::num::NonZero;
use core::{assert_matches, iter};
use std::env::VarError;
use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::{env, panic, thread};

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
use zirbana_drivers::supervisor::{JobError, On, changed, contents, observed, observed_status, placed, same, timed};
use zirbana_planner::access::RELEASE;
use zirbana_planner::guest::{file, pinned};
use zirbana_planner::machine::{Step, baseline};
use zirbana_planner::plan::{Install, installed};
use zirbana_planner::supervisor::{Act, Change, Own, Status, files, folder, kept, planned, prefixed, tend, timer};
use zirbana_types::{Host, Name, Os, Refusal, Size};

use crate::support::{daemon, daemons};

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
fn change(name: &str, act: Act) -> Change { Change { name: name.to_owned(), scope: Scope::System, act, upload: None } }

/// The stand-in copy of the engine, a script that exits 0, in `folder`.
fn engine(folder: &Path) -> io::Result<PathBuf> {
    let path = folder.join("zirbana");
    fs_err::write(&path, "#!/bin/sh\nexit 0\n")?;
    Ok(path)
}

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
async fn on_a_stand_in_one_path_brings_a_bare_machine_to_its_baseline_and_sees_each_hand_edit() -> Result<(), Untried> {
    let stand = Stand(tempfile::Builder::new().prefix("zirbana-trial-front-07-s6-").tempdir_in("/tmp")?);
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
    let address = address.ok_or(Untried::Unaddressed)?;
    let user = stand.shell(&["id", "-un"])?;
    let host_key = PublicKey::from_openssh(&stand.shell(&["cat", "/etc/ssh/ssh_host_ed25519_key.pub"])?)?;
    let key = load_secret_key(stand.0.path().join("lima/_config/user"), None)?;
    let ssh = Ssh { host: Host::try_new(address)?, user: Some(user.clone()) };
    let machine = connected(&ssh, Arc::new(key), host_key).await?;

    let bare = held(&machine).await?;
    assert_eq!((bare.docker.as_deref(), bare.grouped), (None, false), "the stand-in holds no Docker, and its user no group `docker`");
    let steps = baseline(&user, &bare);
    assert_eq!(steps.get(..2), Some(&[Step::Docker { held: None }, Step::Group][..]), "DESIGN 07.1: Docker, then the user's group, then Git where absent");
    let machine = converged(machine, &steps).await?;
    logged("baseline converged")?;
    let now = held(&machine).await?;
    assert_eq!((now.docker.as_deref(), now.grouped, now.git), (Some(RELEASE), true, true), "decision 203: Docker at the pin, the user in `docker`, Git found");
    assert_eq!(baseline(&user, &now), vec![], "a second plan of the baseline has nothing to do");
    let version = dialed(&machine)?.version().await?;
    assert_eq!(version.version.as_deref(), Some(RELEASE), "DESIGN 07.1: the new connection holds the group, and reaches Docker as the user");

    let scratch = tempfile::tempdir()?;
    installed_and_edited(&machine, &engine(scratch.path())?).await?;

    // A declared daemon of system scope, its unit written over the connection, then edited by hand, then removed with its row (decisions
    // 235, 240).
    let home = PathBuf::from(printed(&machine, "printf %s \"$HOME\"").await?);
    let backend = "zirbana-trial-s6";
    let (named, local) = (Name::try_new(backend)?, Name::try_new("local")?);
    let applied = async |rows: &Value| -> Result<Vec<Change>, Untried> {
        let wanted = daemons(Os::Linux, backend, rows)?;
        let (held, loaded) = observed(On::Machine(&machine), Os::Linux, &home, &named, &local, &wanted).await?;
        let plan = planned(Os::Linux, &prefixed(&named, &local), &home, &wanted, &held, &loaded)?;
        for change in &plan {
            changed(On::Machine(&machine), Os::Linux, &home, change).await?;
        }
        Ok(plan)
    };
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/usr/bin/sleep", "600"], "scope": "system" }]);
    let daemon = daemon(Os::Linux, backend, &rows)?;
    let name = format!("zirbana.{backend}.local.sleeper");
    let written = files(Os::Linux, &prefixed(&named, &local), &daemon, &home)?;
    let system = |act| Change { name: name.clone(), scope: Scope::System, act, upload: None };
    assert_eq!(applied(&rows).await?, vec![system(Act::Load(written.clone()))], "a first plan loads the daemon's unit on the machine");
    assert_matches!(observed_status(On::Machine(&machine), Os::Linux, Scope::System, &name).await?, Status::Running { pid: _ }, "its unit runs");
    assert_eq!(applied(&rows).await?, vec![system(Act::Unchanged)], "a second plan changes nothing");
    printed(&machine, &format!("printf '# edited by hand\\n' | sudo -n tee -a /etc/systemd/system/{name}.service > /dev/null")).await?;
    assert_eq!(applied(&rows).await?, vec![system(Act::Reload(written.clone()))], "trial 21: a hand edit of a daemon's unit is seen and reloaded");
    assert_eq!(applied(&rows).await?, vec![system(Act::Unchanged)], "the reloaded unit is as wanted");
    // Decision 240: a unit no row wants is removed with its files and the link its `[Install]` section made under `multi-user.target`.
    let link = folder(Os::Linux, Scope::System, &home).join(format!("multi-user.target.wants/{name}.service"));
    let removal = system(Act::Remove(written.keys().cloned().chain([link]).collect()));
    assert_eq!(applied(&json!([])).await?, vec![removal], "decision 240: a unit no row wants is removed");
    assert_eq!(printed(&machine, &format!("ls /etc/systemd/system | grep -c '^{name}' || true")).await?, "0", "its files are gone");
    Ok(())
}

#[tokio::test]
async fn on_an_owned_machine_the_baseline_is_read_and_the_engines_own_install_is_made_edited_and_removed() -> Result<(), Untried> {
    #[expect(clippy::disallowed_methods, reason = "A machine reaches a trial through the variables its person set, which no argument of a test carries")]
    let variable = |name: &'static str| env::var(name).map_err(|source| Untried::Unset { name, source });
    let ssh = Ssh { host: Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?, user: None };
    let machine = connected(&ssh, Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?), PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?).await?;
    let steps = baseline("root", &held(&machine).await?);
    if !steps.is_empty() {
        return Err(Untried::Owned { steps });
    }
    let units = "systemctl list-unit-files --no-legend 'zirbana.*' | wc -l; test -e /var/lib/zirbana && echo held || echo absent";
    let before = printed(&machine, units).await?;
    assert_eq!(before.lines().collect::<Vec<_>>(), ["0", "absent"], "the owned machine holds none of the engine's units or files before the case");
    let folder = tempfile::tempdir()?;
    let (reached, engine) = (machine.clone(), engine(folder.path())?);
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
