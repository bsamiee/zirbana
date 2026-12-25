use core::future::ready;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, future, stream};
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::proxy::CacheProperties;
use zbus::{DeserializeDict, MatchRule, Message, MessageStream, OwnedObjectPath, Type, fdo};
use zbus_systemd::systemd1::{JobRemoved, ManagerProxy};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{ExitStatus, Process};

use crate::errors::ServiceError;
use crate::manager::{Control, Supervisor};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::Scope;
use crate::systemd::target;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TRANSPORT]

struct Bridge(Process<MachineError>);

#[derive(Debug)]
struct Reader(tokio::io::ReadHalf<Process<MachineError>>);

#[derive(Debug)]
struct Writer(tokio::io::WriteHalf<Process<MachineError>>);

impl Socket for Bridge {
    type ReadHalf = Reader;
    type WriteHalf = Writer;

    fn split(self) -> Split<Reader, Writer> {
        let (read, write) = tokio::io::split(self.0);
        Split::new(Reader(read), Writer(write))
    }
}

#[async_trait]
impl ReadHalf for Reader {
    async fn receive_message(&mut self, _: u64, held: &mut Vec<u8>, descriptors: &mut Vec<OwnedFd>) -> zbus::Result<Message> {
        const SENDER: &[u8] = c"org.freedesktop.systemd1".to_bytes_with_nul();
        const PRIMARY: usize = 16;
        self.fill(held, PRIMARY).await?;
        let (primary, length) = PrimaryHeader::parse_with_len(held)?;
        self.fill(held, length).await?;
        let mut frame = held.drain(..length).collect::<Vec<_>>();
        let (header, _) = frame.split_at_mut(length - primary.body_len() as usize);
        let sender = header.windows(SENDER.len()).position(|bytes| bytes == SENDER);
        if let Some(first) = sender.and_then(|start| header.get_mut(start)) {
            *first = b':';
        }
        Message::from_parts(frame, descriptors)
    }

    async fn recvmsg(&mut self, buffer: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> { Ok((self.0.read(buffer).await?, Vec::new())) }

    fn auth_mechanism(&self) -> AuthMechanism { AuthMechanism::Anonymous }
}

impl Reader {
    async fn fill(&mut self, held: &mut Vec<u8>, length: usize) -> io::Result<()> {
        let start = held.len();
        held.resize(length.max(start), 0);
        self.0.read_exact(held.split_at_mut(start).1).await.map(drop)
    }
}

#[async_trait]
impl WriteHalf for Writer {
    async fn sendmsg(&mut self, buffer: &[u8], _: &[BorrowedFd<'_>]) -> io::Result<usize> { unless_closed(self.0.write(buffer).await, buffer.len()) }

    async fn flush(&mut self) -> io::Result<()> { unless_closed(self.0.flush().await, ()) }

    async fn close(&mut self) -> io::Result<()> { self.0.shutdown().await }
}

// --- [UNITS]

#[derive(Debug, DeserializeDict, Type)]
#[zbus(signature = "a{sv}", rename_all = "PascalCase")]
struct Unit {
    load_state: String,
    active_state: String,
    #[zbus(rename = "UnitFileState")]
    enrollment: String,
    fragment_path: String,
    drop_in_paths: Vec<PathBuf>,
    need_daemon_reload: bool,
    state_change_timestamp: u64,
    state_change_timestamp_monotonic: u64,
    active_exit_timestamp_monotonic: u64,
    result: Option<String>,
    #[zbus(rename = "MainPID")]
    main_pid: Option<u32>,
    exec_main_code: Option<i32>,
    exec_main_status: Option<i32>,
    exec_main_exit_timestamp_monotonic: Option<u64>,
    #[zbus(rename = "NRestarts")]
    restarts: Option<u32>,
    #[zbus(rename = "NextElapseUSecRealtime")]
    next_realtime: Option<u64>,
    #[zbus(rename = "NextElapseUSecMonotonic")]
    next_monotonic: Option<u64>,
    #[zbus(rename = "LastTriggerUSec")]
    last_trigger: Option<u64>,
}

impl Unit {
    fn process(&self) -> ProcessState {
        const EXITED: i32 = 1;
        const KILLED: i32 = 2;
        const DUMPED: i32 = 3;
        match (self.main_pid.and_then(NonZero::new), self.exec_main_code, self.exec_main_status) {
            (Some(pid), ..) => ProcessState::Running { pid },
            (None, Some(EXITED), Some(code)) => ProcessState::Ended(ExitStatus::Exited(code.cast_unsigned())),
            (None, Some(KILLED | DUMPED), Some(signal)) => ProcessState::Ended(ExitStatus::Signalled(signal)),
            _ => ProcessState::NotLoaded,
        }
    }

    fn active(&self) -> ActiveState { self.active_state.parse().unwrap_or(ActiveState::Other) }

    fn enabled(&self) -> Option<bool> {
        match self.enrollment.as_str() {
            "enabled" => Some(true),
            "enabled-runtime" | "linked" | "linked-runtime" | "disabled" | "static" | "indirect" => Some(false),
            _ => None,
        }
    }

    fn finished(&self) -> bool {
        let ended = self.exec_main_exit_timestamp_monotonic.is_some_and(|ended| (1..=self.active_exit_timestamp_monotonic).contains(&ended));
        ended && self.active() == ActiveState::Inactive && self.result.as_deref() == Some("success")
    }

    fn next(&self) -> Option<Timestamp> {
        let monotonic = self.next_monotonic.and_then(|time| self.state_change_timestamp.checked_add(time.checked_sub(self.state_change_timestamp_monotonic)?));
        [self.next_realtime, monotonic].into_iter().flatten().filter_map(instant).min()
    }
}

impl From<Unit> for ServiceStatus {
    fn from(unit: Unit) -> Self {
        Self {
            process: unit.process(),
            active: Some(unit.active()),
            enabled: unit.enabled(),
            restarts: unit.restarts,
            finished: unit.finished(),
            needs_reload: unit.need_daemon_reload,
            masked: unit.load_state == "masked",
            next: unit.next(),
            last: unit.last_trigger.and_then(instant),
            fragment: Some(unit.fragment_path).filter(|path| !path.is_empty()).map(PathBuf::from),
            drop_ins: unit.drop_in_paths,
        }
    }
}

// --- [MANAGER]

pub(crate) struct Bus {
    manager: ManagerProxy<'static>,
    scope: Scope,
}

impl Bus {
    pub(crate) async fn connect(machine: &Machine, scope: Scope, privilege: Privilege) -> Result<Option<Self>, ServiceError> {
        const OFFLINE: u8 = b'o';
        const PRIVATE: u8 = b'p';
        const BRIDGE: &str = r#"
            case $1 in user) socket=/run/user/$(id -u)/systemd/private;; *) socket=/run/systemd/private;; esac
            test -S "$socket" || { printf o; exit; }
            if test -w "$socket"; then elevation=
            elif test -S /run/dbus/system_bus_socket; then printf b; exec systemd-stdio-bridge --system
            else elevation="sudo -n"; fi
            printf p
            exec $elevation systemd-stdio-bridge --bus-path="unix:path=$socket""#;
        let mut bridge = machine.open(shell(BRIDGE, [scope.to_string()]), privilege).await?.fail_on_exit_status();
        let route = bridge.read_u8().await?;
        let connecting = async {
            let builder = Builder::socket(Bridge(bridge));
            let connection = if route == PRIVATE { builder.p2p() } else { builder }.build().await?;
            ManagerProxy::builder(&connection).cache_properties(CacheProperties::No).build().await
        };
        match route {
            OFFLINE => Ok(None),
            _ => Ok(Some(Self { manager: connecting.await.map_err(failed("answer its message interface"))?, scope })),
        }
    }

    async fn unit(&self, unit: &str) -> Result<Option<Unit>, ServiceError> {
        let read = async {
            let manager = self.manager.inner();
            let path = self.manager.load_unit(unit.to_owned()).await?;
            manager.connection().call_method(Some(manager.destination()), path.as_str(), Some("org.freedesktop.DBus.Properties"), "GetAll", &("",)).await?.body().deserialize::<Unit>()
        };
        match read.await {
            Err(zbus::Error::FDO(refused)) if matches!(refused.as_ref(), fdo::Error::InvalidArgs(_)) => Ok(None),
            read => read.map(|held| Some(held).filter(|held| held.load_state != "not-found" || held.active() != ActiveState::Inactive)).map_err(failed(format!("read {unit}"))),
        }
    }

    async fn read(&self, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        let [service, timer] = units(name);
        let (service, timer) = future::join(self.unit(&service), self.unit(&timer)).await;
        Ok(match (service?.map(ServiceStatus::from), timer?.map(ServiceStatus::from)) {
            (Some(service), Some(timer)) => Some(ServiceStatus {
                process: service.process,
                restarts: service.restarts,
                needs_reload: service.needs_reload || timer.needs_reload,
                masked: service.masked || timer.masked,
                drop_ins: iter::chain(service.drop_ins, timer.drop_ins).collect(),
                ..timer
            }),
            (service, timer) => service.or(timer),
        })
    }

    async fn job(&self, operation: &str, unit: &str, queueing: impl Future<Output = zbus::Result<OwnedObjectPath>> + Send) -> Result<(), ServiceError> {
        let run = async {
            let ended = || zbus::Error::from(io::Error::from(ErrorKind::UnexpectedEof));
            let manager = self.manager.inner();
            let rule = MatchRule::builder().msg_type(message::Type::Signal).interface(manager.interface()).member("JobRemoved").build()?;
            let mut removed = MessageStream::for_match_rule(rule, manager.connection(), None).await?;
            let (earlier, queued) = {
                let mut answered = removed.by_ref().take_until(queueing.boxed());
                (answered.by_ref().collect::<Vec<_>>().await, answered.take_result())
            };
            let queued = queued.ok_or_else(ended)??;
            let result = |signal: zbus::Result<Message>| {
                let signal = JobRemoved::from_message(signal?).ok_or(zbus::Error::InvalidReply)?;
                let job = signal.args()?;
                Ok::<_, zbus::Error>((job.job == queued).then_some(job.result))
            };
            stream::iter(earlier).chain(removed).filter_map(|signal| ready(result(signal).transpose())).next().await.unwrap_or_else(|| Err(ended()))
        };
        let result = run.await.map_err(failed(format!("{operation} {unit}")))?;
        if matches!(result.as_str(), "done" | "skipped") {
            return Ok(());
        }
        let held = self.unit(unit).await?;
        let process = held.as_ref().map_or_default(Unit::process);
        Err(ServiceError::Job { operation: format!("{operation} {unit}"), result, process, cause: held.and_then(|held| held.result).unwrap_or_default() })
    }

    async fn activated(&self, name: &str) -> Result<String, ServiceError> {
        let [service, timer] = units(name);
        Ok(if self.unit(&timer).await?.is_some() { timer } else { service })
    }

    async fn activate(&self, unit: &str, restart: bool) -> Result<(), ServiceError> {
        self.reset(unit).await?;
        let (queued, mode) = (unit.to_owned(), "replace".to_owned());
        if restart { self.job("restart", unit, self.manager.restart_unit(queued, mode)).await } else { self.job("start", unit, self.manager.start_unit(queued, mode)).await }
    }

    async fn halt(&self, unit: &str) -> Result<(), ServiceError> { self.job("stop", unit, self.manager.stop_unit(unit.to_owned(), "replace".to_owned())).await }

    async fn reset(&self, unit: &str) -> Result<(), ServiceError> { unless_absent(self.manager.reset_failed_unit(unit.to_owned()).await.map_err(failed(format!("reset {unit}")))) }

    async fn enroll(&self, unit: &str) -> zbus::Result<()> {
        let files = vec![unit.to_owned()];
        match self.manager.enable_unit_files(files.clone(), false, true).await? {
            (true, _) => Ok(()),
            (false, _) => self.manager.add_dependency_unit_files(files, target(Path::new(unit), self.scope).to_owned(), "Wants".to_owned(), false, true).await.map(drop),
        }
    }
}

#[async_trait]
impl Supervisor for Bus {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let listed = self.manager.list_units_by_patterns(Vec::new(), units(&format!("{prefix}*")).into()).await.map_err(failed("list its services"))?;
        let names = listed.into_iter().filter_map(|(unit, ..)| Some(unit.rsplit_once('.')?.0.to_owned())).chain(installed).collect::<BTreeSet<_>>();
        let read = names.into_iter().map(async |name| self.read(&name).await.map(|status| status.map(|status| (name, status))));
        future::join_all(read).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> { Ok(self.read(name).await?.unwrap_or_default()) }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        let files = self.manager.default_limit_nofile().await.map_err(failed("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn reload(&self) -> Result<(), ServiceError> { self.manager.reload().await.map_err(failed("reload its units")) }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> { self.activate(&self.activated(name).await?, restart).await }

    async fn stop(&self, name: &str, retired: bool) -> Result<(), ServiceError> {
        let [service, timer] = units(name);
        for unit in [&timer, &service] {
            unless_absent(self.halt(unit).await)?;
            if retired {
                self.reset(unit).await?;
            }
        }
        if retired {
            unless_absent(self.manager.clean_unit(timer.clone(), vec!["state".to_owned()]).await.map_err(failed(format!("clean {timer}"))))?;
        }
        Ok(())
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let [service, timer] = units(name);
        match action {
            Control::Start | Control::Restart => self.activate(&service, action == Control::Restart).await,
            Control::Signal(signal) => self.manager.kill_unit(service.clone(), "main".to_owned(), signal as i32).await.map_err(failed(format!("signal {service}"))),
            Control::Stop => {
                unless_absent(self.halt(&timer).await)?;
                self.halt(&service).await
            }
            Control::Enable | Control::Disable => {
                let unit = self.activated(name).await?;
                let enrolled = if action == Control::Enable { self.enroll(&unit).await } else { self.manager.disable_unit_files(vec![unit.clone()], false).await.map(drop) };
                enrolled.map_err(failed(format!("change the enrollment of {unit} in {} scope", self.scope)))?;
                self.reload().await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn units(name: &str) -> [String; 2] { ["service", "timer"].map(|kind| format!("{name}.{kind}")) }

fn failed(operation: impl Into<String>) -> impl FnOnce(zbus::Error) -> ServiceError { move |error| ServiceError::Bus { operation: operation.into(), error: Box::new(error) } }

fn unless_absent(outcome: Result<(), ServiceError>) -> Result<(), ServiceError> {
    const ABSENT: [&str; 2] = ["org.freedesktop.systemd1.NoSuchUnit", "org.freedesktop.systemd1.NothingToClean"];
    match outcome {
        Err(ServiceError::Bus { error, .. }) if matches!(error.as_ref(), zbus::Error::MethodError(name, ..) if ABSENT.contains(&name.as_str())) => Ok(()),
        outcome => outcome,
    }
}

fn unless_closed<Written>(outcome: io::Result<Written>, written: Written) -> io::Result<Written> {
    match outcome {
        Err(closed) if matches!(closed.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted) => Ok(written),
        outcome => outcome,
    }
}

fn instant(microseconds: u64) -> Option<Timestamp> { i64::try_from(microseconds).ok().and_then(|time| Timestamp::from_microsecond(time).ok()).filter(|time| *time > Timestamp::UNIX_EPOCH) }
