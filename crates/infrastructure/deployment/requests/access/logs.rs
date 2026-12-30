use core::{future::ready, pin::pin};
use std::collections::BTreeMap;
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana::reference::{Address, Segment};
use zirbana_docker::containers::logs::{Line, Selection};
use zirbana_docker::output::Stream;
use zirbana_kubernetes::sessions as kubernetes;
use zirbana_kubernetes::versions::Version;
use zirbana_terminal::console::OutputStreams;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use super::Logs;
use super::containers::{Lookup, Runtime, unavailable};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::requests::{Answered, Moment, Operation, Process, Reply, Streams, defined};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operation for Logs {
    type Answer<'answer> = Process;

    async fn answer(self, lifetime: &Run, host: &Host, mut reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { name, environment, follow, tail, timestamps, since, until } = &self;
        (!matches!(name.segments(), [Segment::Machine(_) | Segment::Cluster(_)])).ok_or_else(|| unavailable(name, "choose a workload in it"))?;
        let selection = Selection { since: since.map(|Moment(at)| at), until: until.map(|Moment(at)| at), tail: *tail, follow: *follow };
        let streams = reply.streams();
        let ended = defined(lifetime, host, environment.name(), async |run, definition| {
            let (found, mut failures) = run.bounded(async || Lookup::open(run, name, definition.document(), environment, host).await?.containers().await).await?;
            let is_several = found.len() > 1;
            let is_chosen = matches!(name.segments().last(), Some(Segment::Replica(_)));
            let docker = found.iter().filter_map(|container| if let Runtime::Docker { docker, id } = &container.runtime { Some((&container.address, docker, id)) } else { None });
            let docker = docker.map(|(address, docker, id)| {
                let lines = docker.logs(id, selection).map_ok(move |line| printed(address, line, is_several, *timestamps));
                lines.map_err(|error| DeploymentError::from(error).at(address.clone())).boxed_local()
            });
            let selected = kubernetes::Selection { since: selection.since, until: selection.until, tail: selection.tail, follow: selection.follow };
            let (copies, single): (Vec<_>, Vec<_>) = found
                .iter()
                .filter_map(|container| if let Runtime::Pod { namespace, program, name } = &container.runtime { Some((program, (namespace, name.as_str(), &container.address))) } else { None })
                .partition(|(_, (.., address))| !is_chosen && matches!(address.segments(), [.., Segment::Replica(_)]));
            let single = single.into_iter().map(|(_, (namespace, name, address))| {
                let lines = namespace.pod_logs(name, selected).map_ok(move |kubernetes::Line { at, bytes, .. }| printed(address, Line { at, stream: Stream::Stdout, bytes }, is_several, *timestamps));
                lines.map_err(|error| DeploymentError::from(error).at(address.clone())).boxed_local()
            });
            let programs = copies
                .into_iter()
                .into_group_map()
                .into_iter()
                .flat_map(|(program, pods)| pods.into_iter().into_group_map_by(|(namespace, ..)| namespace.cluster().server().clone()).into_values().map(move |pods| (program, pods)));
            let programs = programs.filter_map(|(program, pods)| {
                let (namespace, _, first) = *pods.first()?;
                let process = first.parent()?;
                let known = pods.iter().map(|(_, pod, address)| (*pod, *address)).collect::<BTreeMap<_, _>>();
                let failed = process.clone();
                let lines = namespace.logs(&BTreeMap::from([(Version::PROGRAM.to_owned(), program.clone())]), selected).map_err(move |error| DeploymentError::from(error).at(failed.clone()));
                let lines = lines.map_ok(move |kubernetes::Line { pod, at, bytes, .. }| {
                    let address = known.get(pod.as_str()).copied().unwrap_or(&process);
                    printed(address, Line { at, stream: Stream::Stdout, bytes }, is_several, *timestamps)
                });
                Some(lines.boxed_local())
            });
            let lines = stream::select_all(docker.chain(single).chain(programs));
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
        });
        reply.send(&ended.await?)
    }
}

fn printed(address: &Address, Line { at, stream, bytes }: Line, is_named: bool, is_timed: bool) -> (Stream, Vec<u8>) {
    let name = is_named.then(|| format!("{address} "));
    let time = is_timed.then(|| format!("{at:.9} "));
    let ending = (is_named && !bytes.ends_with(b"\n")).then_some("\n");
    (stream, [name.as_deref().unwrap_or_default().as_bytes(), time.as_deref().unwrap_or_default().as_bytes(), &bytes, ending.unwrap_or_default().as_bytes()].concat())
}
