use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::PathBuf;

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use tokio::time;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use super::exit_timeout;
use crate::errors::ServiceError;
use crate::manager::{Control, ServiceManager, Supervisor};
use crate::service::ServiceId;
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Domain<'manager> {
    manager: &'manager ServiceManager,
    scope: Scope,
    name: String,
}

impl<'manager> Domain<'manager> {
    pub(crate) async fn connect(manager: &'manager ServiceManager, scope: Scope) -> Result<Self, ServiceError> {
        const USER: &str = r#"uid=$(id -u) && if launchctl print "gui/$uid" >/dev/null 2>&1; then printf 'gui/%s' "$uid"; else printf 'user/%s' "$uid"; fi"#;
        let name = match scope {
            Scope::System => "system".to_owned(),
            Scope::User => String::from_utf8_lossy_owned(manager.machine.exec(shell(USER, [""; 0]), &[], Privilege::User).await?),
        };
        Ok(Self { manager, scope, name })
    }

    fn target(&self, service: &str) -> String { format!("{}/{service}", self.name) }

    async fn run(&self, arguments: &[&str]) -> Result<CommandOutput, ServiceError> { Ok(self.manager.machine.run(core::iter::once(&"launchctl").chain(arguments), &[], self.scope.into()).await?) }

    async fn require(&self, arguments: &[&str]) -> Result<Vec<u8>, ServiceError> { self.success(arguments, self.run(arguments).await?) }

    fn success(&self, arguments: &[&str], output: CommandOutput) -> Result<Vec<u8>, ServiceError> { Ok(self.manager.machine.require_success(output, || format!("launchctl {}", arguments.join(" ")))?) }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, ServiceError> {
        let printed = self.require(&["list"]).await?;
        let listed = String::from_utf8_lossy(&printed);
        let job = |line: &str| {
            let [pid, status, label] = line.split('\t').next_chunk().ok()?;
            let ended = || match status {
                "-" => Some(ExitStatus::Exited(0)),
                status => status.parse::<i32>().ok().map(|code| u32::try_from(code).map_or(ExitStatus::Signalled(code.saturating_neg()), ExitStatus::Exited)),
            };
            let process = pid.parse::<NonZero<u32>>().ok().map(|running| ProcessState::Running { pid: running }).or_else(|| ended().map(ProcessState::Ended));
            Some((label.to_owned(), process?))
        };
        listed.lines().skip(1).map(|line| job(line).ok_or_else(|| self.manager.machine.malformed(format!("launchd job `{line}`"), None).into())).collect()
    }

    async fn disabled(&self) -> Result<BTreeSet<String>, ServiceError> {
        let printed = self.manager.machine.exec(["launchctl", "print-disabled", &self.name], &[], Privilege::User).await?;
        let lines = String::from_utf8_lossy_owned(printed);
        Ok(lines.lines().filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\" => disabled").map(str::to_owned)).collect())
    }

    async fn unload(&self, service: &str) -> Result<(), ServiceError> {
        const GRACE: Duration = Duration::from_secs(10);
        const ABSENT: [ExitStatus; 3] = [ExitStatus::Exited(3), ExitStatus::Exited(112), ExitStatus::Exited(113)];
        const IN_PROGRESS: ExitStatus = ExitStatus::Exited(36);
        let within = self.lists(service).await?.values().filter_map(|list| exit_timeout(list)).max().unwrap_or(GRACE).saturating_add(GRACE);
        let arguments = ["bootout", &self.target(service)];
        let leaving = async {
            match self.run(&arguments).await? {
                output if ABSENT.contains(&output.status) => return Ok(()),
                output if output.status == IN_PROGRESS => (),
                output => drop(self.success(&arguments, output)?),
            }
            for delay in ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(within / 20).without_max_times().build() {
                if !self.jobs().await?.contains_key(service) {
                    break;
                }
                time::sleep(delay).await;
            }
            Ok(())
        };
        time::timeout(within, leaving).await.map_err(|_| MachineError::Timeout { host: self.manager.machine.host().into_owned(), operation: format!("launchctl {}", arguments.join(" ")) })?
    }

    async fn lists(&self, service: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, ServiceError> {
        let id = ServiceId::new(service.to_owned(), self.scope);
        let lists = [Start::Login, Start::Manual].map(|start| self.manager.unit_path(&id, start));
        Ok(self.manager.machine.read_all(lists.iter().map(AsRef::as_ref), self.scope.into()).await?)
    }
}

#[async_trait]
impl Supervisor for Domain<'_> {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let listable = self.scope == Scope::User || !installed.is_empty() || (matches!(self.manager.machine, Machine::Local) && rustix::process::geteuid().is_root());
        let jobs = if listable { self.jobs().await? } else { BTreeMap::new() };
        let owned = jobs.into_iter().filter(|(name, _)| name.starts_with(prefix)).collect::<Vec<_>>();
        let disabled = if owned.is_empty() { BTreeSet::new() } else { self.disabled().await? };
        let status = |(name, process): (String, ProcessState)| {
            let enabled = disabled.contains(&name).then_some(false);
            (name, ServiceStatus { process, enabled, ..ServiceStatus::default() })
        };
        Ok(owned.into_iter().map(status).collect())
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> { Ok(ServiceStatus { process: self.jobs().await?.remove(name).unwrap_or_default(), ..ServiceStatus::default() }) }

    async fn start(&self, name: &str, _: bool, restart: bool) -> Result<(), ServiceError> {
        let machine = &self.manager.machine;
        machine.exec(["mkdir", "-p", "--"].map(OsStr::new).into_iter().chain([self.manager.folders(self.scope).logs.as_os_str()]), &[], self.scope.into()).await?;
        if self.disabled().await?.contains(name) {
            self.require(&["enable", &self.target(name)]).await?;
        }
        match self.status(name).await?.process {
            ProcessState::Running { .. } if !restart => return Ok(()),
            ProcessState::NotLoaded => (),
            ProcessState::Running { .. } | ProcessState::Ended(_) => self.unload(name).await?,
        }
        let agent = self.manager.unit_path(&ServiceId::new(name.to_owned(), self.scope), Start::Login);
        let held = self.lists(name).await?;
        let list = if held.contains_key(&agent) { &agent } else { held.keys().next().unwrap_or(&agent) };
        Ok(machine.exec(["launchctl", "bootstrap", &self.name].map(OsStr::new).into_iter().chain([list.as_os_str()]), &[], self.scope.into()).await.map(drop)?)
    }

    async fn stop(&self, name: &str, _: bool) -> Result<(), ServiceError> { self.unload(name).await }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        const UNLOADED: ExitStatus = ExitStatus::Exited(113);
        let target = self.target(name);
        match action {
            Control::Start | Control::Restart => {
                let arguments = core::iter::once("kickstart").chain((action == Control::Restart).then_some("-k")).chain([target.as_str()]).collect::<Vec<_>>();
                match self.run(&arguments).await? {
                    output if output.status == UNLOADED => self.start(name, false, false).await,
                    output => self.success(&arguments, output).map(drop),
                }
            }
            Control::Stop => self.unload(name).await,
            Control::Enable => self.require(&["enable", &target]).await.map(drop),
            Control::Disable => self.require(&["disable", &target]).await.map(drop),
            Control::Signal(signal) => self.require(&["kill", &format!("SIG{signal}"), &target]).await.map(drop),
        }
    }
}
