use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::PathBuf;

use async_trait::async_trait;
use futures::{StreamExt, future};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};
use zbus::connection::{AuthMechanism, Builder};
use zbus::message::{self, PrimaryHeader};
use zbus::proxy::CacheProperties;
use zbus::{DeserializeDict, MatchRule, Message, MessageStream, OwnedObjectPath, Type};
use zbus_systemd::systemd1::ManagerProxy;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{ExitStatus, Process};

use crate::errors::ServiceError;
use crate::manager::{Control, Supervisor};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "org.freedesktop.systemd1";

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
        let start = held.len();
        held.resize(length.max(start), 0);
        self.0.read_exact(held.split_at_mut(start).1).await.map(drop)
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
        const PRIVATE: u8 = b'p';
        const OFFLINE: ExitStatus = ExitStatus::Exited(3);
        const BRIDGE: &str = r#"
            case $1 in user) socket=/run/user/$(id -u)/systemd/private;; *) socket=/run/systemd/private;; esac
            test -S "$socket" || exit 3
            test -w "$socket" && printf p && exec systemd-stdio-bridge --bus-path="unix:path=$socket"
            printf b
            exec systemd-stdio-bridge --system"#;
        let mut bridge = machine.open(shell(BRIDGE, [scope.to_string()]), privilege).await?;
        let Ok(route) = bridge.read_u8().await else {
            let ended = bridge.output(tokio::io::empty()).await?;
            return if ended.status == OFFLINE { Ok(None) } else { Ok(machine.require_success(ended, || "systemd-stdio-bridge".to_owned()).map(|_| None)?) };
        };
        let connecting = async {
            let builder = Builder::socket(Bridge(bridge));
            let connection = if route == PRIVATE { builder.p2p() } else { builder }.build().await?;
            ManagerProxy::builder(&connection).cache_properties(CacheProperties::No).build().await
        };
        Ok(Some(Self { manager: connecting.await.map_err(failed("answer its message interface"))?, scope }))
    }

    async fn unit(&self, unit: &str) -> Result<Unit, ServiceError> {
        let read = async {
            let path = self.manager.load_unit(unit.to_owned()).await?;
            self.manager.inner().connection().call_method(Some(NAME), path.as_ref(), Some("org.freedesktop.DBus.Properties"), "GetAll", &("",)).await?.body().deserialize()
        };
        read.await.map_err(failed(format!("read {unit}")))
    }

    async fn job(&self, operation: &str, unit: &str, queueing: impl Future<Output = zbus::Result<OwnedObjectPath>> + Send) -> Result<(), ServiceError> {
        const PENDING: NonZero<usize> = NonZero::new(256).unwrap();
        let run = async {
            let manager = self.manager.inner();
            let rule = MatchRule::builder().msg_type(message::Type::Signal).interface(manager.interface()).member("JobRemoved").arg(2, unit).build()?;
            let mut ended = MessageStream::for_match_rule(rule, manager.connection(), Some(PENDING)).await?;
            let queued = queueing.await?;
            while let Some(signal) = ended.next().await {
                let (_, job, _, result) = signal?.body().deserialize::<(u32, OwnedObjectPath, String, String)>()?;
                if job == queued {
                    return Ok(result);
                }
            }
            Err(io::Error::from(ErrorKind::UnexpectedEof).into())
        };
        let result = run.await.map_err(failed(format!("{operation} {unit}")))?;
        if matches!(result.as_str(), "done" | "skipped") {
            return Ok(());
        }
        let status = self.unit(unit).await?;
        Err(ServiceError::Job { operation: format!("{operation} {unit}"), result, process: status.process(), cause: status.result.unwrap_or_default() })
    }

    async fn activated(&self, name: &str) -> Result<String, ServiceError> {
        let timer = format!("{name}.timer");
        Ok(if self.unit(&timer).await?.load_state == "not-found" { format!("{name}.service") } else { timer })
    }

    async fn halt(&self, unit: &str) -> Result<(), ServiceError> { self.job("stop", unit, self.manager.stop_unit(unit.to_owned(), "replace".to_owned())).await }

    async fn activate(&self, unit: String, restart: bool) -> Result<(), ServiceError> {
        self.reset(&unit, restart).await?;
        let (queued, mode) = (unit.clone(), "replace".to_owned());
        if restart { self.job("restart", &unit, self.manager.restart_unit(queued, mode)).await } else { self.job("start", &unit, self.manager.start_unit(queued, mode)).await }
    }

    async fn reset(&self, unit: &str, always: bool) -> Result<(), ServiceError> {
        if always || self.unit(unit).await?.active() == ActiveState::Failed {
            match self.manager.reset_failed_unit(unit.to_owned()).await {
                Err(absent) if is_unloaded(&absent) => (),
                reset => reset.map_err(failed(format!("reset {unit}")))?,
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Supervisor for Bus {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let listed = self.manager.list_units_by_patterns(Vec::new(), vec![format!("{prefix}*.service")]).await.map_err(failed("list its services"))?;
        let names = listed.into_iter().filter_map(|(unit, ..)| unit.strip_suffix(".service").map(str::to_owned)).chain(installed).collect::<BTreeSet<_>>();
        let read = names.into_iter().map(async |name| self.status(&name).await.map(|status| (name, status)));
        future::join_all(read).await.into_iter().collect()
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let (service, timer) = (format!("{name}.service"), format!("{name}.timer"));
        let (service, timer) = future::join(self.unit(&service), self.unit(&timer)).await;
        let (service, timer) = (service?, timer?);
        let (process, restarts) = (service.process(), service.restarts);
        Ok(ServiceStatus { process, restarts, ..ServiceStatus::from(if timer.load_state == "not-found" { service } else { timer }) })
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        let files = self.manager.default_limit_nofile().await.map_err(failed("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn reload(&self) -> Result<(), ServiceError> { self.manager.reload().await.map_err(failed("reload its units")) }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> { self.activate(self.activated(name).await?, restart).await }

    async fn stop(&self, name: &str, retired: bool) -> Result<(), ServiceError> {
        let (timer, service) = (format!("{name}.timer"), format!("{name}.service"));
        for unit in [&timer, &service] {
            match self.halt(unit).await {
                Err(ServiceError::Bus { source, .. }) if is_unloaded(&source) => (),
                stopped => stopped?,
            }
            if retired {
                self.reset(unit, false).await?;
            }
        }
        if retired {
            drop(self.manager.clean_unit(timer, vec!["state".to_owned()]).await);
        }
        Ok(())
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let unit = format!("{name}.service");
        match action {
            Control::Start | Control::Restart => self.activate(unit, action == Control::Restart).await,
            Control::Signal(signal) => self.manager.kill_unit(unit.clone(), "main".to_owned(), signal as i32).await.map_err(failed(format!("signal {unit}"))),
            Control::Stop => {
                for active in [self.activated(name).await?, unit].iter().dedup() {
                    self.halt(active).await?;
                }
                Ok(())
            }
            Control::Enable | Control::Disable => {
                let activated = self.activated(name).await?;
                let enrolled = failed(format!("change the enrollment of {activated} in {} scope", self.scope));
                match action {
                    Control::Enable => self.manager.enable_unit_files(vec![activated], false, true).await.map(drop),
                    _ => self.manager.disable_unit_files(vec![activated], false).await.map(drop),
                }
                .map_err(enrolled)?;
                self.reload().await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failed(operation: impl Into<String>) -> impl FnOnce(zbus::Error) -> ServiceError { move |source| ServiceError::Bus { operation: operation.into(), source: Box::new(source) } }

fn is_unloaded(failure: &zbus::Error) -> bool { matches!(failure, zbus::Error::MethodError(name, ..) if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit") }

fn instant(microseconds: u64) -> Option<Timestamp> { i64::try_from(microseconds).ok().and_then(|time| Timestamp::from_microsecond(time).ok()).filter(|time| *time > Timestamp::UNIX_EPOCH) }
