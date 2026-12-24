use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::PathBuf;

use async_trait::async_trait;
use futures::{StreamExt, future};
use jiff::{SignedDuration, Timestamp};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::{Connection, DeserializeDict, DynamicType, MatchRule, Message, MessageStream, OwnedObjectPath, Type};
use zirbana_machine::commands::Privilege;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{ExitStatus, Process};

use crate::errors::ServiceError;
use crate::manager::{Control, Supervisor};
use crate::schedule::ScheduleStatus;
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::{Scope, Signal};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "org.freedesktop.systemd1";

const MANAGER: &str = "org.freedesktop.systemd1.Manager";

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
        const SENDER: &[u8] = b"\x07\x01s\0\x18\0\0\0org.freedesktop.systemd1";
        const PRIMARY: usize = 16;
        self.fill(held, PRIMARY).await?;
        let (_, length) = PrimaryHeader::parse_with_len(held)?;
        self.fill(held, length).await?;
        let mut frame = held.drain(..length).collect::<Vec<_>>();
        let sender = frame.windows(SENDER.len()).position(|bytes| bytes == SENDER);
        if let Some(first) = sender.and_then(|start| frame.get_mut(start + SENDER.len() - NAME.len())) {
            *first = b':';
        }
        Message::from_parts(frame, descriptors)
    }

    async fn recvmsg(&mut self, buffer: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> { Ok((self.0.read(buffer).await?, Vec::new())) }

    fn auth_mechanism(&self) -> AuthMechanism { AuthMechanism::Anonymous }
}

impl Reader {
    async fn fill(&mut self, held: &mut Vec<u8>, length: usize) -> io::Result<()> {
        while let Some(missing) = length.checked_sub(held.len()).and_then(NonZero::new) {
            let read = (&mut self.0).take(u64::try_from(missing.get()).unwrap_or(u64::MAX)).read_buf(held).await?;
            (read > 0).ok_or(ErrorKind::UnexpectedEof)?;
        }
        Ok(())
    }
}

#[async_trait]
impl WriteHalf for Writer {
    async fn sendmsg(&mut self, buffer: &[u8], _: &[BorrowedFd<'_>]) -> io::Result<usize> { self.0.write(buffer).await }

    async fn flush(&mut self) -> io::Result<()> { self.0.flush().await }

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
    result: Option<String>,
    #[zbus(rename = "MainPID")]
    main_pid: Option<u32>,
    exec_main_code: Option<i32>,
    exec_main_status: Option<i32>,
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
            "enabled-runtime" | "disabled" | "static" | "indirect" => Some(false),
            _ => None,
        }
    }

    fn next(&self) -> Option<Timestamp> {
        let elapsing = |time: Option<u64>| time.filter(|&time| time > 0 && time < u64::MAX);
        let monotonic = elapsing(self.next_monotonic).and_then(|time| self.state_change_timestamp.checked_add(time.checked_sub(self.state_change_timestamp_monotonic)?));
        elapsing(self.next_realtime).into_iter().chain(monotonic).min().and_then(instant)
    }
}

impl From<Unit> for ServiceStatus {
    fn from(unit: Unit) -> Self {
        Self {
            process: unit.process(),
            active: Some(unit.active()),
            enabled: unit.enabled(),
            restarts: unit.restarts,
            needs_reload: unit.need_daemon_reload,
            masked: unit.load_state == "masked",
            fragment: Some(unit.fragment_path).filter(|path| !path.is_empty()).map(PathBuf::from),
            drop_ins: unit.drop_in_paths,
        }
    }
}

// --- [MANAGER]

pub(super) struct Bus {
    connection: Connection,
    scope: Scope,
}

impl Bus {
    pub(super) async fn connect(machine: &Machine, scope: Scope, privilege: Privilege) -> Result<Option<Self>, ServiceError> {
        const PRIVATE: u8 = b'p';
        const OFFLINE: ExitStatus = ExitStatus::Exited(3);
        const BRIDGE: &str = r#"
            case $1 in user) socket=/run/user/$(id -u)/systemd/private;; *) socket=/run/systemd/private;; esac
            test -S "$socket" || exit 3
            test -w "$socket" && printf p && exec systemd-stdio-bridge --bus-path="unix:path=$socket"
            printf b
            exec systemd-stdio-bridge --system"#;
        let mut bridge = machine.open(["sh", "-c", BRIDGE, "sh", &scope.to_string()], privilege).await?;
        let Ok(route) = bridge.read_u8().await else {
            let ended = bridge.output(tokio::io::empty()).await?;
            return if ended.status == OFFLINE { Ok(None) } else { Ok(machine.require_success(ended, || "systemd-stdio-bridge".to_owned()).map(|_| None)?) };
        };
        let builder = Builder::socket(Bridge(bridge));
        let connection = if route == PRIVATE { builder.p2p() } else { builder }.build().await.map_err(failed("answer its message interface"))?;
        Ok(Some(Self { connection, scope }))
    }

    async fn call(&self, member: &'static str, body: &(impl serde::Serialize + DynamicType + Sync)) -> zbus::Result<Message> {
        self.connection.call_method(Some(NAME), "/org/freedesktop/systemd1", Some(MANAGER), member, body).await
    }

    async fn unit(&self, unit: &str) -> Result<Unit, ServiceError> {
        let read = async {
            let path = self.call("LoadUnit", &(unit,)).await?.body().deserialize::<OwnedObjectPath>()?;
            self.connection.call_method(Some(NAME), path.as_ref(), Some("org.freedesktop.DBus.Properties"), "GetAll", &("",)).await?.body().deserialize()
        };
        read.await.map_err(failed(format!("read {unit}")))
    }

    async fn job(&self, member: &'static str, unit: &str) -> Result<(), ServiceError> {
        const PENDING: NonZero<usize> = NonZero::new(256).unwrap();
        let operation = || format!("run {member} on {unit}");
        let run = async {
            let ended = MatchRule::builder().msg_type(message::Type::Signal).interface(MANAGER).member("JobRemoved").arg(2, unit).build()?;
            let mut ended = MessageStream::for_match_rule(ended, &self.connection, Some(PENDING)).await?;
            let queued = self.call(member, &(unit, "replace")).await?.body().deserialize::<OwnedObjectPath>()?;
            while let Some(signal) = ended.next().await {
                let (_, job, _, result) = signal?.body().deserialize::<(u32, OwnedObjectPath, String, String)>()?;
                if job == queued {
                    return Ok(result);
                }
            }
            Err(io::Error::from(ErrorKind::UnexpectedEof).into())
        };
        match run.await {
            Ok(result) if matches!(result.as_str(), "done" | "skipped") => Ok(()),
            Ok(result) => {
                let status = self.unit(unit).await?;
                Err(ServiceError::Job { operation: operation(), result, cause: status.result.clone().unwrap_or_default(), process: status.process() })
            }
            Err(source) => Err(failed(operation())(source)),
        }
    }

    async fn reset(&self, unit: &str, always: bool) -> Result<(), ServiceError> {
        if always || self.unit(unit).await?.active() == ActiveState::Failed {
            loaded(self.call("ResetFailedUnit", &(unit,)).await).map_err(failed(format!("reset {unit}")))?;
        }
        Ok(())
    }
}

#[async_trait]
impl Supervisor for Bus {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        type Listed = (String, String, String, String, String, String, OwnedObjectPath, u32, String, OwnedObjectPath);
        let pattern = format!("{prefix}*.service");
        let listing = async { self.call("ListUnitsByPatterns", &(Vec::<&str>::new(), [pattern.as_str()].as_slice())).await?.body().deserialize::<Vec<Listed>>() };
        let listed = listing.await.map_err(failed("list its services"))?;
        let names = listed.into_iter().filter_map(|(unit, ..)| unit.strip_suffix(".service").map(str::to_owned)).chain(installed).collect::<BTreeSet<_>>();
        let read = names.into_iter().map(async |name| self.status(&name).await.map(|status| (name, status)));
        future::join_all(read).await.into_iter().collect()
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> { self.unit(&format!("{name}.service")).await.map(ServiceStatus::from) }

    async fn schedule(&self, name: &str) -> Result<ScheduleStatus, ServiceError> {
        let timer = format!("{name}.timer");
        let (scheduled, run) = future::join(self.unit(&timer), self.status(name)).await;
        let (scheduled, run) = (scheduled?, run?);
        Ok(ScheduleStatus {
            active: scheduled.active() == ActiveState::Active,
            enabled: Some(scheduled.enabled() == Some(true)),
            next: scheduled.next(),
            last: scheduled.last_trigger.filter(|&time| time > 0).and_then(instant),
            last_run: run.process,
        })
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        #[derive(DeserializeDict, Type)]
        #[zbus(signature = "a{sv}")]
        struct Defaults {
            #[zbus(rename = "DefaultLimitNOFILE")]
            files: u64,
        }
        let reading = async { self.connection.call_method(Some(NAME), "/org/freedesktop/systemd1", Some("org.freedesktop.DBus.Properties"), "GetAll", &(MANAGER,)).await?.body().deserialize() };
        let Defaults { files } = reading.await.map_err(failed("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn reload(&self) -> Result<(), ServiceError> { self.call("Reload", &()).await.map(drop).map_err(failed("reload its units")) }

    async fn start(&self, name: &str, timer: bool, restart: bool) -> Result<(), ServiceError> {
        let unit = unit_name(name, timer);
        self.reset(&unit, restart).await?;
        self.job(if restart { "RestartUnit" } else { "StartUnit" }, &unit).await
    }

    async fn stop(&self, name: &str, timer: bool, retired: bool) -> Result<(), ServiceError> {
        for unit in [timer.then(|| unit_name(name, true)), Some(unit_name(name, false))].into_iter().flatten() {
            match self.job("StopUnit", &unit).await {
                Err(ServiceError::Bus { source, .. }) if is_unloaded(&source) => (),
                stopped => stopped?,
            }
            if retired {
                if timer {
                    drop(self.call("CleanUnit", &(&unit, ["state"].as_slice())).await);
                }
                self.reset(&unit, false).await?;
            }
        }
        Ok(())
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let unit = unit_name(name, false);
        let changed = match action {
            Control::Start | Control::Restart => return self.start(name, false, action == Control::Restart).await,
            Control::Stop => return self.job("StopUnit", &unit).await,
            Control::Signal(signal) => return self.call("KillUnit", &(&unit, "main", number(signal))).await.map(drop).map_err(failed(format!("signal {unit}"))),
            Control::Enable => self.call("EnableUnitFiles", &([unit.as_str()].as_slice(), false, true)).await,
            Control::Disable => self.call("DisableUnitFiles", &([unit.as_str()].as_slice(), false)).await,
        };
        changed.map_err(failed(format!("change the enrollment of {unit} in {} scope", self.scope)))?;
        self.reload().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unit_name(name: &str, timer: bool) -> String { format!("{name}.{}", if timer { "timer" } else { "service" }) }

fn failed(operation: impl Into<String>) -> impl FnOnce(zbus::Error) -> ServiceError { move |source| ServiceError::Bus { operation: operation.into(), source: Box::new(source) } }

fn is_unloaded(failure: &zbus::Error) -> bool { matches!(failure, zbus::Error::MethodError(name, ..) if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit") }

fn loaded(reply: zbus::Result<Message>) -> zbus::Result<()> {
    match reply {
        Err(absent) if is_unloaded(&absent) => Ok(()),
        reply => reply.map(drop),
    }
}

fn instant(microseconds: u64) -> Option<Timestamp> { Timestamp::UNIX_EPOCH.checked_add(SignedDuration::try_from(Duration::from_micros(microseconds)).ok()?).ok() }

const fn number(signal: Signal) -> i32 {
    match signal {
        Signal::Hup => 1,
        Signal::Int => 2,
        Signal::Quit => 3,
        Signal::Kill => 9,
        Signal::Usr1 => 10,
        Signal::Usr2 => 12,
        Signal::Term => 15,
        Signal::Winch => 28,
    }
}
