use core::time::Duration;

use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_oneof};
use proptest::sample::{Index, select};
use zirbana_jobs::{Operation, OperationKind, Outcome, PositiveDuration};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const STEP: Duration = Duration::from_secs(30);
const SIGNALS: [&str; 3] = ["paid", "packed", "sent"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Command {
    Send { key: Option<&'static str>, delay: u32 },
    Take { worker: usize },
    Settle { lease: Chosen, outcome: Outcome, is_in_transaction: bool },
    Operate { lease: Chosen, operation: Operation, delay: u32, is_replaying: bool, has_result: bool },
    Signal { name: &'static str },
    Replay { job: Chosen },
    Cancel { job: Chosen },
    MoveGroup { to: Option<u64> },
    Pass { steps: u32 },
    Lapse,
    End { worker: usize, is_killed: bool },
    Maintain,
}

#[derive(Debug, Clone, Copy)]
pub enum Chosen {
    Latest,
    Fitting(Index),
    Any(Index),
}

impl Chosen {
    pub(crate) fn of<T>(self, all: &[T], fits: impl Fn(&T) -> bool) -> Option<&T> {
        let fitting = all.iter().filter(|one| fits(one)).collect::<Vec<_>>();
        match self {
            Self::Latest => fitting.last().copied(),
            Self::Fitting(index) if !fitting.is_empty() => Some(*index.get(&fitting)),
            Self::Fitting(index) | Self::Any(index) => (!all.is_empty()).then(|| index.get(all)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn positive(length: Duration) -> PositiveDuration { PositiveDuration::new(length).unwrap_or(PositiveDuration::MAX) }

pub fn commands() -> impl Strategy<Value = Vec<Command>> {
    let mixes = (select(vec![1_u32, 4]), select(vec![1_u32, 4]));
    let stories = mixes.prop_flat_map(|(workflows, disruptions)| vec(prop_oneof![8 => delivery(), 2 * workflows => workflow(), disruptions => disruption()], 1..80));
    stories.prop_map(|parts| parts.concat())
}

fn chosen() -> impl Strategy<Value = Chosen> { prop_oneof![3 => any::<Index>().prop_map(Chosen::Fitting), 2 => Just(Chosen::Latest), 1 => any::<Index>().prop_map(Chosen::Any)] }

fn delivery() -> impl Strategy<Value = Vec<Command>> {
    let outcomes = prop_oneof![
        4 => Just(Outcome::Completed),
        6 => Just(Outcome::Retry { delay: None }),
        1 => (1_u32..4).prop_map(|steps| Outcome::Retry { delay: Some(positive(STEP * steps)) }),
        2 => Just(Outcome::Failed),
        1 => Just(Outcome::Diverged),
    ];
    prop_oneof![
        8 => (select(vec![None, None, Some("order"), Some("refund")]), select(vec![0_u32, 0, 0, 1, 3])).prop_map(|(key, delay)| vec![Command::Send { key, delay }]),
        6 => (0_usize..2).prop_map(|worker| vec![Command::Take { worker }]),
        8 => (chosen(), outcomes, any::<bool>()).prop_map(|(lease, outcome, is_in_transaction)| vec![Command::Settle { lease, outcome, is_in_transaction }]),
        3 => chosen().prop_map(|job| vec![Command::Replay { job }]),
        2 => (1_u32..5).prop_map(|steps| vec![Command::Pass { steps }]),
    ]
}

fn workflow() -> impl Strategy<Value = Vec<Command>> {
    let named = |kind| select(SIGNALS.to_vec()).prop_map(move |name| Operation { kind, name: name.to_owned() });
    let operations = prop_oneof![3 => named(OperationKind::Step), 1 => Just(Operation { kind: OperationKind::Sleep, name: "sleep".to_owned() }), 3 => named(OperationKind::Wait)];
    let operating = (chosen(), operations, 1_u32..5, weighted(0.65), weighted(0.75));
    let waiting = (select(SIGNALS.to_vec()), 1_u32..5, 0_u32..5, 0_u32..5);
    prop_oneof![
        10 => operating.prop_map(|(lease, operation, delay, is_replaying, has_result)| vec![Command::Operate { lease, operation, delay, is_replaying, has_result }]),
        1 => select(SIGNALS.to_vec()).prop_map(|name| vec![Command::Signal { name }]),
        2 => waiting.prop_map(|(name, delay, before, after)| {
            let operation = Operation { kind: OperationKind::Wait, name: name.to_owned() };
            let wait = |is_replaying| Command::Operate { lease: Chosen::Latest, operation: operation.clone(), delay, is_replaying, has_result: false };
            vec![wait(false), Command::Pass { steps: before }, Command::Signal { name }, Command::Pass { steps: after }, Command::Take { worker: 0 }, wait(true)]
        }),
    ]
}

fn disruption() -> impl Strategy<Value = Vec<Command>> {
    prop_oneof![
        3 => (0_usize..2).prop_map(|worker| vec![Command::Lapse, Command::Take { worker }]),
        1 => Just(vec![Command::Lapse]),
        3 => chosen().prop_map(|job| vec![Command::Cancel { job }]),
        4 => select(vec![None, Some(0), Some(2), Some(7), Some(u64::MAX)]).prop_map(|to| vec![Command::MoveGroup { to }]),
        2 => (0_usize..2, any::<bool>()).prop_map(|(worker, is_killed)| vec![Command::End { worker, is_killed }]),
        1 => Just(vec![Command::Maintain]),
    ]
}
