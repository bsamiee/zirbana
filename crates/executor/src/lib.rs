//! Apply: carries out a plan through drivers, looks up procedures.

use core::num::NonZero;

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_planner::docker::{Change, Steps};

/// Carries out the steps of a plan of `local` in their order through the driver's `changed`, at most `bound` changes of one step at once, each
/// change of a step run to its end.
///
/// A step that fails ends the apply with every failure of each of its changes, so no later step runs over what it left undone.
pub async fn applied<E>(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>> {
    let Steps { prepared, wanted, pooled, cleared } = steps;
    for step in [prepared, wanted, pooled, cleared] {
        let failed = stream::iter(step).map(|change| changed(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    }
    Ok(())
}
