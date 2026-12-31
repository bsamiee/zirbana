use core::fmt::Display;
use core::iter;
use core::time::Duration;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{ExitStatus, Output};

use futures::future::OptionFuture;
use itertools::Itertools;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::{DeploymentError, RunHandle, releases};

use super::WITHIN;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug)]
pub(crate) struct Report {
    pub(crate) outcome: releases::Outcome,
    pub(crate) exit: ExitStatus,
    told: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Answered {
    Applied(Box<releases::Outcome>),
    PartialPlan(Unplanned),
    Receipt(RunHandle),
}

#[derive(Deserialize)]
struct Unplanned {
    failures: Vec<DeploymentError>,
    unscheduled: Option<DeploymentError>,
}

impl Answered {
    fn outcome(self) -> Result<releases::Outcome, String> {
        match self {
            Self::Applied(outcome) => Ok(*outcome),
            Self::PartialPlan(Unplanned { failures, unscheduled }) => Ok(releases::Outcome { failures: iter::chain(failures, unscheduled).collect(), ..releases::Outcome::default() }),
            Self::Receipt(RunHandle { id, .. }) => Err(format!("run {id} answers with its receipt alone, as it was refused or goes on elsewhere")),
        }
    }
}

impl Report {
    pub(crate) fn read(Output { status, stdout, stderr }: &Output) -> Outcome<Self> {
        let told = String::from_utf8_lossy(stderr).into_owned();
        let outcome = read::<Answered>(stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(stdout))).and_then(Answered::outcome).map_err(|error| format!("{error}\n{told}"))?;
        let is_through = outcome.errors().next().is_none() && outcome.rolling().next().is_none();
        (status.success() == is_through).ok_or_else(|| format!("{status} disagrees with {outcome:?}\n{told}"))?;
        Ok(Self { outcome, exit: *status, told })
    }

    pub(crate) fn whole(self) -> Outcome {
        let Self { outcome, exit, told } = self;
        (exit.success() && outcome.is_complete()).ok_or_else(|| format!("incomplete deployment, which ended with `{}`: {outcome:?}", told.lines().next_back().unwrap_or_default()).into())
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Variant<T> {
    pub(crate) value: T,
}

// --- [PROGRAMS]

#[must_use]
pub(crate) struct Running {
    name: String,
    pub(super) client: Child,
    printed: Vec<u8>,
    pub(super) told: Vec<u8>,
}

impl Running {
    // --- [EVENTS]

    pub(super) async fn receive(&mut self) -> bool {
        let Self { client: Child { stdout, stderr, .. }, printed, told, .. } = self;
        tokio::select! {
            Some(Ok(1..)) = OptionFuture::from(stdout.as_mut().map(move |pipe| pipe.read_buf(printed))) => true,
            Some(Ok(1..)) = OptionFuture::from(stderr.as_mut().map(move |pipe| pipe.read_buf(told))) => true,
            else => false,
        }
    }

    pub(super) async fn drained(&mut self) { while self.receive().await {} }

    pub(super) fn failure(&self, reason: impl Display) -> String {
        let told = String::from_utf8_lossy(&self.told);
        let last = told.lines().rev().take(40).collect_vec();
        format!("{}: {reason}. The last it told:\n{}", self.name, last.iter().rev().join("\n"))
    }

    pub(crate) async fn until<T>(&mut self, event: impl Future<Output = T>) -> Outcome<T> {
        let reached = tokio::select! {
            biased;
            reached = timeout(WITHIN, event) => reached.map_err(|elapsed| elapsed.to_string()),
            () = self.drained() => Err("the program ended first".to_owned()),
        };
        reached.map_err(|reason| self.failure(reason).into())
    }

    pub(crate) fn signal(&self, signal: Signal) -> Outcome { signal_client(&self.client, signal) }

    // --- [ANSWERS]

    pub(crate) async fn killed(mut self) -> Outcome { Ok(self.client.kill().await?) }

    pub(crate) async fn ended(mut self, limit: Duration) -> Outcome<Output> {
        drop(self.client.stdin.take());
        let ending = async {
            self.drained().await;
            self.client.wait().await
        };
        let ended = timeout(limit, ending).await;
        let status = ended.map_err(|_| self.failure(format_args!("the program goes on after {limit:?}")))??;
        Ok(Output { status, stdout: self.printed, stderr: self.told })
    }

    pub(crate) async fn text(self) -> Outcome<String> { succeeded(self.ended(WITHIN).await?) }

    pub(crate) async fn answer<T: DeserializeOwned>(self) -> Outcome<T> { Ok(read(self.text().await?.as_bytes())?) }

    pub(crate) async fn answered<T: DeserializeOwned>(self) -> Outcome<(ExitCode, T)> {
        let output = self.ended(WITHIN).await?;
        let answer = read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        Ok((ExitCode::try_from(output.status)?, answer))
    }

    pub(crate) async fn recorded<T: DeserializeOwned>(self) -> Outcome<T> { Ok(self.answer::<Variant<T>>().await?.value) }

    pub(crate) async fn report(self) -> Outcome<Report> { Report::read(&self.ended(WITHIN).await?) }

    pub(crate) async fn refused(self, status: ExitCode) -> Outcome<String> {
        let name = self.name.clone();
        let output = self.ended(WITHIN).await?;
        (ExitCode::try_from(output.status) == Ok(status)).ok_or_else(|| format!("{status:?} is expected of `{name}`: {output:?}"))?;
        Ok(String::from_utf8(output.stderr)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) trait Invocation {
    fn through(&mut self, socket: &Path) -> &mut Self;

    fn start(&mut self) -> Outcome<Running>;

    fn as_json(&mut self) -> &mut Self;

    async fn within(&mut self, limit: Duration) -> Outcome<Output> { self.start()?.ended(limit).await }

    async fn text(&mut self) -> Outcome<String> { self.start()?.text().await }

    async fn answer<T: DeserializeOwned>(&mut self) -> Outcome<T> { self.as_json().start()?.answer().await }

    async fn answered<T: DeserializeOwned>(&mut self) -> Outcome<(ExitCode, T)> { self.as_json().start()?.answered().await }

    async fn recorded<T: DeserializeOwned>(&mut self) -> Outcome<T> { self.as_json().start()?.recorded().await }

    async fn report(&mut self) -> Outcome<Report> { self.as_json().start()?.report().await }

    async fn refused(&mut self, status: ExitCode) -> Outcome<String> { self.start()?.refused(status).await }
}

impl Invocation for Command {
    fn through(&mut self, socket: &Path) -> &mut Self { self.env("DOCKER_HOST", format!("unix://{}", socket.display())) }

    fn start(&mut self) -> Outcome<Running> {
        let name = self.as_std().get_args().map(OsStr::display).join(" ");
        Ok(Running { name, client: self.spawn()?, printed: Vec::new(), told: Vec::new() })
    }

    fn as_json(&mut self) -> &mut Self { self.arg("--json") }
}

pub(crate) fn succeeded(Output { status, stdout, stderr }: Output) -> Outcome<String> {
    status.exit_ok().map_err(|error| format!("{error}\n{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)))?;
    Ok(String::from_utf8(stdout)?)
}

pub(crate) fn signal_client(client: &Child, signal: Signal) -> Outcome { Ok(kill_process(client.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the client has ended")?, signal)?) }
