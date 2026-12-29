use core::{convert::identity, fmt, iter, num::NonZero};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::future::{join, join3};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use uuid::Uuid;

use super::{RELEASE, Release};
use crate::commands::{Privilege, shell};
use crate::files::Content;
use crate::packages::Packages;
use crate::{Machine, MachineError, docker};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK: &str = concat!("/run/lock/", env!("CARGO_PKG_NAME"), "-updates.lock");

const RESTORE: &str = r#"
    restore() {
        failed=0
        for service do
            process=$(systemctl show --property=MainPID --value -- "$service")
            case $(readlink "/proc/$process/exe" 2>/dev/null) in
                *' (deleted)') systemctl restart -- "$service";;
                *) systemctl start -- "$service";;
            esac || failed=1
        done
        return "$failed"
    }"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, strum::Display, VariantArray)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum PackageCommand {
    Refresh,
    Security,
    Docker,
}

impl Release {
    fn commands(self, preferences: &Path, docker: &[&str]) -> (BTreeMap<PackageCommand, Vec<String>>, Option<Content>) {
        const APT: &[&str] = &["apt-get", "-y", "-o", "DPkg::Lock::Timeout=300", "-o", "Dpkg::Options::=--force-confold"];
        const DNF: &[&str] = &["dnf", "-y", "upgrade"];
        const CONFIGURED: &[&str] = &["sh", "-c", r#"dpkg --configure -a && exec "$@""#, "sh"];
        let selection = format!("Dir::Etc::Preferences={}", preferences.display());
        let (commands, pins) = match self {
            Self::Apt { archive } => {
                let security = &["-o", selection.as_str(), "-o", "APT::Default-Release=", "--no-remove", "--with-new-pkgs", "upgrade"];
                let commands = vec![
                    (PackageCommand::Refresh, [APT, &["-o", "APT::Update::Error-Mode=any", "update"]].concat()),
                    (PackageCommand::Security, [CONFIGURED, APT, security].concat()),
                    (PackageCommand::Docker, [CONFIGURED, APT, &["--no-remove", "--only-upgrade", "install", "--"], docker].concat()),
                ];
                let pins = format!("Package: *\nPin: release {archive}\nPin-Priority: 990\n\nPackage: *\nPin: release *\nPin-Priority: -1\n");
                (commands, Some(Content::file(pins, 0o644)))
            }
            Self::Dnf => (vec![(PackageCommand::Security, [DNF, &["--security"]].concat()), (PackageCommand::Docker, [DNF, &["--"], docker].concat())], None),
        };
        let needed = commands.into_iter().filter(|(command, _)| *command != PackageCommand::Docker || !docker.is_empty());
        (needed.map(|(command, words)| (command, words.into_iter().map(str::to_owned).collect())).collect(), pins)
    }
}

#[derive(Serialize, Deserialize)]
struct Plan {
    services: Vec<String>,
    commands: BTreeMap<PackageCommand, Vec<String>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Run {
    invocation: Uuid,
    status: Option<u8>,
}

struct Record {
    plan: Plan,
    runs: BTreeMap<PackageCommand, Run>,
}

impl Record {
    fn remaining(&self) -> impl Iterator<Item = (&PackageCommand, &Vec<String>)> { self.plan.commands.iter().filter(|(command, _)| self.runs.get(*command).is_none_or(|run| run.status != Some(0))) }
}

enum UnitState {
    Running,
    Failed(String),
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Outstanding {
    pub attempt: Attempt,
    pub invocation: Uuid,
    pub command: PackageCommand,
}

impl fmt::Display for Outstanding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "unknown outcome of `{}` in `{}`. Inspect `journalctl _SYSTEMD_INVOCATION_ID={}` and the package history before deciding whether to retry",
            self.command,
            self.attempt.unit(),
            self.invocation.simple()
        )
    }
}

impl Outstanding {
    pub async fn resolve(&self, machine: &Machine, resolution: Resolution) -> Result<(), MachineError> {
        let Self { attempt, invocation, command } = *self;
        let completed = serde_json::to_vec(&Run { invocation, status: Some(0) }).map_err(|source| machine.failed("record a completed package command", Some(source.into())))?;
        let content = match resolution {
            Resolution::Completed => Content::file(completed, 0o644),
            Resolution::Retry => Content::Absent,
        };
        let resolving = async {
            let (state, record) = attempt.read(machine).await?;
            (attempt.update(&state, record.as_ref()) == Update::Uncertain(*self))
                .ok_or_else(|| machine.failed(format!("decide on `{command}` of invocation {}, which awaits no decision", invocation.simple()), None))?;
            machine.place([(attempt.run(command), content)], Privilege::Root).await?;
            attempt.clear(machine, &state).await
        };
        machine.while_locked(Path::new(LOCK), Privilege::Root, resolving, identity).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Completed,
    Retry,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("{0}")]
    Unit(String),
    #[error("`{command}` exited with status {code}")]
    Package { command: PackageCommand, code: NonZero<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Absent,
    Running,
    Interrupted,
    Uncertain(Outstanding),
    Finished,
    Failed(Failure),
}

// --- [ATTEMPT]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub host: Uuid,
    pub id: Uuid,
}

impl Attempt {
    #[must_use]
    pub fn unit(self) -> String { format!("upkeep-{}.service", self.id.simple()) }

    fn folder(self) -> PathBuf { Path::new(concat!("/var/lib/", env!("CARGO_PKG_NAME"), "/updates")).join(self.unit()) }

    fn run(self, command: PackageCommand) -> PathBuf { self.folder().join(command.to_string()) }

    // --- [OBSERVATION]

    pub async fn progress(self, machine: &Machine) -> Result<Update, MachineError> {
        let (state, record) = self.read(machine).await?;
        Ok(self.update(&state, record.as_ref()))
    }

    async fn read(self, machine: &Machine) -> Result<(UnitState, Option<Record>), MachineError> {
        let unit = self.unit();
        let (boot, properties) = join(machine.boot(), machine.show_units(["ActiveState", "Job", "Result"], [unit.as_str()])).await;
        (boot?.host == self.host).ok_or_else(|| machine.failed(format!("continue `{unit}`, which began on another machine"), None))?;
        let properties = properties?.pop().ok_or_else(|| machine.malformed("state of the update unit", None))?;
        let state = match properties.each_ref().map(String::as_str) {
            ["failed", _, result] => UnitState::Failed(result.to_owned()),
            ["inactive", "" | "0", _] => UnitState::Ended,
            ["active" | "activating" | "deactivating" | "inactive" | "refreshing" | "reloading", ..] => UnitState::Running,
            _ => return Err(machine.malformed("state of the update unit", None)),
        };
        let plan = self.folder().join("plan");
        let commands = PackageCommand::VARIANTS.iter().map(|&command| (command, self.run(command))).collect::<Vec<_>>();
        let files = machine.read_all(commands.iter().map(|(_, path)| path.as_path()).chain([plan.as_path()]), Privilege::Root).await?;
        let Some(plan) = files.get(&plan) else { return Ok((state, None)) };
        let runs = commands.iter().filter_map(|(command, path)| Some((*command, machine.decode(&format!("`{}`", path.display()), files.get(path)?))));
        let runs = runs.map(|(command, run)| run.map(|run| (command, run))).collect::<Result<_, _>>()?;
        Ok((state, Some(Record { plan: machine.decode("plan of the updates", plan)?, runs })))
    }

    fn update(self, state: &UnitState, record: Option<&Record>) -> Update {
        let unfinished = record.and_then(|record| record.runs.iter().find(|(_, run)| run.status != Some(0)));
        let outcome = unfinished.map(|(&command, run)| match run.status.and_then(NonZero::new) {
            Some(code) => Update::Failed(Failure::Package { command, code }),
            None => Update::Uncertain(Outstanding { attempt: self, invocation: run.invocation, command }),
        });
        match (state, outcome, record) {
            (UnitState::Running, ..) => Update::Running,
            (UnitState::Failed(_) | UnitState::Ended, Some(outcome), _) => outcome,
            (UnitState::Failed(result), None, _) => Update::Failed(Failure::Unit(result.clone())),
            (UnitState::Ended, None, None) => Update::Absent,
            (UnitState::Ended, None, Some(record)) => record.remaining().next().map_or(Update::Finished, |_| Update::Interrupted),
        }
    }

    // --- [INSTALLATION]

    pub async fn start(self, machine: &Machine) -> Result<(), MachineError> {
        const WORKER: &str = r#"
            save() {
                printf '{"invocation":"%s","status":%s}\n' "$INVOCATION_ID" "$1" >"$record.new" &&
                    sync -- "$record.new" && mv -fT -- "$record.new" "$record" && sync -- "$folder"
            }
            run() {
                record=$folder/$1
                shift
                save null || exit
                "$@" 9<&-
                status=$?
                save "$status" || exit
                test "$status" -eq 0 || exit "$status"
            }
            exec 9<"${folder%/*}"
            flock 9
            trap 'status=$?; restore $services || test "$status" -ne 0 || status=1; exit "$status"' EXIT"#;
        let starting = async {
            let (unit, folder) = (self.unit(), self.folder());
            let (state, record) = self.read(machine).await?;
            match self.update(&state, record.as_ref()) {
                Update::Running | Update::Finished => return Ok(()),
                Update::Uncertain(outstanding) => return Err(machine.failed(format!("start `{unit}`: {outstanding}"), None)),
                Update::Absent | Update::Interrupted | Update::Failed(_) => (),
            }
            let record = match record {
                Some(record) => record,
                None => Record { plan: self.plan(machine).await?, runs: BTreeMap::new() },
            };
            let commands = record.remaining().map(|(command, words)| shlex::try_join(words.iter().map(String::as_str)).map(|words| format!("run {command} {words}")));
            let commands = commands.process_results(|mut commands| commands.join("\n")).map_err(|source| machine.failed("quote a package command", Some(source.into())))?;
            let variables = format!("folder={} services='{}'", folder.display(), record.plan.services.join(" "));
            let script = folder.join("worker");
            machine.place([(&script, Content::file([&variables, RESTORE, WORKER, &commands].join("\n"), 0o644))], Privilege::Root).await?;
            self.clear(machine, &state).await?;
            let options = ["--service-type=oneshot", "--no-block", "--setenv=DEBIAN_FRONTEND=noninteractive", "--setenv=LC_ALL=C", "--", "sh"];
            let command = iter::chain(["systemd-run", "--unit", &unit, "--description", &unit], options).map(OsStr::new).chain([script.as_os_str()]);
            let reply = machine.run(command, &[], Privilege::Root).await?;
            machine.require_success(reply, || format!("start update unit `{unit}`")).map(drop)
        };
        machine.while_locked(Path::new(LOCK), Privilege::Root, starting, identity).await
    }

    async fn plan(self, machine: &Machine) -> Result<Plan, MachineError> {
        const DISTRIBUTED: [&str; 6] = ["docker.io", "docker-compose-v2", "moby-engine", "docker-cli", "containerd", "runc"];
        const SERVICES: [&str; 2] = ["containerd.service", "docker.service"];
        let (release, packages, states) = join3(machine.read(Path::new(RELEASE), Privilege::User), Packages::observe(machine), machine.show_units(["ActiveState"], SERVICES)).await;
        let services = iter::zip(SERVICES, states?).filter(|(_, [state])| state == "active").map(|(service, _)| service.to_owned()).collect();
        let packages = packages?;
        let docker = packages.present(docker::PACKAGES.into_iter().chain(DISTRIBUTED)).collect::<Vec<_>>();
        let preferences = self.folder().join("preferences");
        let (commands, pins) = Release::read(machine, &release?.unwrap_or_default())?.commands(&preferences, &docker);
        let plan = Plan { services, commands };
        let bytes = serde_json::to_vec(&plan).map_err(|source| machine.failed("record the plan of the updates", Some(source.into())))?;
        let recorded = (self.folder().join("plan"), Content::file(bytes, 0o644));
        machine.place(pins.map(|pins| (preferences, pins)).into_iter().chain([recorded]), Privilege::Root).await?;
        Ok(plan)
    }

    // --- [RECOVERY]

    pub async fn reset(self, machine: &Machine) -> Result<(), MachineError> {
        let restoring = async {
            let (state, record) = self.read(machine).await?;
            (!matches!(state, UnitState::Running)).ok_or_else(|| machine.failed(format!("reset `{}` while it runs", self.unit()), None))?;
            let services = record.map_or_default(|record| record.plan.services);
            let restored = machine.run(shell(&format!("{RESTORE}\nrestore \"$@\""), services), &[], Privilege::Root).await?;
            machine.require_success(restored, || format!("restore the services `{}` interrupted", self.unit())).map(drop)
        };
        machine.while_locked(Path::new(LOCK), Privilege::Root, restoring, identity).await
    }

    async fn clear(self, machine: &Machine, state: &UnitState) -> Result<(), MachineError> {
        match state {
            UnitState::Failed(_) => machine.exec(["systemctl", "reset-failed", "--", &self.unit()], &[], Privilege::Root).await.map(drop),
            UnitState::Running | UnitState::Ended => Ok(()),
        }
    }
}
