use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::execution::{Execution, Unfinished};
use crate::graph::{Action, Change, Graph, Reason};
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Attempt<Work, E> {
    work: Work,
    refusal: Option<Arc<E>>,
}

#[derive(Debug)]
pub struct History<R: Resources, E>(BTreeMap<R::Address, Attempt<R::Work, E>>);

impl<R: Resources, E> Default for History<R, E> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

impl<R: Resources, E> History<R, E> {
    #[must_use]
    pub fn has_completed(&self, address: &R::Address) -> bool { self.0.get(address).is_some_and(|attempt| attempt.refusal.is_none()) }

    pub fn retain(&mut self, keeps: impl Fn(&R::Address) -> bool) { self.0.retain(|address, _| keeps(address)); }

    #[must_use]
    pub fn resume(&mut self, graph: Graph<R>, is_repeated: impl Fn(&R::Address) -> bool) -> (Graph<R>, BTreeMap<R::Address, Arc<E>>) {
        let is_attempted = |change: &Change<R>| self.0.get(&change.address).is_some_and(|attempt| attempt.work == change.work && (attempt.refusal.is_some() || !is_pending(change)));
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
        self.0.retain(|address, _| !changed.contains(address));
        let mut refused = BTreeMap::new();
        let resumed = graph.into_iter().map(|change| match self.0.get(&change.address).filter(|_| !is_repeated(&change.address)) {
            Some(Attempt { refusal: None, .. }) => Change { action: Action::Keep, ..change },
            Some(Attempt { refusal: Some(refusal), .. }) => {
                refused.insert(change.address.clone(), Arc::clone(refusal));
                change
            }
            None => change,
        });
        let graph = Graph(resumed.collect());
        (graph, refused)
    }

    pub fn record(&mut self, works: BTreeMap<R::Address, R::Work>, Execution { completed, unfinished }: &Execution<R, Arc<E>>, is_lasting: impl Fn(&E) -> bool) {
        for (address, work) in works {
            match unfinished.get(&address) {
                None if completed.contains_key(&address) => drop(self.0.insert(address, Attempt { work, refusal: None })),
                Some(Unfinished::Failed(refusal)) if is_lasting(refusal) => drop(self.0.insert(address, Attempt { work, refusal: Some(Arc::clone(refusal)) })),
                Some(Unfinished::Failed(_) | Unfinished::Pending(_)) => drop(self.0.remove(&address)),
                Some(Unfinished::Withheld(_)) | None => (),
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_pending<R: Resources>(change: &Change<R>) -> bool { change.recorded && change.action.is_change() || change.reason == Reason::Unfinished }
