use std::collections::BTreeMap;

use futures::stream::{self, BoxStream, Stream, StreamExt, TryStreamExt};
use itertools::{Itertools, chain};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::containers::logs::{Line, Selection};
use zirbana_docker::output;
use zirbana_kubernetes::sessions;
use zirbana_kubernetes::versions::Version;

use super::{Container, Lookup, Runtime, unavailable};
use crate::DeploymentError;
use crate::operator::Context;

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
        (!matches!(address.segments(), [Segment::Machine(_) | Segment::Cluster(_)])).ok_or_else(|| unavailable(address, "choose a workload in it"))?;
        let (found, unread) = self.run.bounded(async || Lookup::open(self, address).await?.containers().await).await?;
        let Selection { since, until, tail, follow } = selection;
        let in_pods = sessions::Selection { since, until, tail, follow };
        let containers = found.iter().map(|container| container.address.clone()).collect();
        let is_copy = |container: &Container| matches!(container.runtime, Runtime::Pod { program: Some(_), .. }) && address.kind() != Kind::Replica;
        let (copies, single): (Vec<_>, Vec<_>) = found.into_iter().partition(is_copy);
        let single = single.into_iter().map(|Container { address, runtime, .. }| match runtime {
            Runtime::Docker { docker, id } => located(address.clone(), docker.logs(&id, selection).map_ok(move |line| (address.clone(), line))),
            Runtime::Pod { namespace, name, .. } => located(address.clone(), namespace.pod_logs(&name, in_pods).map_ok(move |line| (address.clone(), printed(line)))),
        });
        let programs = copies.into_iter().into_group_map_by(|copy| copy.address.parent()).into_iter().filter_map(|(process, copies)| {
            let process = process?;
            let pods = copies.into_iter().filter_map(|Container { address, runtime, .. }| match runtime {
                Runtime::Pod { namespace, program, name } => Some((name, (address, namespace, program?))),
                Runtime::Docker { .. } => None,
            });
            let pods = pods.collect::<BTreeMap<_, _>>();
            let (_, namespace, program) = pods.values().next()?;
            let lines = namespace.logs(&BTreeMap::from([(Version::PROGRAM.to_owned(), program.clone())]), in_pods);
            let of_process = process.clone();
            let lines = lines.map_ok(move |line| (pods.get(&line.pod).map_or(&of_process, |(address, ..)| address).clone(), printed(line)));
            Some(located(process, lines))
        });
        let unread = (!unread.is_empty()).then(|| stream::iter(unread.into_iter().map(Err)).boxed());
        Ok(Logs { containers, lines: stream::select_all(chain!(unread, single, programs)).boxed() })
    }
}

fn located<E: Into<DeploymentError>>(subject: Address, lines: impl Stream<Item = Result<(Address, Line), E>> + Send + 'static) -> BoxStream<'static, Result<(Address, Line), DeploymentError>> {
    lines.map_err(move |error| error.into().at(subject.clone())).boxed()
}

fn printed(sessions::Line { at, bytes, .. }: sessions::Line) -> Line { Line { at, stream: output::Stream::Stdout, bytes } }
