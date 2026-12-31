use core::future::ready;
use std::collections::BTreeMap;

use futures::stream::{self, BoxStream, Stream, StreamExt};
use itertools::{Either, Itertools, chain};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_kubernetes::sessions::PodLine;
use zirbana_kubernetes::versions::Version;
use zirbana_terminal::TerminalError;
use zirbana_terminal::console::Console;
use zirbana_terminal::logs::{Line, Selection};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use super::{Container, Lookup, Runtime};
use crate::operator::Context;
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct Logs {
    pub containers: Vec<Address>,
    #[debug(skip)]
    pub lines: BoxStream<'static, Result<(Address, Line), DeploymentError>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn logs(&self, address: &Address, selection: Selection) -> Result<Logs, DeploymentError> {
        (!matches!(address.segments(), [Segment::Machine(_) | Segment::Cluster(_)])).ok_or_else(|| DeploymentError::refused(address, "choose a workload in it"))?;
        let (found, unread) = self.run.bounded(async || Lookup::open(self, address).await?.containers().await).await?;
        let containers = found.iter().map(|container| container.address.clone()).collect();
        let (copies, single): (Vec<_>, Vec<_>) = found.into_iter().partition_map(|Container { address: own, runtime, .. }| match runtime {
            Runtime::Docker { docker, id } => Either::Right(located(own, docker.logs(&id, selection), |own, line| (own.clone(), line))),
            Runtime::Pod { namespace, program: Some(program), name }
                if address.kind() != Kind::Replica
                    && let Some(process) = own.parent() =>
                Either::Left(((process, program), (namespace, (name, own)))),
            Runtime::Pod { namespace, name, .. } => Either::Right(located(own, namespace.pod_logs(&name, selection), |own, PodLine { line, .. }| (own.clone(), line))),
        });
        let programs = copies.into_iter().into_group_map().into_iter().filter_map(|((process, program), copies)| {
            let (namespaces, pods): (Vec<_>, BTreeMap<_, _>) = copies.into_iter().unzip();
            let lines = namespaces.first()?.logs(&BTreeMap::from([(Version::PROGRAM.to_owned(), program)]), selection);
            Some(located(process, lines, move |process, PodLine { pod, line, .. }| (pods.get(&pod).unwrap_or(process).clone(), line)))
        });
        let unread = (!unread.is_empty()).then(|| stream::iter(unread.into_iter().map(Err)).boxed());
        Ok(Logs { containers, lines: stream::select_all(chain!(unread, single, programs)).boxed() })
    }

    pub async fn print_logs(&self, address: &Address, selection: Selection, timestamps: bool, console: Option<Console<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Logs { containers, lines } = self.logs(address, selection).await?;
        let mut console = console.map_or_else(|| Ok::<_, TerminalError>(Console::new(Writer::stdout()?, Writer::stderr()?)), Ok)?;
        let is_named = containers.len() > 1;
        let printing = async || {
            let mut failures = Vec::new();
            let texts = lines.filter_map(|line| {
                ready(match line {
                    Ok((address, Line { at, stream, bytes })) => {
                        let name = if is_named { format!("{address} ") } else { String::new() };
                        let time = if timestamps { format!("{at:.9} ") } else { String::new() };
                        let ending = if is_named && !bytes.ends_with(b"\n") { "\n" } else { "" };
                        let text = [name.as_bytes(), time.as_bytes(), &bytes, ending.as_bytes()].concat();
                        Some(Ok((stream, text)))
                    }
                    Err(error) => {
                        if selection.follow {
                            tracing::warn!(%error, "stopped reading");
                        }
                        failures.push(error);
                        None
                    }
                })
            });
            let printed = console.relay::<_, DeploymentError>(texts).await;
            DeploymentError::all(failures.into_iter().chain(printed.err()))
        };
        let printed = if selection.follow { self.run.serve(printing).await } else { self.run.bounded(printing).await };
        DeploymentError::interrupted(printed.map(|()| ExitStatus::Exited(0)))
    }
}

fn located<Read, E: Into<DeploymentError>>(
    subject: Address,
    lines: impl Stream<Item = Result<Read, E>> + Send + 'static,
    place: impl Fn(&Address, Read) -> (Address, Line) + Send + 'static,
) -> BoxStream<'static, Result<(Address, Line), DeploymentError>> {
    lines.map(move |read| read.map(|read| place(&subject, read)).map_err(|error| error.into().at(subject.clone()))).boxed()
}
