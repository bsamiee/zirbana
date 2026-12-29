# [FUNCTIONAL_CSHARP]

Handlers can run again after losing a lease. Keep the decision a handler makes from a message separate from the work it asks a database or supplier to do. [Functional design](../quality/Functional.md) gives the general rule. [C# and .NET](../dotnet/DotNet.md) covers the language and runtime behavior behind it.

## [01]-[VALUES]

Use a record for facts that belong together. Give alternatives their own cases when they prove different facts. [`EffectOutcome<TResult>`](../../sdks/dotnet/Zirbana.Engine/Job.cs) lets a supplier report an applied request with a result, an absent request or an unknown outcome. Only an applied request has a result. Both an applied and an unknown request can have a receipt.

- Put a choice on the type that owns it. `InitialPosition.At(position)` keeps the range rule with the other ways to start a stream
- Use `init` for independent options. A change through `with` must leave every combination of public values valid
- Construct interdependent values together and expose read-only properties
- Keep a unit attached to a quantity. Accept a `TimeSpan` for a delay and convert it to protocol units once when writing the request
- Keep a timestamp and a duration distinct. `DateTimeOffset` can record when a job arrived, even after the process that received it exits

Pass the observation into the calculation. A worker can compare `now - job.Enqueued` with a caller's age limit. Read `now` once for all decisions about the same instant. For elapsed time within a process, take both readings from the same [`TimeProvider`](https://learn.microsoft.com/en-us/dotnet/api/system.timeprovider) with `GetTimestamp` and `GetElapsedTime`.

## [02]-[DECISIONS]

Match a case where its data changes the answer. For example, a caller can need the handle of an accepted deployment even when the call that started it failed.

```csharp
using Zirbana.Operations;

static RunHandle? AcceptedRun(OperationResult<ApplyReport> reply) =>
    reply switch
    {
        OperationResultCompleted<ApplyReport> { Result: ApplyReportReceipt receipt } => receipt.Value,
        OperationResultCompleted<ApplyReport> => null,
        OperationResultFailed<ApplyReport> failed => failed.Failure.Run,
    };
```

`AcceptedRun` extracts only the handle. Keep `reply` for diagnostics, partial work and completed reports. A missing handle says nothing about success. [Run results](../design/releases.md#031-results) also distinguish a failed follow request from a completed follow that reports a failed run.

- Use `is` for a predicate. Bind the value a decision needs in the same pattern that identifies its case
- Match the most specific property pattern before a broader case. Use `when` for a further condition on bound values
- Match a tuple when the action depends on a combination of observations. All elements evaluate before the first arm
- Keep property getters and guards free of effects. Start work inside the chosen arm so other cases leave it undone
- Use `??` when absence selects a fallback. An ordinary method argument runs even when the method ignores it
- When every case needs the same next operation, select its input once and apply the operation after the `switch`

For independent keys, accumulate the individual failures. [`Resource<T>.Read`](../../crates/definition/configuration/csharp/Reading.cs) gives all parsers in a read the same `Variables` instance. `Resources.Db.Read()` reports faults for the database alone. [`Resources.Load()`](../../crates/definition/configuration/csharp.rs) calls each resource's `Find` with the same instance so one `ResourceException` reports every missing or malformed value. Keep provisional parser results inside this operation.

## [03]-[FUNCTIONS]

Pass a delegate when work must wait for a decision. A `Task<T>` represents one execution. Awaiting it again observes that same execution.

- Pass a value for an observation and a `Func` for a decision the recipient must make later
- Use `static` lambdas when every input comes from the arguments. A closure captures variables whose values can change before invocation
- Choose a method group when the parameter and result types match. Use a lambda to bind the remaining inputs where they become available
- Return `Task` from asynchronous callbacks, or `Task<T>` when the caller needs an answer. The owner must be able to await failure and completion

For [`StepAsync`](../../sdks/dotnet/Zirbana.Engine/README.md#011-steps), pass `() => quote(job.Payload, cancelled)`. Here `quote` is the app's asynchronous operation. Starting the task before calling `StepAsync` would contact the supplier even when the engine returned a recorded quote.

## [04]-[SEQUENCES]

Choose an operator by the number of results a caller needs and how much input the operation must retain.

| [INDEX] | [RESULT]                          | [LINQ]                   | [COST]                          |
| :-----: | :-------------------------------- | :----------------------- | :------------------------------ |
|  [01]   | One transformed value per input   | `Select`                 | Reads on demand                 |
|  [02]   | Zero or more values per input     | `SelectMany`             | Traverses each inner sequence   |
|  [03]   | Existence or first match          | `Any`, `FirstOrDefault`  | Can stop at the first match     |
|  [04]   | Best candidate by a key           | `MinBy`, `MaxBy`         | One pass                        |
|  [05]   | Count or final value per key      | `CountBy`, `AggregateBy` | Retains one accumulator per key |
|  [06]   | Every member of each group        | `GroupBy`                | Buffers the input               |
|  [07]   | One result from successive states | `Aggregate` with a seed  | Applies the step in input order |

[Deferred queries](https://learn.microsoft.com/en-us/dotnet/csharp/linq/get-started/introduction-to-linq-queries) can repeat work and observe different inputs on each enumeration. Keep a query lazy for one pass. Store its result when a second reader needs the same observations. A source backed by a cursor must finish while the cursor is open.

- Bind a repeated calculation with `let` in a query. The binding lasts for one element in that enumeration
- Keep the original identity alongside each transformed value. Use an explicit comparer for text keys defined by a protocol
- When a default value is a valid result, use `TryGetValue` for a lookup or project a nullable value before `FirstOrDefault`
- With [`AggregateBy`][aggregate], use a seed selector when each key needs its own initial value
- For graph traversal, expand unseen nodes from a worklist. A path back to an ancestor is a cycle, while separate paths can share a descendant

[aggregate]: https://learn.microsoft.com/en-us/dotnet/api/system.linq.enumerable.aggregateby

## [05]-[EFFECTS]

For dependent calls, await the first result before constructing the next request. For independent work, keep each task with its identity until it ends. Passing `items.Select(startAsync)` to `Task.WhenAll` can start one call per item before any finishes. Bound concurrent deliveries with [`WorkerOptions.Slots`](../../sdks/dotnet/Zirbana.Engine/Worker.cs). Work within one delivery shares that slot. Bound any parallel requests it starts at the resource they share.

### [05.1]-[DELIVERIES]

Keep the job, delivery and step distinct. The job survives retries. Each delivery has its own cancellation and outstanding requests. The engine identifies a step by its place in the workflow.

- Pass the handler's cancellation token to the work it starts. The worker's `stopping` token requests a drain across deliveries
- Await that work before returning. A handler that ignores cancellation can outlive its lease and delay worker shutdown
- When a decision must survive a retry, record its inputs or result. Reading the current time again can select another branch on replay
- On failure, keep the original exception and the identity needed to resume. A timeout alone gives no evidence that a write failed

[Workflow recovery](../design/jobs-and-streams.md#05-workflows) determines what a retry can repeat. `job.IdempotencyKey(name)` uses the job ID and name. `StepExternalAsync` supplies its own key for each occurrence. Pass that key to the supplier and use it for lookup even without a receipt. Preserve `Key` and `Receipt` from `EffectUnknownException` when the outcome remains uncertain.

Both supplier callbacks return `Task<EffectOutcome<TResult>>`. Return `Absent` only from lookup when the supplier confirms another dispatch is safe. During a drain the worker can record a confirmed result and leaves a new dispatch for another attempt. Put follow-up work after the step so it runs even when the engine returns a saved result.

For `SendAsync`, the app owns the transaction. To commit a send with app writes, pass the connection with that transaction already open. Without a transaction, the send commits independently.

For `StepInTransactionAsync` and `CompleteInTransactionAsync`, the worker owns the transaction. Pass an open, idle connection to the job database and use the transaction supplied to the callback. Reserve `CompleteInTransactionAsync` for the final writes that must commit with job completion. A rollback leaves external requests in place. After a lost commit reply, keep `Job` and `Delivery` from `CommitUnknownException` together until the outcome is known.

### [05.2]-[RESOURCE_LIFETIMES]

Keep ownership of a resource from the moment you open it until another owner accepts it. [`FixtureAsync`](../../sdks/dotnet/Zirbana.Engine/Fixture.cs) opens a process, requests a database and reads its connection. A failed acquisition ends the session. Success transfers the session to `Fixture`. Declare the fixture before its connection with `await using` so the connection closes first.

Keep critical sections short. Under contention, [`AddOrUpdate`](https://learn.microsoft.com/en-us/dotnet/api/system.collections.concurrent.concurrentdictionary-2.addorupdate) can call its delegate again. Use the delegate to compute the replacement. Perform a nonrepeatable action only after obtaining ownership, outside the delegate.
