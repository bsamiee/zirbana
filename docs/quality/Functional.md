# [FUNCTIONAL]

Pass the information a decision needs as values. Put I/O in the operation that acquires the information or acts on the result.

## [01]-[TRANSITIONS]

- Compute a transition from current state, input and observations. Keep clocks, randomness and requests at the boundary that supplies them
- Represent each available outcome with its own data. Match owned cases exhaustively and give independent choices separate fields
- Keep identity through a change in representation. Preserve the state or progress needed to retry a fallible transition
- Return the next decision or requested effect as a value. Execute it in the same branch that establishes its prerequisites
- Return results as expressions. Bind repeated calculations once and defer work until a branch needs it

`WorkerState::step` takes an event and both clock readings, and returns commands with the next wake or the end. Each held job has one stage. The worker driver waits, calls the store and feeds responses back. Deadline arithmetic uses a monotonic clock. Schedules and timestamps use wall time. [Worker driver](../../crates/messaging/jobs/worker/driver.rs)

## [02]-[TRAVERSAL]

- Accept `IntoIterator` for one traversal and a slice when indexed or repeated access matters. Borrow stable storage and own results that outlive it
- Use `collect` or `extend` to build collections. Use `fold` for a recurrence and `try_fold` when a result should stop it
- Traverse the representation that supplies the answer. Use an entry lookup for an update and a stack-safe worklist for a graph of unbounded depth
- Select a single candidate in one pass with `min_by_key` or `max_by_key`. Supply a stable identity as the tie-breaker when order affects the result
- Use `ControlFlow` when a traversal can stop successfully with a result. Remember that resuming a cursor starts after the item that stopped it
- Use dependency order for graph decisions. Memoize shared nodes by identity and query inputs when a repeated visit would recompute the same result
- Regroup associative reductions and permute commutative ones. Preserve order when ties or rounding depend on it

## [03]-[FAILURES]

- Use `transpose` to carry absence and failure through the same transformation. Flattening an iterator of `Result` values discards errors
- Use `?` for dependent steps. Collect a `Result` to stop a traversal at its first failure or partition results after attaching each item's identity
- Use deferred branches for operations with effects or expensive arguments. `then_some`, `and`, `or` and `unwrap_or` evaluate their arguments eagerly
- Choose arithmetic that matches the quantity's range and failure semantics. Keep an unavailable capacity or price distinct from zero
- Treat a missing path as absence where the operation allows it. Carry other I/O failures with the affected path

[Iterator operations](https://doc.rust-lang.org/nightly/std/iter/trait.Iterator.html) · [Early exit with `ControlFlow`](https://doc.rust-lang.org/nightly/std/ops/enum.ControlFlow.html) · [Optional values](https://doc.rust-lang.org/nightly/std/option/enum.Option.html) · [Results](https://doc.rust-lang.org/nightly/std/result/enum.Result.html)
