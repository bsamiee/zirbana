use core::future::ready;
use std::error::Report;

use async_trait::async_trait;
use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::query_parameters::LogsOptions;
use futures::future::OptionFuture;
use futures::stream::LocalBoxStream;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use zirbana::reference::Segment;
use zirbana_docker::DockerError;
use zirbana_docker::containers::instant;
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use super::{Container, Lookup, terminal, unavailable};
use crate::host::{Host, Run};
use crate::requests::access::Logs;
use crate::requests::{Command, Moment, Streams, defined_in};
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
    async fn execute(self, lifetime: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { name, environment, follow, tail, timestamps, since, until } = &self;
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
        defined_in(lifetime, host, environment.name(), async |run, definition| {
            let (found, mut failures) = run.bounded(async || Lookup::open(run, name, definition.document(), environment, host).await?.containers().await).await?;
            let is_several = found.len() > 1;
            let lines = stream::select_all(found.iter().map(|container| container.lines(&options, is_several).boxed_local()));
            let read = async |destination: Option<Streams<'_>>| {
                let warn = |error: &DeploymentError| {
                    follow.then(|| tracing::warn!(error = %Report::new(error), "stopped reading"));
                };
                failures.iter().for_each(warn);
                let heard = lines.filter_map(|line| {
                    ready(match line {
                        Ok(line) => Some(Ok(line)),
                        Err(error) => {
                            warn(&error);
                            failures.push(error);
                            None
                        }
                    })
                });
                let relay = async |Streams { stdout, stderr }: Streams<'_>| terminal::relay(heard, &mut OutputStreams::new(stdout, stderr), false).await;
                let relayed = match destination {
                    Some(captured) => relay(captured).await,
                    None => relay(Streams { stdout: &mut Writer::stdout()?, stderr: &mut Writer::stderr()? }).await,
                };
                DeploymentError::all(failures.into_iter().chain(relayed.err()))
            };
            let ended = match streams {
                None if *follow => run.held(async || read(None).await).await,
                destination => run.bounded(async || read(destination).await).await,
            };
            DeploymentError::interrupted(ended.map(|()| ExitStatus::Exited(0)))
        })
        .await
    }
}

impl Container {
    fn lines<'read>(&'read self, options: &'read LogsOptions, is_named: bool) -> impl Stream<Item = Result<LogOutput, DeploymentError>> + 'read {
        let prefix = is_named.then(|| format!("{} ", self.address).into_bytes());
        let first = Reading { lines: self.asked(options.clone()), seen: Timestamp::MIN, latest: Timestamp::MIN };
        let parts = stream::try_unfold(first, move |reading| self.next(options, reading)).try_filter_map(|part| ready(Ok(part)));
        let (mut stdout, mut stderr) = (None, None);
        let lines = parts.map_ok(Some).chain(stream::once(ready(Ok(None)))).map_ok(move |part| {
            let complete = |line: &mut Option<Vec<u8>>| {
                line.take_if(|line| part.is_none() || line.ends_with(b"\n")).map(|mut line| {
                    line.extend((prefix.is_some() && !line.ends_with(b"\n")).then_some(b'\n'));
                    line.into()
                })
            };
            let append = |line: &mut Option<Vec<u8>>, bytes: &[u8]| {
                let text = stamped(bytes).filter(|_| line.is_some() || !options.timestamps).map_or(bytes, |(_, text)| text);
                match line {
                    Some(line) => line.extend_from_slice(text),
                    None => *line = Some([prefix.as_deref().unwrap_or_default(), text].concat()),
                }
            };
            match &part {
                Some(LogOutput::StdErr { message }) => append(&mut stderr, message),
                Some(LogOutput::StdOut { message } | LogOutput::Console { message }) => append(&mut stdout, message),
                Some(LogOutput::StdIn { .. }) | None => (),
            }
            let output = complete(&mut stdout).map(|message| LogOutput::StdOut { message });
            let errors = complete(&mut stderr).map(|message| LogOutput::StdErr { message });
            stream::iter(output.into_iter().chain(errors).map(Ok::<_, DeploymentError>))
        });
        lines.try_flatten().map_err(move |error| error.at(self.address.clone()))
    }

    fn asked(&self, options: LogsOptions) -> LocalBoxStream<'_, Result<LogOutput, Error>> { self.docker.api().logs(&self.id, Some(LogsOptions { timestamps: true, ..options })).boxed_local() }

    async fn next<'read>(&'read self, options: &LogsOptions, Reading { mut lines, seen, latest }: Reading<'read>) -> Result<Option<(Option<LogOutput>, Reading<'read>)>, DeploymentError> {
        Ok(match lines.try_next().await? {
            Some(line) => {
                let at = stamped(line.as_ref()).map(|(at, _)| at);
                Some((at.is_none_or(|at| at > seen).then_some(line), Reading { lines, seen, latest: at.map_or(latest, |at| at.max(latest)) }))
            }
            None => self.restarted(options).await?.filter(|ended| *ended > seen).map(|ended| {
                let printed = ended.max(latest);
                let since = i32::try_from(printed.as_second()).unwrap_or(options.since);
                (None, Reading { lines: self.asked(LogsOptions { since, tail: LogsOptions::default().tail, ..*options }), seen: printed, latest: printed })
            }),
        })
    }

    async fn restarted(&self, options: &LogsOptions) -> Result<Option<Timestamp>, DockerError> {
        let held = OptionFuture::from((options.follow && options.until == 0).then(|| self.docker.container(&self.id))).await.transpose()?.flatten();
        let state = held.and_then(|held| held.state).filter(|state| state.running == Some(true));
        instant("container finish", state.and_then(|state| state.finished_at).as_deref())
    }
}

fn stamped(line: &[u8]) -> Option<(Timestamp, &[u8])> {
    let mut fields = line.splitn(2, |&byte| byte == b' ');
    Some((str::from_utf8(fields.next()?).ok()?.parse().ok()?, fields.next()?))
}
