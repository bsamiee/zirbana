# [FUNCTIONAL_TYPESCRIPT]

Use the SDK's generated types to express the [decisions](../quality/Functional.md) a caller can make. A function that decides whether to follow a run can return a request. The caller that owns the engine decides when to send it.

## [01]-[DECISIONS]

### [01.1]-[OUTCOMES]

This client follows an `apply` receipt automatically only after a completed call. Keep the original reply for diagnostics and recovery. Even a failed call can identify an accepted run. Submitting the request again could start a second one.

```ts
import type { Invocation } from 'zirbana/engine';
import type { ApplyReport, OperationResult } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const followReceipt = (reply: OperationResult<ApplyReport>) =>
    reply.status === 'completed' && reply.result.kind === 'receipt'
        ? ['run follow', reply.result.value] satisfies Invocation
        : undefined;

// --- [EXPORTS] -------------------------------------------------------------------------

export { followReceipt };
```

When `followReceipt` returns a tuple, pass it to `engine.invoke(...request)`. Its handle keeps `environment` and `id` together. For a failed call, inspect `reply.failure.run` and `reply.failure.partial`. Use [`run resume`](../design/releases.md#031-results) when the worker failed to start.

When [`Engine.invoke` rejects](../javascript/JavaScript.md#08-process_streams) with an [`OperationError`](../../sdks/typescript/zirbana/engine.ts), look for a `RunFollowInput` in `error.follow`. For `run follow`, `run cancel` and `run resume`, the SDK starts with the run and cursor from the request, even with progress disabled. For `apply`, it learns the run identity from [progress](#02-progress). Each successful `runEvent` callback advances the cursor. When `error.follow` is present, use `engine.invoke('run follow', error.follow)` to observe the run without repeating the interrupted action.

### [01.2]-[RUN_REPORTS]

`run follow` waits for the run to finish and returns a `RunReport` even when the run failed. Read `result.status.state` for the run's outcome. Narrow `state` to `'failed'` before reading `status.failure.partial`. A cancelled run can have a null failure. Aborting the follow leaves the worker running.

`run cancel` and `run resume` can return the same report type before the run finishes. Only a `'running'` state exposes `status.worker`. Supply a sequence in `after` to include events in either reply. Use zero to start at the beginning.

After processing a page, request another only when the report gives a final sequence beyond the cursor. Zero is a known `end` and means the run recorded no events.

```ts
import type { RunFollowInput, RunReport } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const nextPage = ({ cursor, end, environment, id }: RunReport): RunFollowInput | undefined =>
    end !== null && cursor < end ? { environment, id, after: cursor } : undefined;

// --- [EXPORTS] -------------------------------------------------------------------------

export { nextPage };
```

When `end` is `null`, use `status.state` to decide what to do. For `'queued'`, `'running'` or `'cancelling'`, use `run follow` to wait for completion.

For `'failed'` or `'cancelled'`, a null `end` means the worker could neither save progress nor read the final sequence. Keep the outcome and stop paging until the event pages are readable and their claims have ended. To [read the next stored page](../design/releases.md#03-interruption) without starting another attempt, call `engine.invoke('run follow', { environment, id, after })` for the same run. Set `after` to the last sequence you processed without a gap, or zero if you processed none.

## [02]-[PROGRESS]

To continue following a run after a disconnect, use the last processed `runEvent` from [progress](../../sdks/typescript/zirbana/operations.ts). Derive the entire follow request from that event. A separate handle could pair one run with another run's sequence.

```ts
import type { ProgressRunEvent, RunFollowInput } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const afterEvent = ({ environment, id, sequence }: ProgressRunEvent): RunFollowInput =>
    ({ environment, id, after: sequence });

// --- [EXPORTS] -------------------------------------------------------------------------

export { afterEvent };
```

Preserve the sequence as `number | bigint` across worker attempts. The stream can extend past the report's page. Save the returned input with the event it records. If the call rejects with an abort reason or a callback error, follow from the last input the consumer saved. See [functional JavaScript](JavaScript.md#05-progress) for ordering concurrent writes.

## [03]-[CHOICES_AND_DEFAULTS]

Pass optional fields through unchanged until the operation that defines their defaults. Callers can choose `false`, zero or an empty list deliberately.

- Preserve `after: 0` when a caller explicitly requests the beginning of the event history
- Use `??` when `null` and `undefined` mean the same thing. Use a property test when omission has its own meaning
- Select an override from the declared settings. Let [the builder](../../sdks/typescript/zirbana/definition.ts) preserve their individual types
- Pass `readonly` inputs to a calculation. Copy the records along an edited path and share unchanged records that callers treat as immutable

When a dictionary has no entry for a key, an indexed read can give `undefined`. If the dictionary also stores `undefined`, test membership separately. For choosing a collection and traversing it, use [functional JavaScript](JavaScript.md).

## [04]-[JOBS]

### [04.1]-[HANDLERS]

Pass a generated receiver directly to [`work`](../../sdks/typescript/zirbana/jobs.ts) so the handler gets the declared message type. A broad annotation such as `QueueReceiver` replaces the specific type with the default `Payload`. Older stored messages can still differ from the current declaration.

Handlers complete a delivery by returning without a value. Return an `Outcome` to request a retry after a temporary failure or mark a job the worker cannot finish as failed. Throwing an error requests another attempt under the retry policy.

Start the effect inside the callback to `job.step`. If you call the supplier before entering the step, the request goes out even when the worker already has a recorded answer.

### [04.2]-[SUPPLIER_REPLIES]

Workers can lose the reply after a supplier accepts a request. Before sending it again, look up the request by key. In this example, the supplier returns a reference for a confirmed charge or a receipt for a pending charge. Only a reply of `'absent'` confirms that the worker can safely send the request again.

```ts
import type { EffectOutcome } from 'zirbana/jobs';

// --- [TYPES] ---------------------------------------------------------------------------

type Observation =
    | { readonly state: 'charged'; readonly reference: string }
    | { readonly state: 'pending'; readonly receipt: string }
    | { readonly state: 'absent' };

// --- [OPERATIONS] ----------------------------------------------------------------------

const outcome = (seen: Observation): EffectOutcome<string> | 'absent' =>
    seen.state === 'charged' ? { result: seen.reference }
    : seen.state === 'pending' ? { unknown: true, receipt: seen.receipt }
    : seen.state;

// --- [EXPORTS] -------------------------------------------------------------------------

export { outcome };
```

Map a successful lookup through `outcome`. A timeout gives no evidence of absence. Return an unknown outcome or propagate the lookup error. A dispatch can supply `EffectOutcome<string>` directly or through a promise. Only lookup can return `'absent'`.

Pass both callbacks to [`stepExternal`](../design/jobs-and-streams.md#05-workflows). Use the supplied key even when the lookup has no receipt. The worker can stop after lookup without dispatching. Keep the key and any receipt from `EffectUnknownError` for the next lookup.

### [04.3]-[TRANSACTIONS]

Pass the transaction that holds the app writes to `send`. The [transaction type](../../sdks/typescript/zirbana/transaction.ts) describes a client's query methods. A connection pool can have those methods too. The caller must supply the connection that began this transaction.

For `stepInTransaction`, pass the transaction factory and use the connection it supplies. Reserve `completeInTransaction` for the last writes. Choose a factory that calls its callback once. The SDK rejects a second call because a database rollback cannot undo a request that reached an outside supplier.

Losing the commit reply can leave the result unknown. Preserve `job` and `delivery` from `CommitUnknownError` so recovery refers to the same attempt.

Use [TypeScript](../typescript/TypeScript.md) for the types the compiler retains across a callback and a recorded result. Use [JavaScript](../javascript/JavaScript.md) for scheduling and cleanup.
