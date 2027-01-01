#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::{fmt::Display, marker::PhantomData, num::NonZero};
use std::collections::BTreeSet;

use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Strategy, any};
use proptest::sample::Index;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zirbana_provisioning::execution::{Ledger, Run};
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::outputs::{self, Secret};
use zirbana_provisioning::resources::{Recordable, Resources};

// --- [MODULES] -------------------------------------------------------------------------

mod desired;
mod execution;
mod graph;
mod history;
mod orders;
mod procedures;
mod recovery;
mod servers;
mod site;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct TestResources<Address, Work, Receipt = (), Outputs = ()>(PhantomData<(Address, Work, Receipt, Outputs)>);

impl<Address: Display + Ord + Recordable, Work: Recordable, Receipt: Recordable, Outputs: Default + Recordable> Resources for TestResources<Address, Work, Receipt, Outputs> {
    type Address = Address;
    type Work = Work;
    type Receipt = Receipt;
    type Outputs = Outputs;
    type Secrets = Option<Secret>;
    type Supplied = Outputs;

    fn supplied(outputs: &outputs::Outputs<Self>) -> Option<Outputs> { Some(outputs.values.clone()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
enum Object {
    Api,
    Cache,
    Database,
    Disk,
    Image,
    Network,
    Server,
    Volume,
    Web,
    Zone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Work {
    seconds: u64 = 1,
    is_failing: bool = false,
    is_idle: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn change<R: Resources>(address: R::Address, action: Action, work: R::Work) -> Change<R> { Change { address, action, reason: Reason::Requested, work, .. } }
fn run<R: Resources, E>(records: Option<&dyn Ledger<R>>) -> Run<'_, R, E> { Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records, .. } }
const fn account(address: usize) -> usize { address % 2 }

fn changes() -> impl Strategy<Value = Vec<Change<TestResources<usize, Work>>>> {
    let workload = (0_u64..4, weighted(0.2), any::<bool>()).prop_map(|(seconds, is_failing, is_idle)| Work { seconds, is_failing, is_idle });
    let node = (vec(any::<Index>(), 0..3), vec(any::<Index>(), 0..2), weighted(0.2), workload);
    vec(node, 1..10).prop_map(|nodes| {
        let planned = |(address, (needs, after, keep, work))| {
            let earlier = |links: Vec<Index>| links.into_iter().filter(|_| address > 0).map(|link| link.index(address)).collect::<BTreeSet<_>>();
            Change {
                dependencies: earlier(needs).into_iter().map(|need| (need, BTreeSet::new())).collect(),
                after: earlier(after),
                scope: Some(account(address).to_string()),
                ..change(address, if keep { Action::Keep } else { Action::Run }, work)
            }
        };
        nodes.into_iter().enumerate().map(planned).collect()
    })
}
