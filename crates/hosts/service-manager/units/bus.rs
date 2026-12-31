use core::{future::ready, iter, num::NonZero, time::Duration};
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::future::join_all;
use futures::{FutureExt, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use zbus::connection::socket::{BoxedSplit, ReadHalf, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::proxy::CacheProperties;
use zbus::wire::{LE, serialized::Context, to_bytes};
use zbus::{DeserializeDict, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Type, Variant, fdo};
use zbus_systemd::bus_label_escape;
use zbus_systemd::systemd1::{JobRemoved, ManagerProxy};
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError, Privilege, files::Content};
use zirbana_terminal::process::{ExitStatus, Process, is_closed};

use super::{DropIn, SYSTEM_UNITS, TransientService, USER_UNITS, Unit, UnitName, UnitType};
use crate::errors::ServiceError;
use crate::status::{ActiveState, ExecutedCommand, Execution, LoadState, ProcessState, ServiceStatus, SystemState, UnitResult};
use crate::supervision::{Manager, Scope};
use crate::supervisor::Supervisor;

// --- [VALUES] --------------------------------------------------------------------------

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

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
        if let Some(first) = header.windows(SENDER.len()).position(|field| field == SENDER).and_then(|start| header.iter_mut().skip(start).find(|byte| **byte == b'o')) {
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
pub(crate) struct UnitProperties {
    load_state: LoadState,
    active_state: ActiveState,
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
    fn new(properties: &HashMap<String, OwnedVariant>) -> zbus::Result<Self> { Ok(to_bytes(Context::new(LE, 0), properties)?.deserialize()?.0) }

    fn drop_ins(&self) -> impl Iterator<Item = &PathBuf> {
        let is_for_every_unit = |file: &Path| file.parent().and_then(Path::file_stem).is_some_and(|unit| Path::new(unit).extension().is_none());
        self.drop_in_paths.iter().filter(move |file| !is_for_every_unit(file))
    }

    fn overrides(&self, path: &Path) -> Vec<PathBuf> {
        let fragment = Some(PathBuf::from(&self.fragment_path)).filter(|fragment| !fragment.as_os_str().is_empty() && fragment != path);
        fragment.into_iter().chain(self.drop_ins().cloned()).collect()
    }

    fn process(&self) -> ProcessState {
        let ended = self.exec_main_code.zip(self.exec_main_status).and_then(|(code, status)| exit_status(code, status));
        self.main_pid.and_then(NonZero::new).map_or_else(|| ended.map_or(ProcessState::NotLoaded, ProcessState::Ended), |pid| ProcessState::Running { pid })
    }

    fn is_finished(&self) -> bool {
        let is_stopped = |ended| (self.inactive_exit_timestamp_monotonic..ended).contains(&self.active_exit_timestamp_monotonic);
        let ended = self.exec_main_exit_timestamp_monotonic.is_some_and(|ended| ended > 0 && !is_stopped(ended));
        ended && self.active_state == ActiveState::Inactive && self.result.as_deref() == Some("success")
    }

    pub(crate) const fn is_down(&self) -> bool { self.job.0 == 0 && matches!(self.active_state, ActiveState::Failed | ActiveState::Inactive) }

    pub(crate) fn is_exited(&self) -> bool { self.job.0 == 0 && self.active_state == ActiveState::Active && self.process().pid().is_none() }
}

impl From<UnitProperties> for Execution {
    fn from(unit: UnitProperties) -> Self {
        Self {
            is_running: unit.job.0 != 0 || matches!(unit.active_state, ActiveState::Activating | ActiveState::Reloading | ActiveState::Deactivating),
            result: unit.result.map_or(UnitResult::Success, UnitResult::from),
            commands: unit.exec_start.into_iter().flatten().map(|command| ExecutedCommand { command: command.arguments, exit: exit_status(command.code, command.status) }).collect(),
        }
    }
}

impl From<UnitProperties> for ServiceStatus {
    fn from(unit: UnitProperties) -> Self {
        let drop_ins = unit.drop_ins().cloned().collect();
        Self {
            process: unit.process(),
            active: Some(unit.active_state),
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
            masked: unit.load_state == LoadState::Masked,
            next: unit.next_elapse.and_then(timestamp),
            last: unit.last_trigger.and_then(timestamp),
            fragment: Some(unit.fragment_path).filter(|path| !path.is_empty()).map(PathBuf::from),
            drop_ins,
        }
    }
}

// --- [JOBS]

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub(crate) enum Job {
    Start,
    Restart,
    TryRestart,
    Stop,
    ReloadOrTryRestart,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub(crate) enum JobMode {
    Fail,
    IgnoreDependencies,
    Replace,
    ReplaceIrreversibly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Shutdown {
    PowerOff,
    Reboot,
}

// --- [HOST]

#[derive(Debug)]
pub struct Units {
    machine: Machine,
    pub(crate) scope: Scope,
    folder: PathBuf,
    pub(crate) manager: ManagerProxy<'static>,
    subscribed: OnceCell<()>,
}

impl Units {
    pub async fn connect(machine: &Machine, scope: Scope) -> Result<Self, ServiceError> {
        let folder = match scope {
            Scope::User => machine.home().await?.join(USER_UNITS),
            Scope::System => PathBuf::from(SYSTEM_UNITS),
        };
        Self::open(machine, scope, scope.into(), &folder, None).await?.ok_or(ServiceError::Offline { manager: Manager::Systemd, scope, folder })
    }

    pub(crate) async fn open(machine: &Machine, scope: Scope, privilege: Privilege, folder: &Path, login: Option<&str>) -> Result<Option<Self>, ServiceError> {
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
            let mut bridge = machine.with_privilege(privilege).hold(invocation).await?;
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
        Ok(searched.iter().any(|read| Path::new(read) == folder).then(|| Self { machine: machine.with_privilege(privilege), scope, folder: folder.to_owned(), manager, subscribed }))
    }

    pub fn path(&self, unit: &UnitName) -> PathBuf { self.folder.join(unit.to_string()) }

    // --- [FILES]

    pub async fn are_installed(&self, units: &[Unit]) -> Result<bool, ServiceError> { Ok(self.machine.are_placed(&self.placements(units)?).await? && self.load_failure(units).await?.is_none()) }

    pub async fn install(&self, units: &[Unit]) -> Result<(), ServiceError> {
        let changed = self.machine.place(self.placements(units)?).await?;
        if changed.is_empty() && self.load_failure(units).await?.is_none() {
            return Ok(());
        }
        self.reload_units().await?;
        self.load_failure(units).await?.map_or(Ok(()), Err)
    }

    pub async fn are_overridden(&self, name: &str, drop_ins: &[DropIn]) -> Result<bool, ServiceError> {
        Ok(self.machine.are_placed(&self.overrides(name, drop_ins)?).await? && !self.are_outdated(drop_ins).await?)
    }

    pub async fn override_units(&self, name: &str, drop_ins: &[DropIn]) -> Result<(), ServiceError> {
        let changed = self.machine.place(self.overrides(name, drop_ins)?).await?;
        if changed.is_empty() && !self.are_outdated(drop_ins).await? {
            return Ok(());
        }
        self.reload_units().await
    }

    pub async fn enable(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        self.each(units, async |unit| self.link(&unit).await).await?;
        self.reload_units().await
    }

    pub async fn disable(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        self.unlink(units.into_iter().map(|unit| unit.into().to_string()).collect()).await?;
        self.reload_units().await
    }

    pub async fn remove(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        let names = units.into_iter().map(Into::into).collect::<Vec<UnitName>>();
        self.each(&names, async |unit| self.unload(&unit).await).await?;
        self.unlink(names.iter().map(UnitName::to_string).collect()).await?;
        self.machine.place(names.iter().map(|name| (self.path(name), Content::Absent))).await?;
        self.reload_units().await
    }

    async fn link(&self, unit: &UnitName) -> Result<(), ServiceError> {
        let linking = self.manager.enable_unit_files(vec![unit.to_string()], false, true).await;
        let linked = linking.and_then(|(has_install_section, _)| has_install_section.ok_or_else(|| zbus::Error::Failure("it has no [Install] section".to_owned())));
        linked.map_err(bus_error(format!("enable {unit}")))
    }

    async fn unlink(&self, units: Vec<String>) -> Result<(), ServiceError> {
        let operation = format!("disable {}", units.iter().format(", "));
        ignore_absence(self.manager.disable_unit_files(units, false).await.map(drop).map_err(bus_error(operation)))
    }

    fn overrides(&self, name: &str, drop_ins: &[DropIn]) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        drop_ins.iter().map(|drop_in| Ok((self.folder.join(format!("{}.d/{name}.conf", drop_in.unit)), drop_in.content()?))).collect()
    }

    async fn are_outdated(&self, drop_ins: &[DropIn]) -> Result<bool, ServiceError> {
        let statuses = join_all(drop_ins.iter().map(async |drop_in| self.status(&drop_in.unit).await)).await;
        statuses.into_iter().process_results(|mut statuses| statuses.any(|status| status.needs_reload))
    }

    fn placements(&self, units: &[Unit]) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        let placed = units.iter().map(|unit| {
            let (name, contents) = (unit.name(), unit.contents()?);
            let path = self.path(&name);
            let link = |target: &UnitName| (self.folder.join(format!("{target}.wants")).join(name.to_string()), Content::Link(path.clone()));
            Ok(unit.wanted_by.iter().map(link).chain([(path.clone(), Content::file(contents, 0o644))]).collect::<Vec<_>>())
        });
        placed.flatten_ok().collect()
    }

    async fn load_failure(&self, units: &[Unit]) -> Result<Option<ServiceError>, ServiceError> {
        let checking = units.iter().map(Unit::name).map(async |name| {
            let (state, overrides, is_outdated) =
                self.unit_properties(&name).await?.map_or((LoadState::NotFound, Vec::new(), false), |unit| (unit.load_state, unit.overrides(&self.path(&name)), unit.need_daemon_reload));
            let is_loaded = state == LoadState::Loaded && overrides.is_empty() && !is_outdated;
            Ok::<_, ServiceError>((!is_loaded).then(|| ServiceError::NotLoaded { unit: name.to_string(), state, overrides }))
        });
        let outcomes = join_all(checking).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(outcomes.into_iter().flatten().next())
    }

    // --- [ACTIVATION]

    pub async fn status(&self, unit: &UnitName) -> Result<ServiceStatus, ServiceError> { Ok(self.unit_status(unit).await?.unwrap_or_default()) }

    pub async fn start(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.activate(Job::Start, &unit).await).await }

    pub async fn restart(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.activate(Job::Restart, &unit).await).await }

    pub async fn begin_restart(&self, unit: &UnitName) -> Result<(), ServiceError> {
        self.reset_failed(unit).await?;
        self.queue(Job::Restart, unit, JobMode::Replace).await.map(drop).map_err(bus_error(format!("restart {unit}")))
    }

    pub async fn restart_alone(&self, unit: &UnitName) -> Result<(), ServiceError> { self.run_job(Job::Restart, unit, JobMode::IgnoreDependencies).await }

    pub async fn stop(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.stop_unit(&unit).await).await }

    async fn each<Work: Future<Output = Result<(), ServiceError>>>(&self, units: impl IntoIterator<Item: Into<UnitName>>, work: impl Fn(UnitName) -> Work) -> Result<(), ServiceError> {
        join_all(units.into_iter().map(|unit| work(unit.into()))).await.into_iter().collect()
    }

    // --- [TRANSIENT_SERVICES]

    pub async fn run(&self, TransientService { name, exec_start, exec_start_post, exec_stop_post, timeout_start, environment, after }: &TransientService) -> Result<(), ServiceError> {
        let (unit, timeout) = (UnitName::new(name, UnitType::Service), timeout_start.map_or(u64::MAX, |timeout| u64::try_from(timeout.as_micros()).unwrap_or(u64::MAX)));
        let commands = |commands: Vec<&NEVec<String>>| {
            let command = |words: &NEVec<String>| (words.first().clone(), words.iter().cloned().collect::<Vec<_>>(), false);
            Variant::from(commands.into_iter().map(command).collect::<Vec<_>>())
        };
        let properties = [
            ("Description", Variant::from(name.as_str())),
            ("After", Variant::from(after.iter().map(UnitName::to_string).collect::<Vec<_>>())),
            ("Type", Variant::from("oneshot")),
            ("RemainAfterExit", Variant::from(true)),
            ("Environment", Variant::from(environment.iter().map(|(variable, value)| format!("{variable}={value}")).collect::<Vec<_>>())),
            ("TimeoutStartUSec", Variant::from(timeout)),
            ("ExecStart", commands(exec_start.iter().collect())),
            ("ExecStartPost", commands(exec_start_post.iter().collect())),
            ("ExecStopPost", commands(exec_stop_post.iter().collect())),
        ];
        let starting = async {
            let properties = properties.into_iter().map(|(name, value)| Ok((name.to_owned(), OwnedVariant::try_from(value)?))).collect::<zbus::Result<_>>()?;
            self.manager.start_transient_unit(unit.to_string(), JobMode::Fail.to_string(), properties, Vec::new()).await.map(drop)
        };
        ignore(starting.await.map_err(bus_error(format!("start {unit}"))), &["org.freedesktop.systemd1.UnitExists"])
    }

    pub async fn execution(&self, unit: &UnitName) -> Result<Option<Execution>, ServiceError> { Ok(self.unit_properties(unit).await?.map(Execution::from)) }

    pub async fn unload(&self, unit: &UnitName) -> Result<(), ServiceError> {
        self.stop_unit(unit).await?;
        self.reset_failed(unit).await
    }

    // --- [SYSTEM]

    pub async fn system_state(&self) -> Result<SystemState, ServiceError> {
        let state = self.manager.system_state().await.map_err(bus_error("read the state of the system"))?;
        Ok(state.parse().unwrap_or(SystemState::Unknown))
    }

    pub async fn shut_down(&self, shutdown: Shutdown) -> Result<(), ServiceError> {
        let target = UnitName::new(&shutdown.to_string(), UnitType::Target);
        self.queue(Job::Start, &target, JobMode::ReplaceIrreversibly).await.map(drop).map_err(bus_error(format!("start {target}")))
    }

    // --- [PROPERTIES]

    fn unit_path(&self, unit: &UnitName) -> String { format!("{}/unit/{}", self.manager.inner().path(), bus_label_escape(&unit.to_string())) }

    async fn properties(&self, unit: &UnitName) -> Result<Option<Message>, ServiceError> {
        let manager = self.manager.inner();
        match manager.connection().call_method(Some(manager.destination()), self.unit_path(unit), Some(PROPERTIES), "GetAll", &("",)).await {
            Err(zbus::Error::FDO(error)) if matches!(error.as_ref(), fdo::Error::InvalidArgs(_)) => Ok(None),
            answer => answer.map(Some).map_err(bus_error(format!("read {unit}"))),
        }
    }

    async fn unit_properties(&self, unit: &UnitName) -> Result<Option<UnitProperties>, ServiceError> {
        let properties = self.properties(unit).await?.map(|answer| answer.body().deserialize::<UnitProperties>()).transpose().map_err(bus_error(format!("read {unit}")))?;
        Ok(properties.filter(|properties| properties.load_state != LoadState::NotFound || properties.active_state != ActiveState::Inactive))
    }

    pub(crate) async fn unit_status(&self, unit: &UnitName) -> Result<Option<ServiceStatus>, ServiceError> { Ok(self.unit_properties(unit).await?.map(ServiceStatus::from)) }

    async fn changes(&self, unit: &UnitName) -> Result<MessageStream, ServiceError> {
        let watching = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(self.unit_path(unit)).interface(PROPERTIES).member("PropertiesChanged").build()?;
            MessageStream::for_match_rule(rule, self.manager.inner().connection(), None).await
        };
        watching.await.map_err(bus_error(format!("watch {unit}")))
    }

    pub(crate) async fn wait(&self, unit: &UnitName, is_over: impl Fn(&UnitProperties) -> bool + Send + Sync) -> Result<(), ServiceError> {
        let mut changes = self.changes(unit).await?;
        while self.unit_properties(unit).await?.is_some_and(|properties| !is_over(&properties)) {
            changes.next().await.unwrap_or_else(|| Err(disconnected())).map_err(bus_error(format!("watch {unit}")))?;
        }
        Ok(())
    }

    // --- [UNIT_JOBS]

    async fn queue(&self, job: Job, unit: &UnitName, mode: JobMode) -> zbus::Result<u32> {
        let (id, ..) = self.manager.enqueue_unit_job(unit.to_string(), job.to_string(), mode.to_string()).await?;
        Ok(id)
    }

    pub(crate) async fn run_job(&self, job: Job, unit: &UnitName, mode: JobMode) -> Result<(), ServiceError> {
        let run = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let manager = self.manager.inner();
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(manager.path().as_str()).interface(manager.interface()).member("JobRemoved").build()?;
            let mut removed = MessageStream::for_match_rule(rule, manager.connection(), None).await?;
            let (earlier, queued) = {
                let mut answered = removed.by_ref().take_until(self.queue(job, unit, mode).boxed());
                (answered.by_ref().collect::<Vec<_>>().await, answered.take_result())
            };
            let queued = queued.ok_or_else(disconnected)??;
            let result = |signal: zbus::Result<Message>| {
                let signal = JobRemoved::from_message(signal?).ok_or(zbus::Error::InvalidReply)?;
                let ended = signal.args()?;
                Ok::<_, zbus::Error>((ended.id == queued).then_some(ended.result))
            };
            stream::iter(earlier).chain(removed).filter_map(|signal| ready(result(signal).transpose())).next().await.unwrap_or_else(|| Err(disconnected()))
        };
        let result = run.await.map_err(bus_error(format!("{job} {unit}")))?;
        if result == "done" {
            return Ok(());
        }
        let properties = self.unit_properties(unit).await?;
        let process = properties.as_ref().map_or_default(UnitProperties::process);
        Err(ServiceError::Job { operation: format!("{job} {unit}"), result, process, cause: properties.and_then(|properties| properties.result).unwrap_or_default() })
    }

    pub(crate) async fn activate(&self, job: Job, unit: &UnitName) -> Result<(), ServiceError> {
        self.reset_failed(unit).await?;
        self.run_job(job, unit, JobMode::Replace).await
    }

    pub(crate) async fn stop_unit(&self, unit: &UnitName) -> Result<(), ServiceError> { ignore_absence(self.run_job(Job::Stop, unit, JobMode::Replace).await) }

    pub(crate) async fn end_unit(&self, unit: &UnitName, trigger: &UnitName) -> Result<ServiceStatus, ServiceError> {
        let mut changes = self.changes(unit).await?;
        let former = self.properties(unit).await?;
        let stopping = async {
            self.stop_unit(trigger).await?;
            self.stop_unit(unit).await
        };
        let (during, stopped) = {
            let mut during = changes.by_ref().take_until(stopping.boxed());
            (during.by_ref().collect::<Vec<_>>().await, during.take_result())
        };
        stopped.ok_or_else(disconnected).map_err(bus_error(format!("stop {unit}")))??;

        let Some(former) = former else { return Ok(ServiceStatus::default()) };
        let ended = former.body().deserialize::<HashMap<String, OwnedVariant>>().and_then(|former| {
            let mut signals = during.into_iter().chain(iter::from_fn(|| changes.next().now_or_never().flatten()));
            UnitProperties::new(&signals.try_fold(former, |properties, signal| Ok::<_, zbus::Error>(properties.into_iter().chain(changed(&signal?)?).collect()))?)
        });
        Ok(ServiceStatus { memory_bytes: None, ..ended.map_err(bus_error(format!("read the end of {unit}")))?.into() })
    }

    pub(crate) async fn reset_failed(&self, unit: &UnitName) -> Result<(), ServiceError> {
        ignore_absence(self.manager.reset_failed_unit(unit.to_string()).await.map_err(bus_error(format!("reset {unit}"))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changed(signal: &Message) -> zbus::Result<HashMap<String, OwnedVariant>> {
    let (_, properties, _) = signal.body().deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()?;
    Ok(properties)
}

fn disconnected() -> zbus::Error { io::Error::from(ErrorKind::UnexpectedEof).into() }

pub(crate) fn bus_error(operation: impl Into<String>) -> impl FnOnce(zbus::Error) -> ServiceError { move |error| ServiceError::Bus { operation: operation.into(), error: Box::new(error) } }

pub(crate) fn ignore_absence<T: Default>(outcome: Result<T, ServiceError>) -> Result<T, ServiceError> {
    ignore(outcome, &["org.freedesktop.systemd1.NoSuchUnit", "org.freedesktop.systemd1.NothingToClean"])
}

fn ignore<T: Default>(outcome: Result<T, ServiceError>, names: &[&str]) -> Result<T, ServiceError> {
    match outcome {
        Err(ServiceError::Bus { error, .. }) if matches!(error.as_ref(), zbus::Error::MethodError(name, ..) if names.contains(&name.as_str())) => Ok(T::default()),
        outcome => outcome,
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
