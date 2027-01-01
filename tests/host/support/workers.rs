use core::future::pending;
use core::pin::pin;
use std::collections::BTreeSet;
use std::io;

use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::de::DeserializeOwned;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::progress::Progress;
use zirbana_faults::{Failpoint, Pause, Paused};

use super::WITHIN;
use super::commands::{Invocation, Report, Running, Variant};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ANSWERS]

impl Report {
    pub(crate) fn failures(&self) -> Vec<String> {
        let failed = self.outcome.unfinished.iter().filter_map(|(address, unfinished)| Some(format!("{address}: {}", unfinished.try_as_failed_ref()?)));
        failed.chain(self.outcome.failures.iter().map(ToString::to_string)).collect()
    }

    pub(crate) fn withheld(&self) -> BTreeSet<String> { self.outcome.withheld().map(|(address, _)| address.to_string()).collect() }
}

pub(crate) fn variant<T: DeserializeOwned>(printed: &[u8]) -> Outcome<T> { Ok(read::<Variant<T>>(printed)?.value) }

// --- [NOTICES]

impl Running {
    pub(crate) async fn hears<T>(&mut self, heard: impl Fn(Progress) -> Option<T>) -> Outcome<T> {
        let hearing = async {
            let mut searched = 0;
            loop {
                let lines = self.told.get(searched..).into_iter().flat_map(|told| told.split(|byte| *byte == b'\n'));
                if let Some(notice) = lines.filter_map(|line| read::<Progress>(line).ok()).find_map(&heard) {
                    break Some(notice);
                }
                searched = self.told.iter().rposition(|byte| *byte == b'\n').unwrap_or_default();
                if !self.receive().await {
                    break None;
                }
            }
        };
        let notice = timeout(WITHIN, hearing).await;
        notice.ok().flatten().ok_or_else(|| self.failure("the program ended or went on without a word of it").into())
    }

    pub(crate) async fn submitted(&mut self) -> Outcome<Uuid> { self.hears(|notice| if let Progress::Run { id, .. } = notice { Some(id) } else { None }).await }
}

// --- [WORKERS]

impl Running {
    pub(crate) async fn paused(&mut self, pause: Pause) -> Outcome<Paused> { Ok(self.until(pause.during(pending::<()>())).await??) }

    pub(crate) async fn dies_at(mut self, point: &Failpoint) -> Outcome {
        self.until(point.reached()).await?;
        self.killed().await
    }

    pub(crate) fn signal_worker(&self, signal: Signal) -> io::Result<()> { signal_worker(self.client.id(), signal) }
}

pub(crate) async fn interrupt_worker(point: &Failpoint, command: &mut Command, signal: Signal) -> Outcome<bool> {
    let running = command.start()?;
    let client = running.client.id();
    let mut ending = pin!(running.ended(2 * WITHIN));
    let (output, is_sent) = match point.interrupt(&mut ending, || signal_worker(client, signal)).await?.transpose()? {
        Some(output) => (output, false),
        None => (ending.await?, true),
    };
    match (is_sent, ExitCode::try_from(output.status)) {
        (false, Ok(ExitCode::Ok)) if !point.is_reached() => Ok(false),
        (true, Ok(ExitCode::TempFail)) => Ok(true),
        _ => Err(format!("{point}, intercepted {}, {signal:?} sent {is_sent}, {output:?}", point.is_reached()).into()),
    }
}

fn signal_worker(client: Option<u32>, signal: Signal) -> io::Result<()> {
    let parent = client.ok_or_else(|| io::Error::other("the client exited before its worker"))?;
    let children = cfg_select! {
        target_os = "linux" => fs_err::read_to_string(format!("/proc/{parent}/task/{parent}/children"))?,
        _ => String::from_utf8(std::process::Command::new("pgrep").args(["-P", &parent.to_string(), "."]).output()?.stdout).map_err(io::Error::other)?,
    };
    let worker = children.trim().parse().ok().and_then(Pid::from_raw).ok_or_else(|| io::Error::other(format!("expected one worker of {parent}, found {children:?}")))?;
    match signal {
        Signal::KILL => kill_process_group(worker, signal),
        _ => kill_process(worker, signal),
    }
    .map_err(Into::into)
}
