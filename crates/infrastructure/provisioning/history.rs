use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::execution::Execution;
use crate::graph::{Action, Change, Graph, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Attempt<Work, E> {
    work: Work,
    refusal: Option<Arc<E>>,
}

#[derive(Debug)]
pub struct History<Address, Work, E>(BTreeMap<Address, Attempt<Work, E>>);

impl<Address, Work, E> Default for History<Address, Work, E> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

impl<Address: Clone + Ord, Work: PartialEq, E> History<Address, Work, E> {
    #[must_use]
    pub fn has_completed(&self, address: &Address) -> bool { self.0.get(address).is_some_and(|attempt| attempt.refusal.is_none()) }

    pub fn retain(&mut self, keeps: impl Fn(&Address) -> bool) { self.0.retain(|address, _| keeps(address)); }

    #[must_use]
    pub fn resume(&mut self, graph: Graph<Address, Work>, is_repeated: impl Fn(&Address) -> bool) -> (Graph<Address, Work>, BTreeMap<Address, Arc<E>>) {
        let is_attempted = |change: &Change<Address, Work>| self.0.get(&change.address).is_some_and(|attempt| attempt.work == change.work && (attempt.refusal.is_some() || !is_pending(change)));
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

    pub fn record(&mut self, works: BTreeMap<Address, Work>, Execution { completed, failed, .. }: &Execution<Address, Arc<E>>, is_lasting: impl Fn(&E) -> bool) {
        for (address, work) in works {
            let refusal = failed.get(&address).filter(|refusal| is_lasting(refusal)).cloned();
            if refusal.is_some() || completed.contains_key(&address) {
                self.0.insert(address, Attempt { work, refusal });
            } else if failed.contains_key(&address) {
                self.0.remove(&address);
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_pending<Address, Work>(change: &Change<Address, Work>) -> bool { change.recorded && change.action.is_change() || change.reason == Reason::Unfinished }
