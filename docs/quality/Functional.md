# [FUNCTIONAL_RUST]

Describe the value the caller needs and the information required to compute it. Pass observations into the calculation. Let the owner of a resource decide when to read, write, wait and release it.

## [01]-[SHAPES]

Choose a shape by the values it admits and the operations callers perform.

- Records combine independent facts. Payload enums associate each alternative with the data valid in that state
- Use a boolean for an independent yes or no. Combine a flag and its dependent payload into `Option<T>` when the flag means presence
- Reuse the native quantity, index, collection or validated scalar when it expresses the entire rule. A new type should enforce another distinction
- Distinguish incompatible identities with a typed key. When only one field changes across stages, parameterize that field and share the record
- Parse wire names once. Match typed inputs and derive display or serialization at the boundary that needs text
- Decide how a scalar, collection or record combines with an earlier value. Absence, replacement and deletion may require separate cases

## [02]-[FUNCTIONS]

Express ownership in the signature. Read through a borrow, consume an input to reuse its storage and return a view when the owner already outlives it.

- Use `FnOnce` for a continuation called at most once, `FnMut` for a stateful visitor and `Fn` for shared access to a callable
- Take a closure for one decision. Use a trait for related operations that must agree on a representation
- Let a prepared value own the shared work. A query can borrow it and supply its own output buffer, visitor or stopping rule
- Accept `IntoIterator` for one pass and a slice when the calculation needs indexed access or repeated traversal
- Select an algorithm once before the traversal. Bind shared work once or use `LazyCell` when a branch may skip an expensive calculation
- Return `impl Iterator` for lazy sequences and `impl Display` for rendering. Capture only the required borrows with `use<..>`
- Keep the original state on failure by borrowing it through the fallible step. Consume the old state when a transition always succeeds

## [03]-[BRANCHING]

Match the information that decides an outcome. A slice pattern binds the available elements, an ordering names a comparison and a tuple can describe a transition.

```rust
use std::collections::btree_map::Entry;
use std::sync::Weak;

fn retire<K, T>(slot: Entry<'_, K, Weak<T>>, finished: &Weak<T>) -> Option<Weak<T>>
where K: Ord {
    match slot {
        Entry::Occupied(entry) if Weak::ptr_eq(entry.get(), finished) => Some(entry.remove()),
        _ => None,
    }
}
```

Capture the allocation's identity before awaiting. Compare and remove under one write guard so a late completion leaves a replacement at the same key intact.

- Match owned variants exhaustively so extending the model identifies the decisions that need to change
- Use the predicate itself for a truth value, `then` for a deferred optional value and `bool::ok_or` for a failed requirement
- Tuples evaluate every component before matching. Put a destructive read or dependent calculation in the arm that needs it
- `then_some`, `and`, `or` and `unwrap_or` evaluate arguments eagerly. Their closure forms defer work until selected
- Keep effects in the chosen branch. An array of calls performs every effect before iteration begins

## [04]-[ITERATION]

```rust
fn best_fit(required: u64, available: &[(u32, u64)]) -> Option<u32> {
    available.iter()
        .filter(|&&(_, free)| free >= required)
        .min_by_key(|&&(id, free)| (free, id))
        .map(|&(id, _)| id)
}
```

This selection needs one pass and no sorted intermediate. Ranking by `(free, id)` also fixes the result for equal capacities.

| [INDEX] | [QUESTION]                      | [OPERATION]                                               |
| :-----: | :------------------------------ | :-------------------------------------------------------- |
|  [01]   | Which result decides the answer | `find_map`, `any`, `all` or `try_fold` with `ControlFlow` |
|  [02]   | Which values are adjacent       | `array_windows`, `chunk_by` or `split_inclusive`          |
|  [03]   | Which result belongs to a key   | `into_grouping_map_by` and a reduction per key            |
|  [04]   | Which states follow a seed      | `successors` for the state or `scan` for derived output   |
|  [05]   | Which nodes are reachable       | Graph walker and visit map                                |
|  [06]   | Which total can fail            | `weights.into_iter().try_fold(0_u64, u64::checked_add)`   |

- Reserve `fold` for a recurrence. Filling a collection by pushing into a mutable accumulator belongs to `collect` or `extend`
- Returning `None` from `scan` stops ordinary consumption. Use `Some(None)` and flatten to skip a value while keeping the walk alive
- For unbounded depth, use a worklist or stack-safe representation. Account for recursion in cloning and destruction too
- Parallel reductions can change rounding and tie order. Define the order a caller needs before choosing the reduction

## [05]-[FAILURE]

```rust
use std::num::{NonZeroU32, ParseIntError};

fn limit(text: Option<&str>) -> Result<Option<NonZeroU32>, ParseIntError> {
    text.map(str::trim).map(str::parse).transpose()
}
```

`transpose` preserves the difference between an omitted limit and an invalid one. Use `?` for dependent work. Attach identity before collecting independent failures.

```rust
use itertools::Itertools;
use std::num::ParseIntError;

fn weights(text: &str) -> (Vec<u64>, Vec<(usize, ParseIntError)>) {
    text.lines().enumerate()
        .map(|(index, line)| line.trim().parse().map_err(|error| (index + 1, error)))
        .partition_result()
}
```

- `flatten` over results drops errors. Use `collect::<Result<_, _>>()` to stop on the first failure or `partition_result` to retain all outcomes
- Propagate the original error when it explains the operation. Add typed context only where the caller needs a path, position or recovery choice
- `thiserror` treats `#[from]` as a source. Derive `From` separately for a group of failures. `Error::source` names one cause
- Match `ErrorKind::NotFound` at the file boundary when absence is valid. Preserve permission, encoding and transport failures

## [06]-[EFFECTS]

Compute the next state and requested work from the current state, input and supplied time. The caller performs the work and feeds its outcome back into the transition.

- Keep dependent operations in sequence. `gate.map(effect).transpose()?` and `OptionFuture::from(gate.map(effect)).await` defer optional effects
- Join independent futures when each outcome matters. Short-circuit a join only when dropping outstanding futures leaves valid state
- Tie concurrency to the scarce resource. Bound bytes in flight when items vary in size and hold each permit until its payload is released
- `buffered` preserves input order. `buffer_unordered` releases completed results as they arrive, so carry the original key through each future
- Dropping a future may leave a child process, remote operation or blocking task running. Assign an owner for cancellation, draining and cleanup

## [07]-[DENSITY]

Measure costs at the caller's input sizes, including construction and retained storage.

- Index each layout once. Map sparse identifiers to dense slots and keep the original identity for results. State which duplicate wins
- Reuse a plan while its inputs hold. A new right-hand side can reuse a factor, new coefficients can reuse the sparsity pattern
- Borrowed slices and drained buffers can retain large allocations. Copy a small survivor that will outlive the rest
- Borrow unescaped strings from stable input. Use an owned fallback for escape processing or streamed input
- `size_hint` describes remaining items. The collector decides how much to reserve. Reuse bounded scratch across repeated transforms
- Keep caches with the traversal, compilation or session that owns their inputs. Include every input that changes the answer in the key
- Compare elapsed time, allocations and retained bytes separately. Fewer allocations alone establish no speedup

## [08]-[SMELLS]

| [INDEX] | [FOUND]                                       | [REBUILD]                                                    |
| :-----: | :-------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Parsed value turned back into a dispatch name | Match its variant, symbol or typed identifier                |
|  [02]   | Lookup after a membership test                | Use the returned entry, value or iterator item once          |
|  [03]   | Enum wrapping a dependency's identical cases  | Use the dependency's type through the public operation       |
|  [04]   | New collection at every accumulation step     | Use a reduction, one destination or a reusable writer        |
|  [05]   | Repeated parsing for diagnostic context       | Keep source positions during the original decode             |
|  [06]   | Closure mutating a captured result            | Return the result through the traversal's stopping operation |
|  [07]   | State transition reading the host clock       | Pass the observation from the owner of the clock             |
