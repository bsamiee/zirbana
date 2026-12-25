use std::collections::BTreeMap;

use zirbana::reference::{Id, Kind};

use crate::errors::PlacementConflict;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub on: BTreeMap<Id<{ Kind::Machine }>, usize>,
    pub passed: BTreeMap<Id<{ Kind::Machine }>, Passed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Passed {
    Refused(PlacementConflict),
    Equal,
}
