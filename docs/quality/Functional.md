# [FUNCTIONAL]

Pass the information a decision needs as values. I/O, clocks and randomness belong to the operation that acquires the information or acts on the result.

## [01]-[TRANSITIONS]

- Compute a transition from current state, input and observations alone
- Return the next decision or requested effect as a value. Execute it in the branch that establishes its prerequisites
- Give each outcome a case with its own data, and match the enums this repository owns exhaustively
- Keep identity when a representation changes. Keep the state or progress a failed transition needs for its retry
- Write results as expressions, and bind a repeated calculation once
- Defer work until a branch needs it. `then_some`, `and`, `or` and `unwrap_or` always evaluate their argument, so use the closure form for effects

`WorkerState::step` in [`state_machine.rs`](../../crates/messaging/jobs/worker/state_machine.rs) takes an `Input`, both clock readings and whether it can deliver an event. It returns `Command` values with the next wake or the end, and each held job is in one `Stage`. The loop in [`driver.rs`](../../crates/messaging/jobs/worker/driver.rs) alone waits, calls the store and passes each answer to the next step.

Use the monotonic clock (`Instant`) for deadlines, so that a corrected system clock moves none. Schedules and timestamps use wall time (`Timestamp`).

## [02]-[TRAVERSAL]

- Accept `IntoIterator` for one traversal, and a slice when indexed or repeated access matters
- Build a collection with `collect` or `extend`. Use `fold` for a recurrence, and `try_fold` when a result ends it
- Return `ControlFlow` when a traversal can end early with success
- Select one candidate in one pass with `min_by_key` or `max_by_key`. Add a stable identity to the key when order affects the result
- Update a map through one entry lookup. Walk a graph of unbounded depth with a worklist in place of recursion
- Decide over a graph in dependency order. Memoize a shared node by its identity, with the query inputs when they change its result
- Keep the order of a reduction when ties or rounding depend on it

## [03]-[FAILURES]

- Carry absence and failure through one transformation with `transpose`. `flatten` on an iterator of `Result` values discards the errors
- Use `?` for dependent steps. Collect into a `Result` to stop at the first failure, or attach each item's identity and partition the results
- Choose checked, saturating or wrapping arithmetic by what an overflow of the quantity means

[Outcomes](API.md#02-outcomes) says when to stop at the first failure and when to continue.
