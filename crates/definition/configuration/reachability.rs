use std::collections::BTreeSet;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reachable<Node: Ord + Copy, Next: IntoIterator<Item = Node>>(roots: impl IntoIterator<Item = Node>, next: impl Fn(Node) -> Next) -> BTreeSet<Node> {
    let (mut reached, mut pending) = (BTreeSet::new(), roots.into_iter().collect::<Vec<_>>());
    while let Some(node) = pending.pop() {
        pending.extend(reached.insert(node).then(|| next(node)).into_iter().flatten());
    }
    reached
}
