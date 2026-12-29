use core::{future::ready, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::{FutureExt, StreamExt, future, stream};
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use tokio::time::sleep;
use zbus::connection::socket::{BoxedSplit, ReadHalf, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::proxy::{CacheProperties, Defaults};
use zbus::{DeserializeDict, MatchRule, Message, MessageStream, OwnedObjectPath, Type, fdo};
use zbus_systemd::bus_label_escape;
use zbus_systemd::systemd1::{JobRemoved, ManagerProxy};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{ExitStatus, Process, is_closed};

use crate::errors::ServiceError;
use crate::manager::{Control, Supervisor};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::{Reload, Scope, ServiceReload};
use crate::systemd::install_target;

// --- [VALUES] --------------------------------------------------------------------------

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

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
        if let Some(name) = ManagerProxy::DESTINATION
            && let Some(start) = header.windows(name.len() + 1).position(|field| field.strip_suffix(b"\0") == Some(name.as_bytes()))
            && let Some(first) = header.get_mut(start)
        {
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
    exec_main_code: Option<i32>,
    exec_main_status: Option<i32>,
    exec_main_exit_timestamp_monotonic: Option<u64>,
    exec_main_exit_timestamp: Option<u64>,
    #[zbus(rename = "NRestarts")]
    restarts: Option<u32>,
    #[zbus(rename = "NextElapseUSecRealtime")]
    next_elapse: Option<u64>,
    #[zbus(rename = "LastTriggerUSec")]
    last_trigger: Option<u64>,
}

impl UnitProperties {
    fn process(&self) -> ProcessState {
        match (self.main_pid.and_then(NonZero::new), self.exec_main_code, self.exec_main_status) {
            (Some(pid), ..) => ProcessState::Running { pid },
            (None, Some(libc::CLD_EXITED), Some(code)) => ProcessState::Ended(ExitStatus::Exited(code.cast_unsigned())),
            (None, Some(libc::CLD_KILLED | libc::CLD_DUMPED), Some(signal)) => ProcessState::Ended(ExitStatus::Signalled(signal)),
            _ => ProcessState::NotLoaded,
        }
    }

    fn active(&self) -> ActiveState { self.active_state.parse().unwrap_or(ActiveState::Other) }

    fn is_down(&self) -> bool { self.job.0 == 0 && matches!(self.active(), ActiveState::Failed | ActiveState::Inactive) }

    fn is_exited(&self) -> bool { self.job.0 == 0 && self.active() == ActiveState::Active && self.main_pid.and_then(NonZero::new).is_none() }

    fn is_finished(&self) -> bool {
        let is_stopped = |ended| (self.inactive_exit_timestamp_monotonic..ended).contains(&self.active_exit_timestamp_monotonic);
        let ended = self.exec_main_exit_timestamp_monotonic.is_some_and(|ended| ended > 0 && !is_stopped(ended));
        ended && self.active() == ActiveState::Inactive && self.result.as_deref() == Some("success")
    }
}

impl From<UnitProperties> for ServiceStatus {
    fn from(unit: UnitProperties) -> Self {
        Self {
            process: unit.process(),
            active: Some(unit.active()),
            since: timestamp(unit.inactive_exit_timestamp),
            exited_at: unit.exec_main_exit_timestamp.and_then(timestamp),
            enabled: match unit.unit_file_state.as_str() {
                "enabled" => Some(true),
                "enabled-runtime" | "linked" | "linked-runtime" | "disabled" | "static" | "indirect" => Some(false),
                _ => None,
            },
            restarts: unit.restarts,
            finished: unit.is_finished(),
            result: unit.result,
            needs_reload: unit.need_daemon_reload,
            masked: unit.load_state == "masked",
            next: unit.next_elapse.and_then(timestamp),
            last: unit.last_trigger.and_then(timestamp),
            fragment: Some(unit.fragment_path).filter(|path| !path.is_empty()).map(PathBuf::from),
            drop_ins: unit.drop_in_paths,
        }
    }
}

// --- [MANAGER]

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
enum Job {
    Start,
    Restart,
    Stop,
    Reload,
}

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
            let invocation = switch.chain(shell(BRIDGE, [scope.to_string()]));
            let mut bridge = machine.hold(invocation, privilege).await?.fail_on_exit_status();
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

    async fn unit_properties(&self, unit: &str) -> Result<Option<UnitProperties>, ServiceError> {
        let read = async {
            let manager = self.manager.inner();
            manager.connection().call_method(Some(manager.destination()), self.unit_path(unit), Some(PROPERTIES), "GetAll", &("",)).await?.body().deserialize::<UnitProperties>()
        };
        match read.await {
            Err(zbus::Error::FDO(error)) if matches!(error.as_ref(), fdo::Error::InvalidArgs(_)) => Ok(None),
            answer => answer.map(|unit| (unit.load_state != "not-found" || unit.active() != ActiveState::Inactive).then_some(unit)).map_err(bus_error(format!("read {unit}"))),
        }
    }

    async fn read_status(&self, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        let [service, timer] = units(name);
        let (service, timer) = future::join(self.unit_properties(&service), self.unit_properties(&timer)).await;
        Ok(match (service?.map(ServiceStatus::from), timer?.map(ServiceStatus::from)) {
            (Some(service), Some(timer)) => Some(ServiceStatus {
                process: service.process,
                exited_at: service.exited_at,
                restarts: service.restarts,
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

    async fn run_job(&self, job: Job, unit: &str) -> Result<(), ServiceError> {
        let run = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let manager = self.manager.inner();
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(manager.path().as_str()).interface(manager.interface()).member("JobRemoved").build()?;
            let mut removed = MessageStream::for_match_rule(rule, manager.connection(), None).await?;
            let (name, mode) = (unit.to_owned(), "replace".to_owned());
            let queueing = match job {
                Job::Start => self.manager.start_unit(name, mode).boxed(),
                Job::Restart => self.manager.restart_unit(name, mode).boxed(),
                Job::Stop => self.manager.stop_unit(name, mode).boxed(),
                Job::Reload => self.manager.reload_or_restart_unit(name, mode).boxed(),
            };
            let (earlier, queued) = {
                let mut answered = removed.by_ref().take_until(queueing);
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
        let process = properties.as_ref().map_or_default(UnitProperties::process);
        Err(ServiceError::Job { operation: format!("{job} {unit}"), result, process, cause: properties.and_then(|properties| properties.result).unwrap_or_default() })
    }

    async fn wait(&self, unit: &str, is_over: impl Fn(Option<&UnitProperties>) -> bool + Send + Sync) -> Result<(), ServiceError> {
        let watching = async {
            self.subscribed.get_or_try_init(|| self.manager.subscribe()).await?;
            let rule = MatchRule::builder().msg_type(message::Type::Signal).path(self.unit_path(unit)).interface(PROPERTIES).member("PropertiesChanged").build()?;
            MessageStream::for_match_rule(rule, self.manager.inner().connection(), None).await
        };
        let mut changes = watching.await.map_err(bus_error(format!("watch {unit}")))?;
        while !is_over(self.unit_properties(unit).await?.as_ref()) {
            changes.next().await.unwrap_or_else(|| Err(disconnected())).map_err(bus_error(format!("watch {unit}")))?;
        }
        Ok(())
    }

    async fn activation_unit(&self, name: &str) -> Result<String, ServiceError> {
        let [service, timer] = units(name);
        Ok(if self.unit_properties(&timer).await?.is_some() { timer } else { service })
    }

    async fn activate(&self, job: Job, unit: &str) -> Result<(), ServiceError> {
        self.reset_failed(unit).await?;
        self.run_job(job, unit).await
    }

    async fn stop_units(&self, name: &str) -> Result<(), ServiceError> {
        let [service, timer] = units(name);
        ignore_absence(self.run_job(Job::Stop, &timer).await)?;
        self.run_job(Job::Stop, &service).await
    }

    async fn reset_failed(&self, unit: &str) -> Result<(), ServiceError> { ignore_absence(self.manager.reset_failed_unit(unit.to_owned()).await.map_err(bus_error(format!("reset {unit}")))) }
}

#[async_trait]
impl Supervisor for Bus {
    async fn services(&self, prefix: &str, _: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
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
        while self.wait(&service, |unit| unit.is_some_and(UnitProperties::is_down)).await.is_err() {
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let [service, _] = units(name);
        self.wait(&service, |unit| unit.is_none_or(|unit| unit.is_down() || unit.is_exited())).await?;
        self.status(name).await
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        let files = self.manager.default_limit_nofile().await.map_err(bus_error("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn reload_units(&self) -> Result<(), ServiceError> { self.manager.reload().await.map_err(bus_error("reload its units")) }

    async fn reload(&self, name: &str, reload: &ServiceReload, _: Duration) -> Result<(), ServiceError> {
        match reload {
            ServiceReload::Program(Reload::Signal(signal)) => self.control(name, Control::Signal(*signal)).await,
            ServiceReload::Program(Reload::Command(_)) | ServiceReload::Notify => {
                let [service, _] = units(name);
                self.run_job(Job::Reload, &service).await
            }
        }
    }

    async fn start(&self, name: &str) -> Result<(), ServiceError> { self.activate(Job::Start, &self.activation_unit(name).await?).await }

    async fn restart(&self, name: &str) -> Result<(), ServiceError> { self.activate(Job::Restart, &self.activation_unit(name).await?).await }

    async fn stop(&self, name: &str) -> Result<(), ServiceError> { ignore_absence(self.stop_units(name).await) }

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
            Control::Resume => self.start(name).await,
            Control::Stop => self.stop_units(name).await,
            Control::Signal(signal) => self.manager.kill_unit(service.clone(), "main".to_owned(), signal as i32).await.map_err(bus_error(format!("signal {service}"))),
            Control::Freeze => self.manager.freeze_unit(service.clone()).await.map_err(bus_error(format!("freeze {service}"))),
            Control::Thaw => self.manager.thaw_unit(service.clone()).await.map_err(bus_error(format!("thaw {service}"))),
            Control::Enable => {
                let unit = self.activation_unit(name).await?;
                let target = install_target(Path::new(&unit), self.scope).to_owned();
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

fn ignore_absence(outcome: Result<(), ServiceError>) -> Result<(), ServiceError> {
    let is_absent = |name: &str| matches!(name, "org.freedesktop.systemd1.NoSuchUnit" | "org.freedesktop.systemd1.NothingToClean");
    match outcome {
        Err(ServiceError::Bus { error, .. }) if matches!(error.as_ref(), zbus::Error::MethodError(name, ..) if is_absent(name.as_str())) => Ok(()),
        outcome => outcome,
    }
}

fn ignore_closed<Written>(outcome: io::Result<Written>, written: Written) -> io::Result<Written> { outcome.or_else(|closed| is_closed(&closed).then_some(written).ok_or(closed)) }

fn timestamp(microseconds: u64) -> Option<Timestamp> { i64::try_from(microseconds).ok().and_then(|time| Timestamp::from_microsecond(time).ok()).filter(|time| *time > Timestamp::UNIX_EPOCH) }
