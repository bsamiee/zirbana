use std::collections::BTreeMap;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn grouped<Key: Ord, Values: IntoIterator, Group: Default + Extend<Values::Item>>(pairs: impl IntoIterator<Item = (Key, Values)>) -> BTreeMap<Key, Group> {
    let mut groups = BTreeMap::<Key, Group>::new();
    for (key, values) in pairs {
        groups.entry(key).or_default().extend(values);
    }
    groups
}
