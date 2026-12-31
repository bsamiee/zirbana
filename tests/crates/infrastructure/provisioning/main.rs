#![feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison)]

use core::{fmt::Display, marker::PhantomData};
use std::collections::BTreeSet;

use proptest::prelude::{Strategy, any};
use proptest::sample::Index;
use proptest::{bool::weighted, collection::vec};
use serde::{Deserialize, Serialize};
use zirbana_accounts::ProviderError;
use zirbana_provisioning::errors::{ChangeError, Failure, StepError};
use zirbana_provisioning::graph::{Action, Change, Invalid, Reason};
use zirbana_provisioning::outputs::{self, Secret};
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::{Recordable, Resources};
use zirbana_state::{Claim, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::Server;

// --- [MODULES] -------------------------------------------------------------------------

mod desired;
mod execution;
mod graph;
mod history;
mod orders;
mod origins;
mod procedures;
mod recovery;
mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct TestResources<Address, Work, Receipt = (), Outputs = ()>(PhantomData<(Address, Work, Receipt, Outputs)>);

impl<Address: Display + Ord + Recordable, Work: Recordable, Receipt: Recordable, Outputs: Default + Recordable> Resources for TestResources<Address, Work, Receipt, Outputs> {
    type Address = Address;
    type Work = Work;
    type Observed = Server;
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

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Change(#[from] ChangeError<String>),
    #[error(transparent)]
    Supplier(#[from] Failure<String, ProviderError>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    State(#[from] StateFailure),
    #[error(transparent)]
    Graph(#[from] Invalid<String>),
    #[error("fixture failed")]
    Fixture,
    #[error("the undo failed too: {cleanup}")]
    Unrestored { source: Box<Self>, cleanup: Box<Self> },
}

impl StepError<String> for TestError {
    fn with_cleanup(self, cleanup: Self) -> Self { Self::Unrestored { source: Box::new(self), cleanup: Box::new(cleanup) } }
}

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Work {
    seconds: u64,
    is_failing: bool,
    is_idle: bool,
}

fn change<R: Resources>(address: R::Address, action: Action, work: R::Work) -> Change<R> { Change { address, action, reason: Reason::Requested, work, .. } }

async fn claim_state<R: Resources>() -> Result<Claim<R::Address, Record<R>>, StateFailure> { over(Memory::default()).claim(Scope::everything(), &holder("ann")).await }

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
