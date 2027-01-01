use std::collections::{BTreeMap, BTreeSet};

use crate::execution::{Execution, Unfinished};
use crate::graph::{Action, Change, Graph, Reason};
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Attempt<Work, Refusal> {
    work: Work,
    ended: Option<Result<(), Refusal>>,
}

#[derive(Debug)]
pub struct History<R: Resources, Refusal>(BTreeMap<R::Address, Attempt<R::Work, Refusal>>);

impl<R: Resources, Refusal: Clone> History<R, Refusal> {
    pub fn completed(&self, address: &R::Address) -> Option<&R::Work> { self.0.get(address).filter(|attempt| attempt.ended.as_ref().is_some_and(Result::is_ok)).map(|attempt| &attempt.work) }

    pub fn retain(&mut self, keeps: impl Fn(&R::Address) -> bool) { self.0.retain(|address, _| keeps(address)); }

    pub fn resume(&mut self, graph: Graph<R>, is_repeated: impl Fn(&R::Address) -> bool) -> (Graph<R>, BTreeMap<R::Address, Refusal>) {
        let is_attempted =
            |change: &Change<R>| self.0.get(&change.address).is_some_and(|attempt| attempt.work == change.work && attempt.ended.as_ref().is_some_and(|ended| ended.is_err() || !is_pending(change)));
        let mut followers = BTreeMap::<_, Vec<_>>::new();
        for change in graph.iter().filter(|change| !is_repeated(&change.address)) {
            change.required().chain(&change.after).for_each(|earlier| followers.entry(earlier).or_default().push(&change.address));
            change.part_of.iter().for_each(|whole| followers.entry(&change.address).or_default().push(whole));
        }
        let mut reached = graph.iter().filter(|change| !is_repeated(&change.address) && !is_attempted(change)).map(|change| &change.address).collect::<Vec<_>>();
        let mut changed = BTreeSet::new();
        while let Some(address) = reached.pop() {
            if changed.insert(address) {
                reached.extend(followers.get(address).into_iter().flatten());
            }
        }
        self.0.retain(|address, _| !changed.contains(address) && !is_repeated(address));
        graph.iter().for_each(|change| _ = self.0.entry(change.address.clone()).or_insert_with(|| Attempt { work: change.work.clone(), ended: None }));
        let refused = graph.iter().filter_map(|change| Some((change.address.clone(), self.0.get(&change.address)?.ended.as_ref()?.as_ref().err()?.clone()))).collect();
        let resumed = graph.into_iter().map(|change| if self.completed(&change.address).is_some() { Change { action: Action::Keep, ..change } } else { change });
        (Graph(resumed.collect()), refused)
    }

    pub fn record(&mut self, Execution { completed, unfinished }: &Execution<R>, lasting: impl Fn(&R::Error) -> Option<Refusal>) {
        for (address, attempt) in &mut self.0 {
            match unfinished.get(address) {
                None if completed.contains_key(address) => attempt.ended = Some(Ok(())),
                Some(Unfinished::Failed(failure)) => attempt.ended = lasting(failure).map(Err),
                Some(Unfinished::Withheld(_)) | None => (),
            }
        }
    }
}

impl<R: Resources, Refusal> Default for History<R, Refusal> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_pending<R: Resources>(change: &Change<R>) -> bool { change.recorded && change.action.is_change() || change.reason == Reason::Unfinished }
