use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use serde::Deserialize;
use tokio::time;
use validated::Validated;
use zirbana_machine::commands::CommandOutput;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::service::{Scope, ServiceId};
use crate::status::{ProcessState, ServiceStatus};

// --- [VALUES] --------------------------------------------------------------------------

const ABSENT: [u32; 3] = [3, 112, 113];

const GRACE: Duration = Duration::from_secs(10);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CALLS]

pub(super) async fn run(manager: &ServiceManager, scope: Scope, arguments: &[&str]) -> Result<CommandOutput, ServiceError> {
    Ok(manager.machine.run(core::iter::once(&"launchctl").chain(arguments), &[], scope.into()).await?)
}

pub(super) async fn require(manager: &ServiceManager, scope: Scope, arguments: &[&str]) -> Result<CommandOutput, ServiceError> { success(manager, arguments, run(manager, scope, arguments).await?) }

pub(super) fn success(manager: &ServiceManager, arguments: &[&str], output: CommandOutput) -> Result<CommandOutput, ServiceError> {
    Ok(manager.machine.require_success(output, || format!("launchctl {}", arguments.join(" ")))?)
}

pub(super) async fn target(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> Result<String, ServiceError> { Ok(format!("{}/{name}", domain(manager, *scope).await?.0)) }

pub(super) async fn domain(manager: &ServiceManager, scope: Scope) -> Result<(String, Option<String>), ServiceError> {
    match scope {
        Scope::System => Ok(("system".to_owned(), None)),
        Scope::User => {
            let uid = String::from_utf8_lossy_owned(manager.machine.exec(["id", "-u"], &[], Scope::User.into()).await?);
            let gui = format!("gui/{}", uid.trim_ascii());
            let answered = run(manager, Scope::User, &["print", &gui]).await?;
            match answered.status {
                112 | 113 => Ok((format!("user/{}", uid.trim_ascii()), None)),
                _ => success(manager, &["print", &gui], answered).map(|output| (gui, Some(String::from_utf8_lossy_owned(output.stdout)))),
            }
        }
    }
}

pub(super) async fn bootstrap(manager: &ServiceManager, scope: Scope, domain: &str, list: &Path) -> Result<(), ServiceError> {
    let command = ["launchctl", "bootstrap", domain].map(OsStr::new).into_iter().chain([list.as_os_str()]);
    Ok(manager.machine.exec(command, &[], scope.into()).await.map(drop)?)
}

pub(super) async fn bootout(manager: &ServiceManager, scope: Scope, target: &str) -> Result<(), ServiceError> {
    let inspected = time::timeout(GRACE, run(manager, Scope::User, &["print", target])).await;
    let grace = inspected.ok().and_then(Result::ok).and_then(|answer| {
        String::from_utf8_lossy(&answer.stdout).lines().find_map(|line| {
            let seconds = line.strip_prefix('\t')?.strip_prefix("exit timeout = ")?.parse::<NonZero<u64>>().ok()?;
            Some(Duration::from_secs(seconds.get()))
        })
    });
    let within = grace.unwrap_or(GRACE).saturating_add(GRACE);
    let leaving = async {
        let waiting = ["bootout", "--wait", target];
        let plain = ["bootout", target];
        let (arguments, answer, waited) = match run(manager, scope, &waiting).await? {
            answer if answer.status == 64 => (plain.as_slice(), run(manager, scope, &plain).await?, false),
            answer => (waiting.as_slice(), answer, true),
        };
        match (answer.status, waited) {
            (0, true) => Ok(()),
            (status, _) if ABSENT.contains(&status) => Ok(()),
            (0, false) | (36, _) => {
                for delay in ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(within / 20).without_max_times().build() {
                    let printed = run(manager, scope, &["print", target]).await?;
                    match printed.status {
                        0 => time::sleep(delay).await,
                        status if ABSENT.contains(&status) => break,
                        _ => return success(manager, &["print", target], printed).map(drop),
                    }
                }
                Ok(())
            }
            _ => success(manager, arguments, answer).map(drop),
        }
    };
    time::timeout(within, leaving).await.map_err(|_| ServiceError::Stalled { action: format!("launchctl bootout {target}"), within })?
}

pub(super) async fn resume(manager: &ServiceManager, scope: Scope, list: &Path) -> Result<(), ServiceError> {
    match manager.machine.read(list, scope.into()).await? {
        Some(_) => bootstrap(manager, scope, &domain(manager, scope).await?.0, list).await,
        None => Ok(()),
    }
}

// --- [STATUS]

pub(super) async fn services(manager: &ServiceManager, prefix: &str, bound: NonZero<usize>) -> Result<BTreeMap<ServiceId, ServiceStatus>, NEVec<ServiceError>> {
    let listed = async |scope: Scope| {
        let printed = match domain(manager, scope).await? {
            (_, Some(output)) => output,
            (name, None) => String::from_utf8_lossy_owned(require(manager, Scope::User, &["print", &name]).await?.stdout),
        };
        Ok::<_, ServiceError>(labels(&printed, prefix).into_iter().map(|label| (disabled(&printed, &label), ServiceId::new(label, scope))).collect::<Vec<_>>())
    };
    let (user, system) = future::join(listed(Scope::User), listed(Scope::System)).await;
    let services = Validated::from(user).map2(Validated::from(system), core::iter::chain).ok()?;
    let read = stream::iter(services).map(async |(off, id)| status(manager, id.scope, &id.name).await.map(|answer| (id, ServiceStatus { enabled: off.then_some(false), ..answer })));
    read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()
}

pub(super) async fn status(manager: &ServiceManager, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError> {
    let answer = run(manager, scope, &["list", name]).await?;
    decode(name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

// --- [DECODING]

fn decode(name: &str, exit: u32, output: &str) -> Result<ServiceStatus, ServiceError> {
    #[derive(Deserialize)]
    struct Job {
        #[serde(rename = "PID")]
        pid: Option<NonZero<u32>>,
        #[serde(rename = "LastExitStatus")]
        wait: Option<u16>,
    }
    let output = output.trim_ascii_end();
    let process = match exit {
        112 | 113 => Some(ProcessState::NotLoaded),
        0 => plist::from_reader_ascii(output.strip_suffix(';').unwrap_or(output).as_bytes()).ok().and_then(|Job { pid, wait }| match (pid, wait) {
            (Some(pid), _) => Some(ProcessState::Running { pid }),
            (None, Some(wait)) => {
                let exited = ExitStatus::from_raw(i32::from(wait));
                match (exited.code(), exited.signal()) {
                    (Some(code), None) => u8::try_from(code).ok().map(|code| ProcessState::Exited { code }),
                    (None, Some(signal)) => u8::try_from(signal).ok().and_then(NonZero::new).map(|signal| ProcessState::Signalled { signal }),
                    _ => None,
                }
            }
            (None, None) => None,
        }),
        _ => None,
    };
    process.map(|process| ServiceStatus { process, ..ServiceStatus::default() }).ok_or_else(|| ServiceError::Status {
        manager: Manager::Launchd,
        service: name.to_owned(),
        exit,
        output: output.to_owned(),
    })
}

fn section<'text>(printed: &'text str, header: &'static str) -> impl Iterator<Item = &'text str> {
    printed.lines().map(str::trim).skip_while(move |line| line.strip_suffix(" = {") != Some(header)).skip(1).take_while(|line| line.strip_prefix('}').is_none())
}

pub(super) fn disabled(printed: &str, label: &str) -> bool {
    section(printed, "disabled services").any(|line| line.strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

fn labels(printed: &str, prefix: &str) -> BTreeSet<String> {
    let listed = section(printed, "services").filter_map(|line| line.rsplit_once(char::is_whitespace));
    listed.map(|(_, label)| label).filter(|label| label.starts_with(prefix)).map(str::to_owned).collect()
}
