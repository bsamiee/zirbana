use core::fmt::{self, Debug, Display};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use petgraph::algo::{has_path_connecting, tarjan_scc};
use petgraph::stable_graph::{NodeIndex, StableDiGraph};
use petgraph::visit::{Dfs, IntoNeighbors, Reversed, Visitable, Walker};
use serde::{Deserialize, Serialize};

use crate::change::{Action, Change, Cost, Input, Key, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    try_from = "Vec<Change<Address>>",
    into = "Vec<Change<Address>>",
    bound(serialize = "Address: Clone + Ord + Serialize", deserialize = "Address: Clone + Debug + Display + Ord + Deserialize<'de>")
)]
pub struct Graph<Address> {
    pub(crate) changes: StableDiGraph<Change<Address>, ()>,
    pub(crate) order: Vec<NodeIndex>,
}

#[derive(Debug, Clone)]
pub struct Selection<Address> {
    pub graph: Graph<Address>,
    pub affected: BTreeSet<Key<Address>>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Invalid<Address> {
    #[error("{0} is listed twice")]
    Repeated(Key<Address>),
    #[error("{change} needs {needs}, which is not in the graph")]
    Missing { change: Key<Address>, needs: Key<Address> },
    #[error("input `{input}` of {change} expects `{name}` as {type}, which {producer} does not produce")]
    Output { change: Key<Address>, input: String, producer: Key<Address>, name: String, r#type: String },
    #[error("{first} and {second} change the same address in no declared order")]
    Unordered { first: Key<Address>, second: Key<Address> },
    #[error("{removed} cannot be removed while {consumer} depends on it")]
    Stranded { removed: Address, consumer: Address },
    #[error("changes wait on each other: {}", _0.iter().map(|members| members.iter().join(", ")).join("; "))]
    Cycles(Vec<BTreeSet<Key<Address>>>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Debug + Display + Ord> Graph<Address> {
    pub fn new(changes: impl IntoIterator<Item = Change<Address>>) -> Result<Self, Invalid<Address>> {
        let known = changes.into_iter().try_fold(BTreeMap::new(), |mut known, change| match known.try_insert(change.key(), change) {
            Ok(_) => Ok(known),
            Err(repeated) => Err(Invalid::Repeated(repeated.value.key())),
        })?;
        let mut graph = StableDiGraph::with_capacity(known.len(), 0);
        let nodes = known.into_iter().map(|(key, change)| (key, graph.add_node(change))).collect::<BTreeMap<_, _>>();
        let edges = nodes.values().flat_map(|&node| graph[node].needs().into_iter().map(move |needs| (node, needs)));
        let edges = edges
            .map(|(node, needs)| nodes.get(needs).map(|&needed| (node, needed)).ok_or_else(|| Invalid::Missing { change: graph[node].key(), needs: needs.clone() }))
            .collect::<Result<Vec<_>, _>>()?;
        nodes.values().map(|&node| &graph[node]).try_for_each(|change| {
            change.inputs.iter().try_for_each(|(input, value)| match value {
                Input::Output { producer, name, r#type } if nodes.get(producer).and_then(|&node| graph[node].outputs.get(name)).is_none_or(|output| output.r#type != *r#type) =>
                    Err(Invalid::Output { change: change.key(), input: input.clone(), producer: producer.clone(), name: name.clone(), r#type: r#type.to_string() }),
                Input::Output { .. } | Input::Known(_) => Ok(()),
            })
        })?;
        edges.into_iter().for_each(|(node, needed)| _ = graph.add_edge(node, needed, ()));
        let components = tarjan_scc(&graph);
        let cycles = components.iter().filter(|members| members.len() > 1 || members.iter().any(|&node| graph.contains_edge(node, node)));
        let cycles = cycles.map(|members| members.iter().map(|&node| graph[node].key()).collect()).collect::<Vec<_>>();
        cycles.is_empty().ok_or(Invalid::Cycles(cycles))?;
        let order = components.into_iter().flatten().collect::<Vec<_>>();
        let mut successive = order.iter().copied().sorted_by_key(|&node| &graph[node].address).tuple_windows();
        let unordered = successive.find(|&(earlier, later)| graph[earlier].address == graph[later].address && !has_path_connecting(&graph, later, earlier, None));
        unordered.map_or(Ok(()), |(first, second)| Err(Invalid::Unordered { first: graph[first].key(), second: graph[second].key() }))?;
        Ok(Self { changes: graph, order })
    }

    #[must_use]
    pub fn select(&self, chosen: impl Fn(&Change<Address>) -> bool) -> Selection<Address> {
        let included = reached(&self.changes, self.order.iter().copied().filter(|&node| chosen(&self.changes[node])));
        let consumers = reached(Reversed(&self.changes), included.iter().copied());
        let mut changes = self.changes.clone();
        changes.retain_nodes(|_, node| included.contains(&node));
        let order = self.order.iter().copied().filter(|node| included.contains(node)).collect();
        Selection { graph: Self { changes, order }, affected: (&consumers - &included).into_iter().map(|node| self.changes[node].key()).collect() }
    }
}

impl<Address> Graph<Address> {
    pub fn changes(&self) -> impl DoubleEndedIterator<Item = &Change<Address>> { self.order.iter().map(|&node| &self.changes[node]) }

    #[must_use]
    pub fn cost(&self) -> Cost { self.changes().map(|change| &change.cost).sum() }
}

impl<Address: Clone + Debug + Display + Ord> TryFrom<Vec<Change<Address>>> for Graph<Address> {
    type Error = Invalid<Address>;

    fn try_from(changes: Vec<Change<Address>>) -> Result<Self, Self::Error> { Self::new(changes) }
}

impl<Address: Clone> From<Graph<Address>> for Vec<Change<Address>> {
    fn from(graph: Graph<Address>) -> Self { graph.changes().cloned().collect() }
}

impl<Address: Display> Display for Graph<Address> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.changes().try_for_each(|change| write!(out, "{change}"))?;
        writeln!(out, "total cost: {}", self.cost())
    }
}

pub fn removals<Address: Clone + Debug + Display + Ord>(dependencies: &BTreeMap<Address, BTreeSet<Address>>, removed: impl Fn(&Address) -> bool) -> Result<Vec<Change<Address>>, Invalid<Address>> {
    let removal = |address: &Address| {
        let consumers = dependencies.iter().filter(|(_, needs)| needs.contains(address)).map(|(consumer, _)| {
            let stranded = || Invalid::Stranded { removed: address.clone(), consumer: consumer.clone() };
            removed(consumer).then(|| Key { address: consumer.clone(), action: Action::Retire }).ok_or_else(stranded)
        });
        Ok(Change { dependencies: consumers.collect::<Result<_, _>>()?, ..Change::new(address.clone(), Action::Retire, Reason::Undeclared) })
    };
    dependencies.keys().filter(|&address| removed(address)).map(removal).collect()
}

fn reached<G>(graph: G, roots: impl IntoIterator<Item = NodeIndex>) -> BTreeSet<NodeIndex>
where G: IntoNeighbors<NodeId = NodeIndex> + Visitable<NodeId = NodeIndex> {
    Dfs::from_parts(roots.into_iter().collect(), graph.visit_map()).iter(graph).collect()
}
