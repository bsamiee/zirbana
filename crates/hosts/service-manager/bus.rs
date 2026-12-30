use core::{future::ready, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::{FutureExt, StreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use tokio::time::sleep;
use zbus::connection::socket::{BoxedSplit, ReadHalf, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::proxy::CacheProperties;
use zbus::{DeserializeDict, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Type, Variant, fdo};
use zbus_systemd::bus_label_escape;
use zbus_systemd::systemd1::{JobRemoved, ManagerProxy};
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError, Privilege};
use zirbana_terminal::process::{ExitStatus, Process, is_closed};

use crate::errors::ServiceError;
use crate::service::{FileKind, Service, Trigger};
use crate::status::{ActiveState, ExecutedCommand, Execution, LoadState, ProcessState, ServiceStatus, SystemState, UnitResult};
use crate::supervision::{Field, Reload, Scope, ServiceReload};
use crate::supervisor::{Control, Supervisor};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SYSTEM_UNITS: &str = "/etc/systemd/system";
pub(crate) const USER_UNITS: &str = ".config/systemd/user";

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

const NAME: &[u8] = b"org.freedesktop.systemd1\0";
const SENDER: &[u8] = b"\x07\x01s\0\x18\0\0\0org.freedesktop.systemd1\0";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TRANSPORT]

#[derive(Debug)]
struct Reader(tokio::io::ReadHalf<Process<MachineError>>);

#[derive(Debug)]
struct Writer(tokio::io::WriteHalf<Process<MachineError>>);

#[async_trait]
impl ReadHalf for Reader {
    async fn receive_message(&mut self, _: u64, received: &mut Vec<u8>, descriptors: &mut Vec<OwnedFd>) -> zbus::Result<Message> {
        self.fill(received, 16).await?;
        let (primary, length) = PrimaryHeader::parse_with_len(received)?;
        self.fill(received, length).await?;
        let mut frame = received.drain(..length).collect::<Vec<_>>();
        let (header, _) = frame.split_at_mut(length - primary.body_len() as usize);
        if let Some(first) = header.windows(SENDER.len()).position(|field| field == SENDER).and_then(|start| header.get_mut(start + SENDER.len() - NAME.len())) {
            *first = b':';
        }
        Message::from_parts(frame, descriptors)
    }

    async fn recvmsg(&mut self, buffer: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> { Ok((self.0.read(buffer).await?, Vec::new())) }

    fn auth_mechanism(&self) -> AuthMechanism { AuthMechanism::Anonymous }
}

impl Reader {
    async fn fill(&mut self, received: &mut Vec<u8>, length: usize) -> io::Result<()> {
        let start = received.len();
        received.resize(length.max(start), 0);
        self.0.read_exact(received.split_at_mut(start).1).await.map(drop)
    }
}

#[async_trait]
impl WriteHalf for Writer {
    async fn sendmsg(&mut self, buffer: &[u8], _: &[BorrowedFd<'_>]) -> io::Result<usize> { ignore_closed(self.0.write(buffer).await, buffer.len()) }

    async fn flush(&mut self) -> io::Result<()> { ignore_closed(self.0.flush().await, ()) }

    async fn close(&mut self) -> io::Result<()> { self.0.shutdown().await }
}

// --- [UNITS]

#[derive(Debug, Deserialize, Type)]
#[expect(dead_code, reason = "Their order is the signature `(sasbttttuii)` of a command")]
struct ExecCommand {
    path: String,
    arguments: Vec<String>,
    ignores_failure: bool,
    started_at: u64,
    started_at_monotonic: u64,
    ended_at: u64,
    ended_at_monotonic: u64,
    pid: u32,
    code: i32,
    status: i32,
}

#[derive(Debug, DeserializeDict, Type)]
#[zbus(signature = "a{sv}", rename_all = "PascalCase")]
struct UnitProperties {
    load_state: String,
    active_state: String,
    unit_file_state: String,
    fragment_path: String,
    drop_in_paths: Vec<PathBuf>,
    need_daemon_reload: bool,
    job: (u32, OwnedObjectPath),
    inactive_exit_timestamp: u64,
    active_exit_timestamp_monotonic: u64,
    inactive_exit_timestamp_monotonic: u64,
    result: Option<String>,
    #[zbus(rename = "MainPID")]
    main_pid: Option<u32>,
    exec_start: Option<Vec<ExecCommand>>,
    exec_main_code: Option<i32>,
    exec_main_status: Option<i32>,
    exec_main_exit_timestamp_monotonic: Option<u64>,
    exec_main_exit_timestamp: Option<u64>,
    #[zbus(rename = "NRestarts")]
    restarts: Option<u32>,
    memory_current: Option<u64>,
    #[zbus(rename = "NextElapseUSecRealtime")]
    next_elapse: Option<u64>,
    #[zbus(rename = "LastTriggerUSec")]
    last_trigger: Option<u64>,
}

impl UnitProperties {
    fn active(&self) -> ActiveState { self.active_state.parse().unwrap_or(ActiveState::Other) }

    fn load(&self) -> LoadState { self.load_state.parse().unwrap_or(LoadState::Other) }

    fn drop_ins(&self) -> impl Iterator<Item = &PathBuf> {
        let is_for_every_unit = |file: &Path| file.parent().and_then(Path::file_stem).is_some_and(|unit| Path::new(unit).extension().is_none());
        self.drop_in_paths.iter().filter(move |file| !is_for_every_unit(file))
    }

    fn overrides(&self, path: &Path) -> Vec<PathBuf> {
        let fragment = Some(PathBuf::from(&self.fragment_path)).filter(|fragment| !fragment.as_os_str().is_empty() && fragment != path);
        fragment.into_iter().chain(self.drop_ins().cloned()).collect()
    }

    fn is_finished(&self) -> bool {
        let is_stopped = |ended| (self.inactive_exit_timestamp_monotonic..ended).contains(&self.active_exit_timestamp_monotonic);
        let ended = self.exec_main_exit_timestamp_monotonic.is_some_and(|ended| ended > 0 && !is_stopped(ended));
        ended && self.active() == ActiveState::Inactive && self.result.as_deref() == Some("success")
    }
}

#[derive(Debug, Default, DeserializeDict, Type)]
#[zbus(signature = "a{sv}", rename_all = "PascalCase")]
struct UnitState {
    active_state: Option<String>,
    job: Option<(u32, OwnedObjectPath)>,
    #[zbus(rename = "MainPID")]
    main_pid: Option<u32>,
    exec_main_code: Option<i32>,
    exec_main_status: Option<i32>,
    exec_main_exit_timestamp: Option<u64>,
    result: Option<String>,
}

impl UnitState {
    fn read(signal: &Message) -> zbus::Result<Self> {
        let (_, state, _) = signal.body().deserialize::<(String, Self, Vec<String>)>()?;
        Ok(state)
    }

    fn then(self, next: Self) -> Self {
        Self {
            active_state: next.active_state.or(self.active_state),
            job: next.job.or(self.job),
            main_pid: next.main_pid.or(self.main_pid),
            exec_main_code: next.exec_main_code.or(self.exec_main_code),
            exec_main_status: next.exec_main_status.or(self.exec_main_status),
            exec_main_exit_timestamp: next.exec_main_exit_timestamp.or(self.exec_main_exit_timestamp),
            result: next.result.or(self.result),
        }
    }

    fn active(&self) -> Option<ActiveState> { self.active_state.as_deref().map(|state| state.parse().unwrap_or(ActiveState::Other)) }

    fn is_settled(&self) -> bool { self.job.as_ref().is_none_or(|(job, _)| *job == 0) }

    fn is_down(&self) -> bool { self.is_settled() && matches!(self.active(), Some(ActiveState::Failed | ActiveState::Inactive)) }

    fn is_exited(&self) -> bool { self.is_settled() && self.active() == Some(ActiveState::Active) && self.main_pid.and_then(NonZero::new).is_none() }

    fn end(self, former: ServiceStatus) -> ServiceStatus {
        let process = [process(self.main_pid, self.exec_main_code, self.exec_main_status), former.process].into_iter().find(|process| matches!(process, ProcessState::Ended(_)));
        ServiceStatus {
            process: process.unwrap_or_default(),
            active: Some(self.active().unwrap_or(ActiveState::Inactive)),
            exited_at: self.exec_main_exit_timestamp.and_then(timestamp).or(former.exited_at),
            memory_bytes: None,
            result: self.result.map(UnitResult::from).or(former.result),
            next: None,
            ..former
        }
    }
}

impl From<UnitProperties> for Execution {
    fn from(unit: UnitProperties) -> Self {
        let active = unit.active();
        Self {
            is_running: unit.job.0 != 0 || matches!(active, ActiveState::Activating | ActiveState::Reloading | ActiveState::Deactivating),
            result: unit.result.map_or(UnitResult::Success, UnitResult::from),
            commands: unit.exec_start.into_iter().flatten().map(|command| ExecutedCommand { command: command.arguments, exit: exit_status(command.code, command.status) }).collect(),
        }
    }
}

impl From<UnitProperties> for ServiceStatus {
    fn from(unit: UnitProperties) -> Self {
        let (masked, drop_ins) = (unit.load() == LoadState::Masked, unit.drop_ins().cloned().collect());
        Self {
            process: process(unit.main_pid, unit.exec_main_code, unit.exec_main_status),
            active: Some(unit.active()),
            since: timestamp(unit.inactive_exit_timestamp),
            exited_at: unit.exec_main_exit_timestamp.and_then(timestamp),
            enabled: match unit.unit_file_state.as_str() {
                "enabled" => Some(true),
                "enabled-runtime" | "linked" | "linked-runtime" | "disabled" | "static" | "indirect" => Some(false),
                _ => None,
            },
            restarts: unit.restarts,
            memory_bytes: unit.memory_current.filter(|&bytes| bytes < u64::MAX),
            finished: unit.is_finished(),
            result: unit.result.map(UnitResult::from),
            needs_reload: unit.need_daemon_reload,
            masked,
            next: unit.next_elapse.and_then(timestamp),
            last: unit.last_trigger.and_then(timestamp),
            fragment: Some(unit.fragment_path).filter(|path| !path.is_empty()).map(PathBuf::from),
            drop_ins,
        }
    }
}

// --- [MANAGER]

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub(crate) enum Job {
    Start,
    Restart,
    TryRestart,
    Stop,
    Reload,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub(crate) enum JobMode {
    Fail,
    IgnoreDependencies,
    Replace,
    ReplaceIrreversibly,
}

#[derive(Debug)]
pub(crate) struct Bus {
    manager: ManagerProxy<'static>,
    scope: Scope,
    folder: PathBuf,
    subscribed: OnceCell<()>,
}

impl Bus {
    pub(crate) async fn connect(machine: &Machine, scope: Scope, privilege: Privilege, folder: &Path, login: Option<&str>) -> Result<Option<Self>, ServiceError> {
        const BRIDGE: &str = r#"
            case $1 in user) socket=/run/user/$(id -u)/systemd/private;; *) socket=/run/systemd/private;; esac
            test -S "$socket" || { printf o; exit; }
            if test -w "$socket"; then elevation=
            elif test "$1" = user; then printf o; exit
            elif test -S /run/dbus/system_bus_socket; then printf b; exec systemd-stdio-bridge --system
            else elevation="sudo -n"; fi
            printf p
            exec $elevation systemd-stdio-bridge --bus-path="unix:path=$socket""#;
        let opening = async || {
            let switch = login.into_iter().flat_map(|login| ["runuser", "--user", login, "--"]).map(std::ffi::OsString::from);
            let invocation = switch.chain(shell(BRIDGE).args([scope.to_string()]));
            let mut bridge = machine.with_privilege(privilege).hold(invocation).await?.fail_on_exit_status();
            let route = bridge.read_u8().await?;
            let (read, write) = tokio::io::split(bridge);
            let halves: BoxedSplit = Split::new(Box::new(Reader(read)), Box::new(Writer(write)));
            let builder = Builder::socket(halves);
            let routed = match route {
                b'o' => return Ok(None),
                b'p' => builder.p2p(),
                _ => builder,
            };
            let connecting = async { ManagerProxy::builder(&routed.build().await?).cache_properties(CacheProperties::No).build().await };
            connecting.await.map(Some).map_err(bus_error("answer its message interface"))
        };
        let reloading = ExponentialBuilder::default().with_min_delay(Duration::from_millis(100)).with_max_times(5);
        let Some(manager) = opening.retry(reloading).when(|error| matches!(error, ServiceError::Bus { .. })).await? else { return Ok(None) };
        let searched = manager.unit_path().await.map_err(bus_error("name the folders it reads units from"))?;
        let subscribed = OnceCell::new_with((!manager.inner().connection().is_bus()).then_some(()));
        Ok(searched.iter().any(|read| Path::new(read) == folder).then(|| Self { manager, scope, folder: folder.to_owned(), subscribed }))
    }

    fn unit_path(&self, unit: &str) -> String { format!("{}/unit/{}", self.manager.inner().path(), bus_label_escape(unit)) }

    async fn properties(&self, unit: &str) -> Result<Option<Message>, ServiceError> {
        let manager = self.manager.inner();
        match manager.connection().call_method(Some(manager.destination()), self.unit_path(unit), Some(PROPERTIES), "GetAll", &("",)).await {
            Err(zbus::Error::FDO(error)) if matches!(error.as_ref(), fdo::Error::InvalidArgs(_)) => Ok(None),
            answer => answer.map(Some).map_err(bus_error(format!("read {unit}"))),
        }
    }

    async fn unit_properties(&self, unit: &str) -> Result<Option<UnitProperties>, ServiceError> {
        let properties = self.properties(unit).await?.map(|answer| answer.body().deserialize::<UnitProperties>()).transpose().map_err(bus_error(format!("read {unit}")))?;
        Ok(properties.filter(|properties| properties.load() != LoadState::NotFound || properties.active() != ActiveState::Inactive))
    }

    pub(crate) async fn unit_status(&self, unit: &str) -> Result<Option<ServiceStatus>, ServiceError> { Ok(self.unit_properties(unit).await?.map(ServiceStatus::from)) }

    pub(crate) async fn load_failure(&self, unit: &str, path: &Path) -> Result<Option<ServiceError>, ServiceError> {
        let (state, overrides, is_outdated) = self.unit_properties(unit).await?.map_or((LoadState::NotFound, Vec::new(), false), |unit| (unit.load(), unit.overrides(path), unit.need_daemon_reload));
        let is_loaded = state == LoadState::Loaded && overrides.is_empty() && !is_outdated;
        Ok((!is_loaded).then(|| ServiceError::NotLoaded { unit: unit.to_owned(), state, overrides }))
    }

    async fn read_status(&self, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        let [service, timer] = units(name);
        let (service, timer) = future::join(self.unit_status(&service), self.unit_status(&timer)).await;
        Ok(match (service?, timer?) {
            (Some(service), Some(timer)) => Some(ServiceStatus {
                process: service.process,
                exited_at: service.exited_at,
                restarts: service.restarts,
                memory_bytes: service.memory_bytes,
                result: service.result,
                needs_reload: service.needs_reload || timer.needs_reload,
                masked: service.masked || timer.masked,
                fragment: service.fragment.filter(|path| *path != self.folder.join(format!("{name}.service"))).or(timer.fragment),
                drop_ins: iter::chain(service.drop_ins, timer.drop_ins).collect(),
                ..timer
            }),
            (service, timer) => service.or(timer),
        })
    }

    fn queue<'bus>(&'bus self, job: Job, unit: &str, mode: JobMode) -> future::BoxFuture<'bus, zbus::Result<OwnedObjectPath>> {
        let (name, mode) = (unit.to_owned(), mode.to_string());
        match job {
            Job::Start => self.manager.start_unit(name, mode).boxed(),
            Job::Restart => self.manager.restart_unit(name, mode).boxed(),
            Job::TryRestart => self.manager.try_restart_unit(name, mode).boxed(),
            Job::Stop => self.manager.stop_unit(name, mode).boxed(),
            Job::Reload => self.manager.reload_or_try_restart_unit(name, mode).boxed(),
        }
    }

    pub(crate) async fn begin(&self, job: Job, unit: &str) -> Result<(), ServiceError> {
        self.reset_failed(unit).await?;
        self.queue(job, unit, JobMode::Replace).await.map(drop).map_err(bus_error(format!("{job} {unit}")))
    }

    pub(crate) async fn run_job(&self, job: Job, unit: &str, mode: JobMode) -> Result<(), ServiceError> {
        let run = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let manager = self.manager.inner();
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(manager.path().as_str()).interface(manager.interface()).member("JobRemoved").build()?;
            let mut removed = MessageStream::for_match_rule(rule, manager.connection(), None).await?;
            let (earlier, queued) = {
                let mut answered = removed.by_ref().take_until(self.queue(job, unit, mode));
                (answered.by_ref().collect::<Vec<_>>().await, answered.take_result())
            };
            let queued = queued.ok_or_else(disconnected)??;
            let result = |signal: zbus::Result<Message>| {
                let signal = JobRemoved::from_message(signal?).ok_or(zbus::Error::InvalidReply)?;
                let ended = signal.args()?;
                Ok::<_, zbus::Error>((ended.job == queued).then_some(ended.result))
            };
            stream::iter(earlier).chain(removed).filter_map(|signal| ready(result(signal).transpose())).next().await.unwrap_or_else(|| Err(disconnected()))
        };
        let result = run.await.map_err(bus_error(format!("{job} {unit}")))?;
        if result == "done" {
            return Ok(());
        }
        let properties = self.unit_properties(unit).await?;
        let process = properties.as_ref().map_or_default(|unit| process(unit.main_pid, unit.exec_main_code, unit.exec_main_status));
        Err(ServiceError::Job { operation: format!("{job} {unit}"), result, process, cause: properties.and_then(|properties| properties.result).unwrap_or_default() })
    }

    async fn changes(&self, unit: &str) -> Result<MessageStream, ServiceError> {
        let watching = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(self.unit_path(unit)).interface(PROPERTIES).member("PropertiesChanged").build()?;
            MessageStream::for_match_rule(rule, self.manager.inner().connection(), None).await
        };
        watching.await.map_err(bus_error(format!("watch {unit}")))
    }

    async fn wait(&self, unit: &str, is_over: impl Fn(Option<&UnitState>) -> bool + Send + Sync) -> Result<(), ServiceError> {
        let mut changes = self.changes(unit).await?;
        let mut state = self.properties(unit).await?.map(|answer| answer.body().deserialize::<UnitState>()).transpose().map_err(bus_error(format!("read {unit}")))?;
        while !is_over(state.as_ref()) {
            let change = changes.next().await.unwrap_or_else(|| Err(disconnected())).and_then(|signal| UnitState::read(&signal)).map_err(bus_error(format!("watch {unit}")))?;
            state = Some(state.unwrap_or_default().then(change));
        }
        Ok(())
    }

    async fn activation_unit(&self, name: &str) -> Result<String, ServiceError> {
        let [service, timer] = units(name);
        Ok(if self.unit_properties(&timer).await?.is_some() { timer } else { service })
    }

    pub(crate) async fn activate(&self, job: Job, unit: &str) -> Result<(), ServiceError> {
        self.reset_failed(unit).await?;
        self.run_job(job, unit, JobMode::Replace).await
    }

    pub(crate) async fn stop_unit(&self, unit: &str) -> Result<(), ServiceError> { ignore_absence(self.run_job(Job::Stop, unit, JobMode::Replace).await) }

    async fn stop_units(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let [service, timer] = units(name);
        let mut changes = self.changes(&service).await?;
        let former = self.read_status(name).await?;
        let stopping = async {
            self.stop_unit(&timer).await?;
            self.run_job(Job::Stop, &service, JobMode::Replace).await
        };
        let (earlier, stopped) = {
            let mut during = changes.by_ref().take_until(stopping.boxed());
            (during.by_ref().collect::<Vec<_>>().await, during.take_result())
        };
        let stopped = stopped.ok_or_else(disconnected).map_err(bus_error(format!("stop {service}")))?;
        match &former {
            Some(_) => ignore_absence(stopped),
            None => stopped,
        }?;
        let signals = earlier.into_iter().chain(iter::from_fn(|| changes.next().now_or_never().flatten()));
        let state = signals.map(|signal| UnitState::read(&signal?)).process_results(|states| states.reduce(UnitState::then));
        Ok(state.map_err(bus_error(format!("read the end of {service}")))?.unwrap_or_default().end(former.unwrap_or_default()))
    }

    pub(crate) async fn unload(&self, unit: &str) -> Result<(), ServiceError> {
        self.stop_unit(unit).await?;
        self.reset_failed(unit).await
    }

    pub(crate) async fn link(&self, unit: &str) -> Result<(), ServiceError> {
        let linking = self.manager.enable_unit_files(vec![unit.to_owned()], false, true).await;
        let linked = linking.and_then(|(has_install_section, _)| has_install_section.ok_or_else(|| zbus::Error::Failure("it has no [Install] section".to_owned())));
        linked.map_err(bus_error(format!("enable {unit}")))
    }

    pub(crate) async fn unlink(&self, units: Vec<String>) -> Result<(), ServiceError> {
        let operation = format!("disable {}", units.iter().format(", "));
        ignore_absence(self.manager.disable_unit_files(units, false).await.map(drop).map_err(bus_error(operation)))
    }

    pub(crate) async fn start_transient(&self, unit: &str, properties: impl IntoIterator<Item = (&'static str, Variant<'_>)>) -> Result<(), ServiceError> {
        let starting = async {
            let properties = properties.into_iter().map(|(name, value)| Ok((name.to_owned(), OwnedVariant::try_from(value)?))).collect::<zbus::Result<_>>()?;
            self.manager.start_transient_unit(unit.to_owned(), JobMode::Fail.to_string(), properties, Vec::new()).await.map(drop)
        };
        ignore(starting.await.map_err(bus_error(format!("start {unit}"))), &["org.freedesktop.systemd1.UnitExists"])
    }

    pub(crate) async fn execution(&self, unit: &str) -> Result<Option<Execution>, ServiceError> { Ok(self.unit_properties(unit).await?.map(Execution::from)) }

    pub(crate) async fn system_state(&self) -> Result<SystemState, ServiceError> {
        let state = self.manager.system_state().await.map_err(bus_error("read the state of the system"))?;
        Ok(state.parse().unwrap_or(SystemState::Unknown))
    }

    pub(crate) async fn reboot(&self) -> Result<(), ServiceError> {
        self.manager.start_unit("reboot.target".to_owned(), JobMode::ReplaceIrreversibly.to_string()).await.map(drop).map_err(bus_error("reboot"))
    }

    pub(crate) async fn reset_failed(&self, unit: &str) -> Result<(), ServiceError> {
        ignore_absence(self.manager.reset_failed_unit(unit.to_owned()).await.map_err(bus_error(format!("reset {unit}"))))
    }
}

#[async_trait]
impl Supervisor for Bus {
    async fn services(&self, prefix: &str) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let patterns = || units(&format!("{prefix}*")).into();
        let (loaded, files) = future::join(self.manager.list_units_by_patterns(Vec::new(), patterns()), self.manager.list_unit_files_by_patterns(Vec::new(), patterns())).await;
        let (loaded, files) = (loaded.map_err(bus_error("list its services"))?, files.map_err(bus_error("list its unit files"))?);
        let files = files.iter().filter_map(|(path, _)| Path::new(path).file_name()?.to_str());
        let names = loaded.iter().map(|(unit, ..)| unit.as_str()).chain(files).filter_map(|unit| Some(unit.rsplit_once('.')?.0)).collect::<BTreeSet<_>>();
        let reading = names.into_iter().map(async |name| self.read_status(name).await.map(|status| Some((name.to_owned(), status?))));
        future::join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> { Ok(self.read_status(name).await?.unwrap_or_default()) }

    async fn processes(&self, name: &str) -> Result<BTreeSet<u32>, ServiceError> {
        let [service, _] = units(name);
        let listed = self.manager.get_unit_processes(service.clone()).await.map_err(bus_error(format!("list the processes of {service}")))?;
        Ok(listed.into_iter().map(|(_, pid, _)| pid).collect())
    }

    async fn ended(&self, name: &str) {
        let [service, _] = units(name);
        while self.wait(&service, |state| state.is_some_and(UnitState::is_down)).await.is_err() {
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let [service, _] = units(name);
        self.wait(&service, |state| state.is_none_or(|state| state.is_down() || state.is_exited())).await?;
        self.status(name).await
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        let files = self.manager.default_limit_nofile().await.map_err(bus_error("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn unsupported(&self, Service { trigger, .. }: &Service) -> Result<Option<(Field, String)>, ServiceError> {
        const NOTIFY_RELOAD: u32 = 253;
        let Trigger::Continuous { reload: ServiceReload::Notify, .. } = trigger else { return Ok(None) };
        let version = self.manager.version().await.map_err(bus_error("tell its version"))?;
        let release = version.split(|character: char| !character.is_ascii_digit()).find_map(|digits| digits.parse::<u32>().ok());
        Ok(release.filter(|release| *release < NOTIFY_RELOAD).map(|release| (Field::NotifyReload, format!("notify under systemd {release}, before {NOTIFY_RELOAD}"))))
    }

    async fn reload_units(&self) -> Result<(), ServiceError> { self.manager.reload().await.map_err(bus_error("reload its units")) }

    async fn reload(&self, name: &str, reload: &ServiceReload, _: Duration) -> Result<(), ServiceError> {
        match reload {
            ServiceReload::Program(Reload::Signal(signal)) => self.control(name, Control::Signal(*signal)).await,
            ServiceReload::Program(Reload::Command(_)) | ServiceReload::Notify => {
                let [service, _] = units(name);
                self.run_job(Job::Reload, &service, JobMode::Replace).await
            }
        }
    }

    async fn start(&self, name: &str) -> Result<(), ServiceError> { self.activate(Job::Start, &self.activation_unit(name).await?).await }

    async fn restart(&self, name: &str) -> Result<(), ServiceError> { self.activate(Job::Restart, &self.activation_unit(name).await?).await }

    async fn stop(&self, name: &str) -> Result<ServiceStatus, ServiceError> { ignore_absence(self.stop_units(name).await) }

    async fn retire(&self, name: &str) -> Result<(), ServiceError> {
        self.stop(name).await?;
        let [service, timer] = units(name);
        let (scheduled, running) = future::join(self.reset_failed(&timer), self.reset_failed(&service)).await;
        scheduled.and(running)?;
        ignore_absence(self.manager.clean_unit(timer.clone(), vec!["state".to_owned()]).await.map_err(bus_error(format!("clean {timer}"))))
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let [service, _] = units(name);
        match action {
            Control::Start => self.activate(Job::Start, &service).await,
            Control::Restart => self.activate(Job::Restart, &service).await,
            Control::TryRestart => self.run_job(Job::TryRestart, &service, JobMode::Fail).await,
            Control::Resume => self.start(name).await,
            Control::Stop => self.stop_units(name).await.map(drop),
            Control::Signal(signal) => self.manager.kill_unit(service.clone(), "main".to_owned(), signal as i32).await.map_err(bus_error(format!("signal {service}"))),
            Control::Freeze => self.manager.freeze_unit(service.clone()).await.map_err(bus_error(format!("freeze {service}"))),
            Control::Thaw => self.manager.thaw_unit(service.clone()).await.map_err(bus_error(format!("thaw {service}"))),
            Control::Enable => {
                let unit = self.activation_unit(name).await?;
                let target = format!("{}.target", install_target(Path::new(&unit), self.scope));
                self.manager.add_dependency_unit_files(vec![unit.clone()], target, "Wants".to_owned(), false, true).await.map_err(bus_error(format!("enable {unit}")))?;
                self.reload_units().await
            }
            Control::Disable => {
                let unit = self.activation_unit(name).await?;
                self.manager.disable_unit_files(vec![unit.clone()], false).await.map_err(bus_error(format!("disable {unit}")))?;
                self.reload_units().await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn disconnected() -> zbus::Error { io::Error::from(ErrorKind::UnexpectedEof).into() }

fn units(name: &str) -> [String; 2] { ["service", "timer"].map(|kind| format!("{name}.{kind}")) }

fn bus_error(operation: impl Into<String>) -> impl FnOnce(zbus::Error) -> ServiceError { move |error| ServiceError::Bus { operation: operation.into(), error: Box::new(error) } }

fn ignore_absence<T: Default>(outcome: Result<T, ServiceError>) -> Result<T, ServiceError> { ignore(outcome, &["org.freedesktop.systemd1.NoSuchUnit", "org.freedesktop.systemd1.NothingToClean"]) }

fn ignore<T: Default>(outcome: Result<T, ServiceError>, names: &[&str]) -> Result<T, ServiceError> {
    match outcome {
        Err(ServiceError::Bus { error, .. }) if matches!(error.as_ref(), zbus::Error::MethodError(name, ..) if names.contains(&name.as_str())) => Ok(T::default()),
        outcome => outcome,
    }
}

pub(crate) fn wants_link(unit: &Path, scope: Scope) -> PathBuf { unit.with_file_name(format!("{}.target.wants", install_target(unit, scope))).join(unit.file_name().unwrap_or_default()) }

pub(crate) fn install_target(unit: &Path, scope: Scope) -> &'static str {
    match (FileKind::of(unit), scope) {
        (Some(FileKind::Timer), _) => "timers",
        (_, Scope::User) => "default",
        (_, Scope::System) => "multi-user",
    }
}

fn process(main_pid: Option<u32>, code: Option<i32>, status: Option<i32>) -> ProcessState {
    match main_pid.and_then(NonZero::new) {
        Some(pid) => ProcessState::Running { pid },
        None => code.zip(status).and_then(|(code, status)| exit_status(code, status)).map_or(ProcessState::NotLoaded, ProcessState::Ended),
    }
}

const fn exit_status(code: i32, status: i32) -> Option<ExitStatus> {
    match code {
        libc::CLD_EXITED => Some(ExitStatus::Exited(status.cast_unsigned())),
        libc::CLD_KILLED | libc::CLD_DUMPED => Some(ExitStatus::Signalled(status)),
        _ => None,
    }
}

fn ignore_closed<Written>(outcome: io::Result<Written>, written: Written) -> io::Result<Written> { outcome.or_else(|closed| is_closed(&closed).then_some(written).ok_or(closed)) }

fn timestamp(microseconds: u64) -> Option<Timestamp> { i64::try_from(microseconds).ok().and_then(|time| Timestamp::from_microsecond(time).ok()).filter(|time| *time > Timestamp::UNIX_EPOCH) }
