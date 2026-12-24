use core::iter;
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
use zirbana_terminal::process::ExitStatus;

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

    async fn run(&self, arguments: &[&str], tolerated: &[u32]) -> Result<(ExitStatus, Vec<u8>), ServiceError> {
        let output = self.manager.machine.run(iter::once(&"launchctl").chain(arguments), &[], self.scope.into()).await?;
        let status = output.status;
        match status {
            ExitStatus::Exited(code) if tolerated.contains(&code) => Ok((status, output.stdout)),
            _ => Ok((status, self.manager.machine.require_success(output, || format!("launchctl {}", arguments.join(" ")))?)),
        }
    }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, ServiceError> {
        let (_, printed) = self.run(&["list"], &[]).await?;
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
        const ABSENT_OR_LEAVING: [u32; 4] = [3, 36, 112, 113];
        let within = self.lists(service).await?.values().filter_map(|list| exit_timeout(list)).max().unwrap_or(GRACE).saturating_add(GRACE);
        let arguments = ["bootout", &self.target(service)];
        let leaving = async {
            self.run(&arguments, &ABSENT_OR_LEAVING).await?;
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

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> {
        let machine = &self.manager.machine;
        machine.exec(["mkdir", "-p", "--"].map(OsStr::new).into_iter().chain([self.manager.folders(self.scope).logs.as_os_str()]), &[], self.scope.into()).await?;
        if self.disabled().await?.contains(name) {
            self.run(&["enable", &self.target(name)], &[]).await?;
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
        const UNLOADED: u32 = 113;
        let (target, signal) = (self.target(name), if let Control::Signal(signal) = action { format!("SIG{signal}") } else { String::new() });
        let arguments = match action {
            Control::Stop => return self.unload(name).await,
            Control::Start => vec!["kickstart", &target],
            Control::Restart => vec!["kickstart", "-k", &target],
            Control::Enable => vec!["enable", &target],
            Control::Disable => vec!["disable", &target],
            Control::Signal(_) => vec!["kill", &signal, &target],
        };
        let kicked = matches!(action, Control::Start | Control::Restart);
        match self.run(&arguments, if kicked { &[UNLOADED] } else { &[] }).await? {
            (ExitStatus::Exited(UNLOADED), _) => self.start(name, false).await,
            _ => Ok(()),
        }
    }
}
