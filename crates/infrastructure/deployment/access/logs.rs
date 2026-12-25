use core::future::ready;
use core::time::Duration;
use std::error::Report;

use async_trait::async_trait;
use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::query_parameters::LogsOptions;
use futures::future::OptionFuture;
use futures::stream::LocalBoxStream;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use tokio::time::sleep;
use zirbana::reference::Segment;
use zirbana_docker::DockerError;
use zirbana_terminal::process::{ExitStatus, Output};

use super::{Container, Lookup, terminal, unavailable};
use crate::host::{Host, Run};
use crate::requests::access::Logs;
use crate::requests::{Command, Moment, Streams, defined};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Reading<'read> {
    lines: LocalBoxStream<'read, Result<LogOutput, Error>>,
    seen: Timestamp,
    latest: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl Command for Logs {
    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        self.read(lifetime, host, Streams { stdout: &mut tokio::io::stdout(), stderr: &mut tokio::io::stderr() }).await.map(|()| ExitStatus::Exited(0))
    }

    async fn capture(self, lifetime: &Run, host: &Host, streams: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        self.read(lifetime, host, streams).await.map(|()| Output::new(Some(ExitStatus::Exited(0)), None))
    }
}

impl Logs {
    async fn read(&self, lifetime: &Run, host: &Host, streams: Streams<'_>) -> Result<(), DeploymentError> {
        let Self { name, environment, follow, tail, timestamps, since, until } = self;
        (!matches!(name.segments(), [Segment::Machine(_)])).ok_or_else(|| unavailable(name, "choose a workload on the machine"))?;
        let seconds = |time: &Option<Moment>| time.map_or(Ok(0), |Moment(at)| i32::try_from(at.as_second()).map_err(|_| unavailable(name, format!("{at} is outside Docker's log timestamp range"))));
        let options = LogsOptions {
            stdout: true,
            stderr: true,
            follow: *follow,
            timestamps: *timestamps,
            since: seconds(since)?,
            until: seconds(until)?,
            tail: tail.map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
        };
        defined(lifetime, host, async |run, definition| {
            let (found, unread) = run.bounded(async || Lookup::open(run, name, definition.document(), environment, host).await?.containers(run).await).await?;
            let is_several = found.len() > 1;
            let lines = found.iter().map(|container| container.lines(&options, is_several).boxed_local());
            let lines = stream::select_all(lines.chain([stream::iter(unread.into_iter().map(Err)).boxed_local()]));
            let read = async || {
                let mut failures = Vec::new();
                let heard = lines.filter_map(|line| {
                    let heard = line.map_err(|error: DeploymentError| {
                        follow.then(|| tracing::warn!(error = %Report::new(&error), "stopped reading"));
                        failures.push(error);
                    });
                    ready(heard.ok().map(Ok))
                });
                terminal::print(heard, streams).await?;
                DeploymentError::all(failures)
            };
            if *follow { run.held(read).await } else { run.bounded(read).await }
        })
        .await
    }
}

impl Container {
    fn lines<'read>(&'read self, options: &'read LogsOptions, is_named: bool) -> impl Stream<Item = Result<LogOutput, DeploymentError>> + 'read {
        let source = if is_named { format!("{} ", self.address) } else { String::new() };
        let first = Reading { lines: self.asked(options.clone()), seen: Timestamp::MIN, latest: Timestamp::MIN };
        let lines = stream::try_unfold(first, move |reading| self.next(options, reading));
        lines.try_filter_map(move |line| ready(Ok(line.map(|line| attributed(&source, options.timestamps, &line))))).map_err(move |error| error.at(self.address.clone()))
    }

    fn asked(&self, options: LogsOptions) -> LocalBoxStream<'_, Result<LogOutput, Error>> { self.docker.api().logs(&self.id, Some(LogsOptions { timestamps: true, ..options })).boxed_local() }

    async fn next<'read>(&'read self, options: &LogsOptions, Reading { mut lines, seen, latest }: Reading<'read>) -> Result<Option<(Option<LogOutput>, Reading<'read>)>, DeploymentError> {
        if let Some(line) = lines.try_next().await? {
            let at = stamped(line.as_ref()).map(|(at, _)| at);
            return Ok(Some((at.is_none_or(|at| at > seen).then_some(line), Reading { lines, seen, latest: at.map_or(latest, |at| at.max(latest)) })));
        }
        Ok(self.restarted(options).await?.map(|ended| {
            let printed = ended.max(latest);
            let since = i32::try_from(printed.as_second()).unwrap_or(options.since);
            (None, Reading { lines: self.asked(LogsOptions { since, tail: LogsOptions::default().tail, ..options.clone() }), seen: printed, latest: printed })
        }))
    }

    async fn restarted(&self, options: &LogsOptions) -> Result<Option<Timestamp>, DockerError> {
        let held = OptionFuture::from((options.follow && options.until == 0).then(|| self.docker.container(&self.id))).await.transpose()?.flatten();
        let state = held.and_then(|held| held.state).filter(|state| state.running == Some(true));
        let ended = state.and_then(|state| state.finished_at?.parse::<Timestamp>().ok()).filter(|at| *at > Timestamp::UNIX_EPOCH);
        OptionFuture::from(ended.map(|_| sleep(Duration::from_secs(1)))).await;
        Ok(ended)
    }
}

fn stamped(line: &[u8]) -> Option<(Timestamp, &[u8])> {
    let (at, text) = line.split_at(line.iter().position(|&byte| byte == b' ')?);
    Some((str::from_utf8(at).ok()?.parse().ok()?, text.get(1..)?))
}

fn attributed(source: &str, is_stamped: bool, line: &LogOutput) -> LogOutput {
    let whole = line.as_ref();
    let text = stamped(whole).filter(|_| !is_stamped).map_or(whole, |(_, text)| text);
    let ending: &[u8] = if source.is_empty() || text.ends_with(b"\n") { b"" } else { b"\n" };
    let message = [source.as_bytes(), text, ending].concat().into();
    match line {
        LogOutput::StdErr { .. } => LogOutput::StdErr { message },
        LogOutput::StdIn { .. } | LogOutput::StdOut { .. } | LogOutput::Console { .. } => LogOutput::StdOut { message },
    }
}
