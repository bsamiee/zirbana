#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use std::collections::BTreeSet;

use proptest::prelude::{Strategy, any};
use proptest::sample::Index;
use proptest::{bool::weighted, collection::vec};
use serde::Serialize;
use zirbana_accounts::ProviderError;
use zirbana_provisioning::errors::{ChangeError, Failure, StepError};
use zirbana_provisioning::graph::{Action, Change, Invalid, Reason};
use zirbana_state::StateFailure;

// --- [MODULES] -------------------------------------------------------------------------

mod execution;
mod graph;
mod history;
mod orders;
mod recovery;
mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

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
}

impl StepError<String> for TestError {}

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize)]
struct Work {
    seconds: u64,
    is_failing: bool,
    is_idle: bool,
}

fn change<Address, Task>(address: Address, action: Action, work: Task) -> Change<Address, Task> { Change { address, action, reason: Reason::Requested, work, .. } }

const fn account(address: usize) -> usize { address % 2 }

fn changes() -> impl Strategy<Value = Vec<Change<usize, Work>>> {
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
