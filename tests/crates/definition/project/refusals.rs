use core::iter;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::Refusal;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[track_caller]
pub fn assert_refused<T>(outcome: Result<T, NEVec<Refusal>>, want: &[&str], context: &str) {
    let refusals = outcome.map_or_else(Vec::from, |_| Vec::new());
    let found = refusals.iter().map(|refusal| iter::once(&refusal.at).chain(&refusal.related).join(" <- ")).sorted_unstable().collect::<Vec<_>>();
    assert_eq!(found, want.iter().copied().sorted_unstable().collect::<Vec<_>>(), "{context}\n{}", refusals.iter().format("\n"));
}
