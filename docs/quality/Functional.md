# [FUNCTIONAL]

Pass the information a decision needs as values. I/O, clocks and randomness belong to the operation that acquires the information or acts on the result.

## [01]-[TRANSITIONS]

- Compute a transition from current state, input and observations alone
- Return the next decision or requested effect as a value. Execute it in the branch that establishes its prerequisites
- Give each outcome a case with its own data, and match the enums this repository owns exhaustively
- Keep identity when a representation changes. Keep the state or progress a failed transition needs for its retry
- Write results as expressions. Bind a shared calculation once and defer effects until their branch runs

[`WorkerState::step`](../../crates/messaging/jobs/worker/state_machine.rs) takes an event and the time. Each leased job has one `Handler` and one `Record` at the store. The step answers handlers over channels that never wait, and returns the requests to the store with a `ControlFlow` value for completion or the next wake. The [driver](../../crates/messaging/jobs/worker/driver.rs) releases the state lock before it sends them and supplies each reply to the next step.

Use the monotonic clock (`Instant`) for deadlines. Schedules and timestamps use wall time (`Timestamp`).

## [02]-[DECISIONS]

Derive each decision where its inputs first meet. Pass the result to later steps. A lookup can return the selected entry, a parser can return the mode with its parameters and a scheduler can return the work to run.

- Remove `if`, `else` and ternaries wherever a type, library operation or derived value already expresses the choice
- Match distinct outcomes once. A boolean match or a temporary option that only selects between expressions keeps the same branch
- Pass the varying argument to a shared operation. Choose a strategy once when it applies to every item
- Keep fixed protocol values with their definition. Take policy from the caller and derive dependent values from that choice

## [03]-[TRAVERSAL]

Use [Functional Rust](../functional/Rust.md) for states, stored values, transitions, concurrency and failure.

- Use the collection operation that produces the result. Reserve a fold for a recurrence that needs the previous result
- Compute a plan in dependency order. Use a worklist for graphs of unbounded depth
- Memoize shared nodes by identity and the inputs that affect the answer, including the environment when it selects a different resource
- Break ties among equally ranked candidates with a stable identity. Preserve reduction order when rounding affects the answer
- Keep the identity of each resource through concurrent operations so a late result still names the request it answers

## [04]-[FAILURES]

- Stop dependent work at the first missing prerequisite. Preserve completed changes and distinguish skipped work from failed requests
- Partition independent results by outcome when the caller needs every failure. Keep the original input position for diagnostics
- Choose checked, saturating or wrapping arithmetic by what an overflow of the quantity means

[Outcomes](API.md#03-outcomes) says when to stop at the first failure and when to continue.
