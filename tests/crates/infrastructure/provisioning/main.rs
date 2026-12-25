#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

mod execution;
mod graphs;
mod orders;
mod recovery;

use std::collections::BTreeSet;

use async_trait::async_trait;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Strategy, any};
use proptest::sample::Index;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Observation, Operation, Progress, Provider, ProviderError, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};
use zirbana_provisioning::execution::{ChangeError, Failure};
use zirbana_provisioning::graph::{Action, Change, Invalid, Reason};
use zirbana_state::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Server {
    size: u32,
    running: bool,
}

#[derive(Debug, Clone, Copy)]
enum Alteration {
    Stop,
    Cut,
    Resize(u32),
    Start,
}

impl Server {
    const fn made(size: u32) -> Self { Self { size, running: true } }

    fn changed(&self, change: Alteration) -> Self {
        match change {
            Alteration::Stop | Alteration::Cut => Self { running: false, ..self.clone() },
            Alteration::Resize(size) => Self { size, ..self.clone() },
            Alteration::Start => Self { running: true, ..self.clone() },
        }
    }
}

impl Resource for Server {
    type Change<'input> = Alteration;
    type Request<'input> = u32;

    fn compare(found: &Observation<Self>, change: &Alteration, _: Provider) -> Standing {
        match change {
            _ if found.observed.changed(*change) == found.observed => Standing::Settled,
            Alteration::Resize(_) if found.observed.running => Standing::Refused(Refusal::State("it changes its size while it is stopped")),
            _ => Standing::Differs,
        }
    }
}

type Cloud = zirbana_provisioning_tests::Cloud<Server>;

zirbana_provisioning_tests::supplies!(Servers of Server);

#[derive(Debug, thiserror::Error)]
enum Failed {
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
    #[error("the case failed by itself")]
    Drawn,
}

#[derive(Debug, Clone)]
struct Node {
    needs: Vec<Index>,
    after: Vec<Index>,
    is_kept: bool,
    work: Work,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Work {
    seconds: u64,
    is_failing: bool,
    is_idle: bool,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn cloud(replay: Replay) -> Cloud { Cloud::new(replay, Server::made, |held, change| Ok(held.changed(*change))) }

fn nodes() -> impl Strategy<Value = Vec<Node>> {
    let works = (0_u64..4, weighted(0.2), any::<bool>()).prop_map(|(seconds, is_failing, is_idle)| Work { seconds, is_failing, is_idle });
    let node = (vec(any::<Index>(), 0..3), vec(any::<Index>(), 0..2), weighted(0.2), works);
    vec(node.prop_map(|(needs, after, is_kept, work)| Node { needs, after, is_kept, work }), 1..10)
}

fn earlier(links: &[Index], position: usize) -> BTreeSet<usize> { links.iter().filter(|_| position > 0).map(|link| link.index(position)).collect() }

fn account(position: usize) -> String { (position % 2).to_string() }

fn changes(nodes: &[Node]) -> Vec<Change<usize, Work>> {
    let described = |(position, node): (usize, &Node)| Change {
        dependencies: earlier(&node.needs, position),
        after: earlier(&node.after, position),
        scope: Some(account(position)),
        ..change(position, if node.is_kept { Action::Keep } else { Action::Run }, node.work)
    };
    nodes.iter().enumerate().map(described).rev().collect()
}

fn change<Address, Work>(address: Address, action: Action, work: Work) -> Change<Address, Work> { Change { address, action, reason: Reason::Requested, work, .. } }
