use core::{future::ready, pin::pin};
use std::error::Report;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use zirbana::reference::Segment;
use zirbana_docker::containers::output::{Line, Selection, Stream};
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use super::{Container, Lookup, unavailable};
use crate::host::{Host, Run};
use crate::requests::access::Logs;
use crate::requests::{Command, Moment, Streams, defined_in};
use crate::{Cancel, DeploymentError};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl Command for Logs {
    async fn execute(self, lifetime: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { name, environment, follow, tail, timestamps, since, until } = &self;
        (!matches!(name.segments(), [Segment::Machine(_)])).ok_or_else(|| unavailable(name, "choose a workload on the machine"))?;
        let selection = Selection { since: since.map(|Moment(at)| at), until: until.map(|Moment(at)| at), tail: *tail, follow: *follow };
        defined_in(lifetime, host, environment.name(), async |run, definition| {
            let (found, mut failures) = run.bounded(async || Lookup::open(run, name, definition.document(), environment, host).await?.containers().await).await?;
            let is_several = found.len() > 1;
            let lines = stream::select_all(found.iter().map(|container| {
                let lines = container.docker.logs(&container.id, selection).map_ok(move |line| container.printed(line, is_several, *timestamps));
                lines.map_err(|error| DeploymentError::from(error).at(container.address.clone())).boxed_local()
            }));
            let read = async |destination: Option<Streams<'_>>| {
                let warn = |error: &DeploymentError| {
                    follow.then(|| tracing::warn!(error = %Report::new(error), "stopped reading"));
                };
                failures.iter().for_each(warn);
                let heard = lines.filter_map(|line| {
                    ready(match line {
                        Ok(line) => Some(line),
                        Err(error) => {
                            warn(&error);
                            failures.push(error);
                            None
                        }
                    })
                });
                let relay = async |Streams { stdout, stderr }: Streams<'_>| {
                    let (mut heard, mut output) = (pin!(heard), OutputStreams::new(stdout, stderr));
                    while !output.has_closed_stream()
                        && let Some((stream, bytes)) = heard.next().await
                    {
                        match stream {
                            Stream::Stdout => output.stdout.write(&bytes).await,
                            Stream::Stderr => output.stderr.write(&bytes).await,
                        }?;
                    }
                    Ok::<_, DeploymentError>(())
                };
                let relayed = match destination {
                    Some(captured) => relay(captured).await,
                    None => relay(Streams { stdout: &mut Writer::stdout()?, stderr: &mut Writer::stderr()? }).await,
                };
                DeploymentError::all(failures.into_iter().chain(relayed.err()))
            };
            let ended = match streams {
                None if *follow => run.serve(async || read(None).await).await,
                destination => run.bounded(async || read(destination).await).await,
            };
            DeploymentError::interrupted(ended.map(|()| ExitStatus::Exited(0)))
        })
        .await
    }
}

impl Container {
    fn printed(&self, Line { at, stream, bytes }: Line, is_named: bool, is_timed: bool) -> (Stream, Vec<u8>) {
        let name = is_named.then(|| format!("{} ", self.address));
        let time = is_timed.then(|| format!("{at:.9} "));
        let ending = (is_named && !bytes.ends_with(b"\n")).then_some("\n");
        (stream, [name.as_deref().unwrap_or_default().as_bytes(), time.as_deref().unwrap_or_default().as_bytes(), &bytes, ending.unwrap_or_default().as_bytes()].concat())
    }
}
