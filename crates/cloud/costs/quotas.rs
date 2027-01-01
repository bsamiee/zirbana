use std::collections::{BTreeMap, BTreeSet};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaDemand<Id> {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub is_steady: bool,
    pub required: BTreeMap<Id, u64>,
    pub slots: Vec<Slots<Id>>,
}

impl<Id: Ord> QuotaDemand<Id> {
    pub fn units(&self, is_ordered: impl Fn(&Id) -> bool) -> u64 {
        let required = self.required.iter().filter(|(order, _)| is_ordered(order)).map(|(_, units)| units).sum::<u64>();
        let reserved = self.slots.iter().map(|slots| slots.units * slots.available.min(slots.orders.iter().filter(|order| is_ordered(order)).count() as u64)).sum();
        required.saturating_sub(reserved)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots<Id> {
    pub orders: BTreeSet<Id>,
    pub available: u64,
    pub units: u64,
}
