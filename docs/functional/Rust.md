# [FUNCTIONAL_RUST]

Compute the result from the facts supplied to the function. Pass in time, host state and other observations as values. A transition can return the next state and the work it requests. The caller performs that work and supplies its outcome to the next transition.

Use [functional programming](../quality/Functional.md) for worker transitions and plans, and [Rust program design](../rust/Rust.md) for resource lifetimes and execution.

## [01]-[INPUTS]

Give each calculation the input whose form already expresses its preconditions. Construct that input at the first point with enough information to establish them.

- Combine independent facts in a record and store each exclusive alternative with its own data in an enum
- Use a boolean for an independent yes-or-no value. Use `Option<T>` when the decision is whether a value exists
- Take the dependency's type when it already expresses the invariant. Parse names once and carry the typed value through the calculation
- Carry a key through a projection when callers need the identity of a result. Give unrelated key domains distinct types
- Parameterize the field that changes across stages when the rest of a record is shared
- Borrow the input when the caller needs it on failure. When the operation must own it, return it with the error

Return an empty collection when all consumers treat absence and emptiness alike. A layered setting may need to distinguish inheritance, clearing and replacement even though the resolved result is optional.

```rust
use std::collections::BTreeMap;

fn setting<'a, K: Ord, V>(layers: &'a [BTreeMap<K, Option<V>>], key: &K) -> Option<&'a V> {
    layers.iter().rev().find_map(|layer| layer.get(key)).and_then(Option::as_ref)
}
```

Apply layers from lowest to highest priority. Read them in reverse and stop at the first layer containing the key. An absent key inherits. A present key holding `None` clears the setting. Moving `and_then` inside `find_map` would skip that explicit clear and revive an older value.

## [02]-[SELECTION]

Look for the operation the cases are implementing. When arms differ only by parameters to one calculation, supply those parameters directly and run the calculation once. When values take effect at specific times and stay active until the next change, store the changes in an ordered map. Look up the last key at or before the requested time.

```rust
#![feature(btree_cursors)]

use std::collections::BTreeMap;
use std::ops::Bound::Included;
use std::time::Duration;

fn effective_at<T>(changes: &BTreeMap<Duration, T>, at: Duration) -> Option<(&Duration, &T)> {
    changes.upper_bound(Included(&at)).peek_prev()
}
```

Using an included upper bound places the cursor after an exact match, so `peek_prev` selects the new value at its change time. A time before the first change yields `None`. The returned key identifies the change that supplied the value. Each map key holds one change, and `insert` replaces a change at the same time. Use explicit intervals when gaps are meaningful.

- Use one lookup that returns the entry or value the caller will read. Use a set when membership is the whole answer
- Express ordering, bounds and distance with library operations. Define tie order and overflow behavior where callers depend on them
- Bind the needed values with a slice pattern when shape affects the result. Use an exhaustive `match` for alternatives with distinct behavior
- Match a tuple when the inputs jointly decide the outcome and every operand belongs in the calculation. Evaluate dependent work in the selected arm

## [03]-[COMPOSITION]

Bind a shared intermediate once. Keep a single-use expression at its reader when moving it preserves evaluation order and borrow scope. Accept one callable for a varying operation and use a trait when related operations must agree on a representation.

- Borrow a prepared input across queries. Select an algorithm before traversing when it applies to the whole input
- Accept `IntoIterator` for one pass and a slice when the operation needs indexing or repeated traversal
- Keep callbacks pure by design. `Fn` describes how callers borrow the closure and permits I/O and interior mutation
- Return a view when the owner outlives the result. Return a lazy iterator or `impl Display` when the caller chooses when to consume or render it
- Use closure-taking adapters when work belongs only to the selected case. `then_some`, `and`, `or` and `unwrap_or` evaluate their arguments eagerly

## [04]-[TRAVERSAL]

Choose a traversal by what its caller needs back and when the answer is determined. `min_by_key` selects an item in one pass and keeps the first equal minimum. Add a tie-breaker to the key when a domain rule determines the winner.

Calculate interval counts from samples in increasing timestamp order. Each sample counts events before its timestamp. Subtracting successive counts gives the count for their half-open interval.

```rust
use std::ops::Range;
use std::time::Duration;

fn interval_counts(
    samples: &[(Duration, u64)],
) -> impl Iterator<Item = (Range<Duration>, Option<u64>)> {
    samples.array_windows().map(|&[(start, previous), (end, current)]| {
        (start..end, current.checked_sub(previous))
    })
}
```

`array_windows` supplies complete pairs and yields an empty stream for empty input or a single sample. A decrease leaves the interval in the output with an unknown count. A counter that can reset without a visible decrease needs a reset marker in the input.

- Use `find_map` for the first produced value. Use `try_fold` with `ControlFlow` to distinguish early success from full traversal
- Build a collection with `collect` or grow one with `extend`. Use `fold` for a recurrence whose next state depends on the previous state
- Use `chunk_by` for adjacent runs. Reduce per key when equal keys in separate runs must contribute to one summary
- Use `successors` when each state determines the next
- In `scan`, return `None` to stop a traversal or `Some(None)` to mark a missing item. Flatten only when positions can be discarded
- Define whether partitioning can change rounding, tie order or overflow before parallelizing a reduction
- Use a worklist for unbounded depth. Account for recursive cloning and destruction of the representation too

## [05]-[FAILURE]

Preserve the difference between an omitted value and a malformed one. The option below describes whether a limit was supplied. The result describes whether the supplied input parsed as a nonzero limit.

```rust
use std::num::{NonZeroU32, ParseIntError};

fn limit(text: Option<&str>) -> Result<Option<NonZeroU32>, ParseIntError> {
    text.map(|text| text.trim().parse()).transpose()
}
```

- Use `?` when downstream work needs the successful value. Use `try_fold` with `checked_add` when an overflowing total ends the calculation
- Use `collect::<Result<_, _>>()` for the first failure. Attach the input key or position during decoding when independent failures all matter
- Flattening a sequence of results drops errors because `Err` contributes zero items
- Preserve the original error. Add typed context when the caller needs a path, position or recovery choice
- Translate a missing resource to absence at the boundary where absence is valid. Keep unrelated failures in the result

## [06]-[COST]

- Build an index when repeated queries reuse it. Preserve original keys when dense positions make traversal cheaper
- Reuse a prepared result while its inputs hold. A plan can reuse a dependency order across changes that preserve every node and dependency
- Keep a cache with the operation that owns its inputs and include every input that changes the answer in its key
- Borrow unchanged data from stable input. Copy a small survivor when its borrow would keep a large owner alive longer than the caller needs
- Measure construction time, query time, allocations and retained storage separately at the caller's input sizes

Use [Rust benchmarks](../benchmarks/rust.md) for workloads and timing.
