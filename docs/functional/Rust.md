# [FUNCTIONAL_RUST]

Write a function as the expression for its answer. A caller should be able to substitute that answer for the call without changing anything else. Pass in observations such as time, file contents and previous state. Keep the reads and writes where the program meets the outside world.

## [01]-[DEPENDENCIES]

Suppose each line contains an optional decimal limit. A missing limit is fine. A malformed limit must keep its error.

```rust
use std::num::{NonZeroU32, ParseIntError};

fn limit(text: Option<&str>) -> Result<Option<NonZeroU32>, ParseIntError> {
    text.map(str::trim).map(str::parse).transpose()
}
```

Read the expression from left to right. Trim a present value. Parse it, including the nonzero constraint. Move the possibility of failure outside the possibility of absence. Calling `ok()` in the middle would silently turn malformed input into a missing value.

| [INDEX] | [DEPENDENCY]                 | [EXPRESSION]                                    | [OUTCOME]                             |
| :-----: | :--------------------------- | :---------------------------------------------- | :------------------------------------ |
|  [01]   | Transform a success          | `value.map(f)`                                  | Preserve the other branch             |
|  [02]   | Continue after success       | `value.and_then(f)` or `let x = value?;`        | Skip dependent work on failure        |
|  [03]   | Parse an optional input      | `input.map(f).transpose()`                      | Separate absence from failure         |
|  [04]   | Require both values          | `left.zip(right).map(f)`                        | Produce a result only when both exist |
|  [05]   | Compute a fallback           | `value.or_else(f)` or `value.unwrap_or_else(f)` | Run only on absence or failure        |
|  [06]   | Collect independent failures | `partition_result()`                            | Keep each error with its origin       |

Use a binding to name an intermediate result when it clarifies a lifetime, unit or dependency. A function item can replace a closure that only forwards arguments. Use a closure to capture a parameter or defer a call. `first.and(next())` calls `next` even on failure. `first.and_then(|_| next())` calls it only on success.

## [02]-[SELECTION]

```rust
fn best_fit(required: u64, available: &[(u32, u64)]) -> Option<u32> {
    available.iter()
        .filter(|&&(_, free)| free >= required)
        .min_by_key(|&&(id, free)| (free, id))
        .map(|&(id, _)| id)
}
```

`filter` keeps candidates with enough space. `min_by_key` picks the tightest fit, breaking ties by ID. Changing the ranking changes one expression. The iterator needs no sorted list.

- Use a predicate directly for a yes or no answer. Use `then_some` for an already available value and `then` for deferred work
- Match a tuple when its inputs decide one outcome together. Each element evaluates before the match, even when an arm ignores it
- Independent optional steps compose in order as `[read, transform, write].into_iter().flatten()` when each holds the same type
- Pass data to vary a calculation and a function to vary behavior. Use an enum for alternatives the caller must distinguish
- Keep one meaning per transformation. A chain of `map` calls that assigns to captured variables is a loop with its control flow hidden

## [03]-[ITERATION]

To parse a whole file and report every bad line, attach the position before partitioning.

```rust
use itertools::Itertools;
use std::num::ParseIntError;

fn weights(text: &str) -> (Vec<u64>, Vec<(usize, ParseIntError)>) {
    text.lines().enumerate()
        .map(|(index, line)| line.trim().parse().map_err(|error| (index + 1, error)))
        .partition_result()
}
```

When the next step depends on every earlier step, the stopping rule changes. A checked total can stop as soon as an addition overflows.

```rust
fn total(weights: impl IntoIterator<Item = u64>) -> Option<u64> {
    weights.into_iter().try_fold(0, u64::checked_add)
}
```

- `find_map`, `any` and `all` stop as soon as the answer is known. An iterator adaptor is lazy. Its consumer determines which calls actually happen
- `filter_map` skips inputs and `flat_map` expands them. Flattening an iterator of results discards its errors
- Use `sum`, `min_by_key`, `partition`, `collect` or a grouping operation for a reduction they express
- Reserve `fold` for a recurrence where each step computes the next accumulator from its previous value
- `successors` generates values from a seed. `scan` can emit an answer different from its internal state
- Returning `None` from a `scan` step ends ordinary consumption. Return `Some(None)` and flatten to skip one item
- Index repeated joins by key. Decide how duplicate keys combine and borrow keys that outlive the index. Use a set for repeated membership tests

## [04]-[EFFECTS]

Compute changes from current and desired values. Keep reads and writes together so their order, failure and cancellation stay visible.

```rust
use std::{io, path::Path};

fn changed(path: &Path, desired: &[u8]) -> io::Result<bool> {
    std::fs::read(path).map(|current| current != desired)
}
```

`changed` propagates read errors. Callers that create missing files can match `ErrorKind::NotFound` at the read boundary and leave every other failure intact.

Join independent futures when each must reach its own outcome. Use an early-returning join when dropping the remaining futures is valid. Keep effects in sequence when one depends on another's success. For a stream of independent operations, choose a concurrency bound from the resource being used and retain each input's identity through completion. Ordered consumption, concurrent execution and short-circuiting are separate choices. An external effect can survive the future that started it.
