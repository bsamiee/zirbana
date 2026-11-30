use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::{panic, thread};

use nonempty_collections::NEVec;
use russh::keys::{PublicKey, load_secret_key};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_docker::{DockerError, Provision, RELEASE, dialed, file, prepared};
use zirbana_document::{Host, Kind, Name, Os, Refusal, Scope, Size, Ssh, Subject, UserName};
use zirbana_supervisor::{At, SupervisorError};
use zirbana_machine::{Held, Installed, Login, MachineError, Step, baseline, converged, held, read};
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_planner::PlannerError;
use zirbana_ssh::{Connection, SshError, connected, succeeded};
use zirbana_supervisor::{
    Act, Change, Endpoint, Install, Status, changed, contents, digested, folder, found, housekeeping, installed, located, observed, placed, planned, prefixed, read_status, timed, timer,
};

use crate::support::{daemons, musl};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const GUEST: &str = "zirbana-trial-s6";
const ROOT: &str = "/root";

const STOP: Duration = Duration::from_secs(11);

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`limactl` exited {status}: {err}")]
    Lima { status: ExitStatus, err: String },
    #[error("the guest holds no address on `lima0`")]
    Unaddressed,
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error(transparent)]
    Key(#[from] russh::keys::Error),
    #[error(transparent)]
    SshKey(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Driver(#[from] SupervisorError),
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error("the machine's baseline was not read: {0:?}")]
    Machines(NEVec<MachineError>),
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<SupervisorError>),
    #[error("the guest's programs were not installed: {0:?}")]
    Prepared(NEVec<DockerError>),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error("refused: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Plan(Box<PlannerError>),
    #[error("planning failed: {0:?}")]
    Planned(NEVec<PlannerError>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<PlannerError> for Untried {
    fn from(value: PlannerError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<NEVec<SupervisorError>> for Untried {
    fn from(value: NEVec<SupervisorError>) -> Self { Self::Drivers(value) }
}

impl From<NEVec<MachineError>> for Untried {
    fn from(value: NEVec<MachineError>) -> Self { Self::Machines(value) }
}

impl From<NEVec<PlannerError>> for Untried {
    fn from(value: NEVec<PlannerError>) -> Self { Self::Planned(value) }
}

async fn reading(machine: &Connection) -> Result<Held, Untried> { Ok(held(&read(machine).await?)) }

async fn printed(machine: &Connection, command: &str) -> Result<String, Untried> { Ok(String::from_utf8_lossy(&succeeded(machine, ["sh", "-c", command], b"").await?).trim_end().to_owned()) }

async fn installed_and_edited(machine: &Connection, engine: &Path) -> Result<(), Untried> {
    let (on, home) = (Endpoint::Machine(machine), Path::new(ROOT));
    let here = Endpoint::Here(cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    });
    let (name, wanted) = (housekeeping(EngineHome::System), timer(Os::Linux, EngineHome::System)?);
    let copy = kept(EngineHome::System, Own::Engine { version: VERSION });
    let install = async || -> Result<Install, Untried> {
        let differs = digested(here, engine).await? != digested(on, &copy).await?;
        let held = contents(on, wanted.keys().map(PathBuf::as_path)).await?;
        Ok(installed(EngineHome::System, differs, wanted.clone(), &held, timed(on, Scope::System, &name).await?))
    };
    let installing = async |planned: &Install| -> Result<(), Untried> {
        if planned.differs {
            placed(on, Scope::System, &(copy.clone(), engine.to_owned())).await?;
        }
        Ok(changed(on, home, &planned.timer).await?)
    };
    let first = install().await?;
    assert_eq!(first, Install { version: VERSION.to_owned(), differs: true, timer: change(&name, Act::Load(wanted.clone())) }, "a first plan writes the copy and loads the timer");
    installing(&first).await?;
    assert_eq!(printed(machine, &format!("stat -c '%a %U' {}", copy.display())).await?, "755 root", "the copy is written at mode 0755, owned by root");
    let states = [printed(machine, &format!("systemctl is-enabled {name}.timer")).await?, printed(machine, &format!("systemctl is-active {name}.timer")).await?];
    assert_eq!(states, ["enabled", "active"], "the timer is enabled and started");
    assert_eq!(install().await?, Install { version: VERSION.to_owned(), differs: false, timer: change(&name, Act::Unchanged) }, "a second plan changes nothing");

    let service = folder(Os::Linux, EngineHome::System).join(format!("{name}.service"));
    printed(machine, &format!("sudo -n sed -i 's/^Nice=1$/Nice=5/' {}", service.display())).await?;
    assert_eq!(install().await?.timer, change(&name, Act::Reload { files: wanted.clone(), within: STOP }), "a hand edit of the timer's unit is seen by the next plan");
    installing(&install().await?).await?;
    assert_eq!(printed(machine, &format!("systemctl show --property=Nice --value {name}.service")).await?, "1", "the reload takes the engine's bytes again");
    assert_eq!(install().await?.timer, change(&name, Act::Unchanged), "after the reload nothing is left to change");
    Ok(())
}

fn change(name: &str, act: Act) -> Change { Change { name: name.to_owned(), scope: Scope::System, act, upload: None, ready: None } }

struct Stand(TempDir);

impl Stand {
    fn limactl<I>(&self, arguments: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(kept(EngineHome::User(self.0.path()), Own::Limactl));
        command.args(arguments).env("LIMA_HOME", kept(EngineHome::User(self.0.path()), Own::In(Subfolder::Lima))).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").stdin(Stdio::null());
        command
    }

    fn ran<I>(&self, arguments: I) -> Result<String, Untried>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let output = self.limactl(arguments).output()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
            .ok_or_else(|| Untried::Lima { status: output.status, err: String::from_utf8_lossy(&output.stderr).into_owned() })
    }

    fn shell(&self, words: &[&str]) -> Result<String, Untried> { self.ran(iter::chain(&["shell", "--workdir", "/", GUEST], words)) }
}

impl Drop for Stand {
    fn drop(&mut self) {
        let deleted = fs_err::exists(kept(EngineHome::User(self.0.path()), Own::Limactl))
            .map_err(Untried::from)
            .and_then(|fetched| if fetched { self.ran(["delete", "--force", GUEST]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

#[derive(Debug, serde::Deserialize)]
struct Guest {
    base: String,
}

#[tokio::test]
async fn on_a_stand_in_one_path_brings_a_bare_machine_to_its_baseline_and_its_daemons_and_sweep_run_there() -> Result<(), Untried> {
    let engine = tokio::task::spawn_blocking(|| musl("zirbana", &["--package", "zirbana-cli"])).await.unwrap_or_else(|failed| panic::resume_unwind(failed.into_panic()))?;
    let stand = Stand(tempfile::Builder::new().prefix("zirbana-trial-s6-").tempdir_in("/tmp")?);
    let logged = |step: &str| writeln!(io::stdout(), "{step}");
    prepared(stand.0.path()).await.map_err(Untried::Prepared)?;
    let sized = zirbana_document::Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None };
    let guest = file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "");
    let Guest { base } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&guest))?;
    let stand_in = json!({
        "vmType": "vz",
        "base": base,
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
    let key = Arc::new(load_secret_key(kept(EngineHome::User(stand.0.path()), Own::In(Subfolder::Lima)).join("_config/user"), None)?);
    stand.shell(&["sh", "-c", r#"sudo install -D -m 0600 "$HOME/.ssh/authorized_keys" /root/.ssh/authorized_keys"#])?;
    let reach = async |login: &str| -> Result<Connection, Untried> { Ok(connected(&Ssh { host: host.clone(), user: login.parse::<UserName>()? }, Arc::clone(&key), host_key.clone()).await?) };

    let root = reach("root").await?;
    let bare = reading(&root).await?;
    assert_eq!((&bare.docker, bare.login), (&None, Login::Root), "the stand-in holds no Docker, and root logs in");
    let steps = baseline(&bare);
    assert_eq!(steps.first(), Some(&Step::Docker(Provision::Install)), "Docker first, and root joins no group");
    assert!(!steps.contains(&Step::Docker(Provision::Join)), "root reaches Docker's socket with no group: {steps:?}");
    let root = converged(root, &steps).await?;
    logged("baseline converged as root")?;
    let now = reading(&root).await?;
    assert_eq!(baseline(&now), vec![], "a second plan of the baseline as root has nothing to do");
    let pinned = Installed { release: RELEASE.to_string(), running: true };
    assert_eq!((now.docker, now.git), (Some(pinned.clone()), true), "Docker at the pin, its daemon running, and Git found");
    printed(&root, "systemctl stop docker.service").await?;
    assert_eq!(baseline(&reading(&root).await?), vec![], "an idle daemon its socket still starts needs no start");
    printed(&root, "systemctl stop docker.socket docker.service").await?;
    let stopped = reading(&root).await?;
    assert_eq!(stopped.docker, Some(Installed { running: false, ..pinned.clone() }), "a stopped daemon keeps its release");
    assert_eq!(baseline(&stopped), vec![Step::Docker(Provision::Start)], "a stopped daemon at the pin is started, never installed again");
    let root = converged(root, &[Step::Docker(Provision::Start)]).await?;
    assert_eq!(reading(&root).await?.docker, Some(pinned), "the start leaves the daemon running at the pin");

    let machine = reach(&user).await?;
    assert_eq!(baseline(&reading(&machine).await?), vec![Step::Docker(Provision::Join)], "the user joins `docker` where root's converge left nothing else");
    let machine = converged(machine, &[Step::Docker(Provision::Join)]).await?;
    let version = dialed(&machine)?.version().await?;
    assert_eq!(version.version, Some(RELEASE.to_string()), "the new connection holds the group, and reaches Docker as the user");

    installed_and_edited(&machine, Path::new(engine.as_std_path())).await?;
    let (timer, folder) = (housekeeping(EngineHome::System), kept(EngineHome::System, Own::Folder));
    let (stale, orphan) = (folder.join("engine/0.0.0-zirbana-trial-stale/zirbana"), folder.join("logs/zirbana.zirbana-trial-s6.local.gone.log"));
    printed(&machine, &format!("sudo -n install -D -m 0755 /dev/null {} && sudo -n install -D -m 0600 /dev/null {}", stale.display(), orphan.display())).await?;
    printed(&machine, &format!("sudo -n systemctl start {timer}.service")).await?;
    assert_eq!(printed(&machine, &format!("systemctl show --property=Result --value {timer}.service")).await?, "success", "the sweep exits 0");
    let left = format!(
        "for file in {} {} {}; do test -e \"$file\" && echo held || echo absent; done",
        stale.display(),
        orphan.display(),
        kept(EngineHome::System, Own::Engine { version: VERSION }).display()
    );
    assert_eq!(printed(&machine, &left).await?.lines().collect::<Vec<_>>(), ["absent", "absent", "held"], "what no unit names goes, the copy the timer runs stays");
    logged("the system timer's sweep ran")?;

    let (on, home) = (Endpoint::Machine(&machine), PathBuf::from(printed(&machine, "printf %s \"$HOME\"").await?));
    let backend = "zirbana-trial-s6";
    let (named, local) = (Name::try_new(backend)?, Name::try_new("local")?);
    let applied = async |rows: &Value| -> Result<Vec<(String, Scope, String)>, Untried> {
        let stated = daemons(Os::Linux, backend, rows)?;
        let programs = found(on, Os::Linux.default_path(), &stated, NonZero::<usize>::MIN).await?;
        let wanted = located(stated, &programs, &Subject::Thing { kind: Kind::Machine, name: Name::try_new(GUEST)? }).map_err(Untried::Refused)?;
        let observation = observed(on, &home, &named, &local, &wanted, NonZero::<usize>::MIN).await?;
        let plan = planned(Os::Linux, &prefixed(&named, &local), &home, &wanted, &observation, &Subject::Local)?.into_iter().flatten().collect::<Vec<_>>();
        for change in &plan {
            changed(on, &home, change).await?;
        }
        let word = |act: &Act| match act {
            Act::Load(_) => "Load",
            Act::Reload { files: _, within: _ } => "Reload",
            Act::Write(_) => "Write",
            Act::Unchanged => "Unchanged",
            Act::Remove { paths: _, within: _ } => "Remove",
        };
        Ok(plan.into_iter().map(|Change { name, scope, act, upload: _, ready: _ }| (name, scope, word(&act).to_owned())).collect())
    };
    let rows = json!([
        { "id": "daemon:web", "command": ["python3", "-m", "http.server", "--bind", "::1", "8765"], "scope": "system", "keep": { "ready": { "http": ":8765/", "within": "30s" } } },
        { "id": "daemon:napper", "command": ["sleep", "600"], "scope": "user", "keep": { "ready": { "exec": ["true"], "within": "10s" } } },
    ]);
    let [napper, web] = ["napper", "web"].map(|daemon| format!("zirbana.{backend}.local.{daemon}"));
    let plan = |acts: [&str; 2]| vec![(napper.clone(), Scope::User, acts[0].to_owned()), (web.clone(), Scope::System, acts[1].to_owned())];
    for scope in [Scope::User, Scope::System] {
        placed(on, scope, &(kept(EngineHome::new(scope, &home), Own::Engine { version: env!("CARGO_PKG_VERSION") }), engine.clone().into_std_path_buf())).await?;
    }
    assert_eq!(applied(&rows).await?, plan(["Load", "Load"]), "a first plan loads both, each once its probe passed");
    for (daemon, scope) in [(&napper, Scope::User), (&web, Scope::System)] {
        assert_matches!(read_status(on, scope, daemon).await?.status, Status::Running { pid: _ }, "{daemon} runs");
    }
    let unit = printed(&machine, &format!("cat /etc/systemd/system/{web}.service")).await?;
    assert!(unit.contains("ExecStart=:/usr/bin/python3 -m http.server --bind ::1 8765"), "the program as the machine holds it from `/`: {unit}");
    assert_eq!(applied(&rows).await?, plan(["Unchanged", "Unchanged"]), "a second plan changes nothing");
    printed(&machine, &format!("printf '# edited by hand\\n' | sudo -n tee -a /etc/systemd/system/{web}.service > /dev/null")).await?;
    assert_eq!(applied(&rows).await?, plan(["Unchanged", "Reload"]), "a hand edit of a daemon's unit is seen and reloaded");
    assert_eq!(applied(&json!([])).await?, plan(["Remove", "Remove"]), "units no row wants are removed");
    assert_eq!(printed(&machine, &format!("ls /etc/systemd/system {}/.config/systemd/user | grep -c '^zirbana.{backend}' || true", home.display())).await?, "0", "their files are gone");

    printed(&root, "useradd -m zirbana-trial-plain && install -D -m 0600 -o zirbana-trial-plain /root/.ssh/authorized_keys /home/zirbana-trial-plain/.ssh/authorized_keys").await?;
    let unraised = reach("zirbana-trial-plain").await?;
    let system = daemons(Os::Linux, backend, &json!([{ "id": "daemon:web", "command": ["python3"], "scope": "system" }]))?;
    let refused = found(Endpoint::Machine(&unraised), Os::Linux.default_path(), &system, NonZero::<usize>::MIN).await;
    assert_matches!(
        refused.as_ref().map_err(NEVec::split_first),
        Err((SupervisorError::Exited { at: At::Host(_), command: _, status: 1, said: _ }, [])),
        "a login `sudo -n` refuses fails its search, never reads its program as absent"
    );
    Ok(())
}
