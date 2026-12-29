# [FUNCTIONAL_PYTHON]

Use [pure decisions](../quality/Functional.md) to compute what an operation needs next. Put reading, dispatch, cancellation and release in the operation that owns the work. [SDK architecture](../architecture/Python.md) identifies those owners. [Python](../python/Python.md) explains the language rules behind the examples.

## [01]-[VALUES]

Choose a type for what the caller knows at each step.

| [INDEX] | [DISTINCTION]                   | [PYTHON]                                                   |
| :-----: | :------------------------------ | :--------------------------------------------------------- |
|  [01]   | One optional value              | `T \| None`                                                |
|  [02]   | Missing key or explicit null    | `NotRequired[T \| None]` in a `TypedDict`                  |
|  [03]   | Fixed set of wire spellings     | `Literal` from the generated contract                      |
|  [04]   | Each case has different fields  | Union of records, such as `EffectOutcome[T]`               |
|  [05]   | Behavior supplied by the caller | Callable, or a protocol for related operations             |
|  [06]   | Related fields form one value   | Frozen dataclass with the operations that use those fields |

Keep the reason for absence when it changes what the caller can do. A queue delivery has no stream position. A failed read of a position needs its cause. A lost reply from a supplier can leave a request pending.

- Test `is None` where zero, `False`, empty text or an empty collection is meaningful
- Use membership when `mapping.get(key)` would collapse a missing key and a present `None`
- Use a sentinel for an omitted argument only where an explicit `None` requests a different operation
- Narrow a case once and pass on its fields. Keep the original record if a later step needs its identity or cause

Keep units through the calculation. For example, [worker options][jobs] take `timedelta`. Dividing by `timedelta.resolution` with `//` gives the protocol an exact count of microseconds. A duration of zero remains distinct from a missing timeout.

### [01.1]-[SNAPSHOTS]

Callers can pass a mutable dictionary to a function that accepts a `Mapping`. Decide which values must stay the same while the task waits.

- Bind the needed fields before suspension. A reference to a previously narrowed mutable record can become stale
- Store repeated input in a tuple. Construct a `frozendict` from a caller's mapping to keep the current associations
- Freeze nested data too when the snapshot depends on it. A tuple of dictionaries still shares each dictionary
- Build a new record with `copy.replace` when a transition changes part of a value. Keep unchanged fields shared only where safe
- Keep a mutable index with its owner when it tracks pending work. Pass a result or a snapshot to readers

[Fixture sessions][fixtures] group engines by executable, directory and a frozen copy of their environment overrides. Keeping a live dictionary in that key would let a caller change which session the key describes.

## [02]-[DECISIONS]

Read `report["status"]["state"]` for the [run outcome][results]. After processing a page, return a request for the next page only when the final sequence is known and more events remain.

```python
from zirbana.operations import RunFollowInput, RunReport


def next_page(report: RunReport, /) -> RunFollowInput | None:
    cursor, end = report["cursor"], report["end"]
    return (
        {"environment": report["environment"], "id": report["id"], "after": cursor}
        if end is not None and cursor < end
        else None
    )
```

When `next_page` returns a request, pass it to `await engine.invoke(RUN_FOLLOW, request)`. If `end` is zero, the run finished without recorded events.

`RUN_CANCEL` and `RUN_RESUME` return the observed state and include events only when given `after`. While the state is `"queued"`, `"running"` or `"cancelling"`, `end` is `None`. Use `RUN_FOLLOW` to wait for completion.

Failed and cancelled runs can also have `end` set to `None` if the worker could neither save progress nor read the final sequence. Keep the outcome and stop paging. Once the event pages are readable and their claims have ended, use `RUN_FOLLOW` with the same environment and run ID to read the next stored page without starting another attempt. Set `after` to the last sequence you processed without a gap, or zero if you processed none.

- Derive a decision from the available data. Match a case when its fields determine the next calculation
- Match a tuple of state and input when both determine the transition. Each operand evaluates before the first case
- Cover every case of a closed union. A guard can fail even after the pattern matches
- Keep predicates pure. Start work in the selected branch, as `mapping.get(key, load())` calls `load` even on a hit
- Name a repeated calculation once. Put a decision on a record when only that record knows the rule

### [02.1]-[CALLBACKS]

Pass a callable when the caller chooses the operation. Pass a value when the operation needs an observation the caller already made.

[Job steps][workflows] can return a recorded value without calling the effect. Give the step a function that starts work when called. For example, `fetch` reads a quote for the order ID in a job.

```python
from collections.abc import Awaitable, Callable
from functools import partial
from zirbana.jobs import Job
from zirbana.operations import JsonValue


async def quote(
    job: Job[str], fetch: Callable[[str], Awaitable[int]], /, *, decode_price: Callable[[JsonValue], int]
) -> int:
    return await job.step("quote", partial(fetch, job.payload), decode=decode_price)
```

`partial` binds the order ID without calling `fetch`. Starting a task before the step would read the quote even on replay. Creating a coroutine in advance could leave it unawaited.

`Job.step`, `step_in_transaction` and `step_external` return a `JsonValue` by default. Pass a `Callable[[JsonValue], T]` as the keyword argument `decode` to receive a `T`. The SDK calls the decoder on both new and replayed results before acknowledging the reply. Here the app supplies `decode_price` to read the price as an integer in its chosen unit.

## [03]-[TRAVERSAL]

Match the operation to how the caller consumes the input.

| [INDEX] | [RESULT]                    | [OPERATION]                                         |
| :-----: | :-------------------------- | :-------------------------------------------------- |
|  [01]   | First qualifying value      | `next(filter(accepts, rows), None)`                 |
|  [02]   | One best candidate          | `min(rows, key=rank, default=None)`                 |
|  [03]   | Unique keys in input order  | `tuple(dict.fromkeys(keys))`                        |
|  [04]   | Items from successive pages | `[*page["events"] for page in pages]`               |
|  [05]   | Adjacent states             | `itertools.pairwise(states)`                        |
|  [06]   | Final state                 | `functools.reduce(step, inputs, initial=state)`     |
|  [07]   | States from a non-null seed | `itertools.accumulate(inputs, step, initial=state)` |
|  [08]   | Repeated read to EOF        | `iter(stream.readline, b"")` on a binary stream     |

- Use `Iterable` for a single pass. Request a `Sequence` when the calculation needs positions or slices
- Include a stable identity in the rank when ties must resolve independently of input order
- Use `any`, `all` or `next` for an early answer. Reducing an error value through the remaining items still consumes them
- Use a comprehension for independent projections and a fold for a recurrence. Avoid rebuilding a growing dictionary at each step
- Preserve source order when it determines diagnostics, dependency order or which duplicate wins
- In a graph, track the active path separately from completed nodes. Distinct paths can share a descendant without forming a cycle

At each visit, the [definition evaluator][evaluator] tracks the ancestors, document path and source position of the current value. Shared declarations can appear on different paths. Encountering a collection among its own ancestors signals a cycle. Keep each refusal with its location so independent problems reach the author together.

### [03.1]-[BOUNDED_READS]

Bound the number of tasks and keep each result with its input. This example reads one batch of independent inputs at a time. The caller supplies a positive `width` and a function that creates a coroutine for each key.

```python
from asyncio import TaskGroup
from collections.abc import AsyncIterator, Callable, Coroutine, Iterable
from itertools import batched


async def read_batches[Key, Value](
    read: Callable[[Key], Coroutine[object, object, Value]], keys: Iterable[Key], /, *, width: int
) -> AsyncIterator[tuple[Key, Value]]:
    for batch in batched(keys, width):
        async with TaskGroup() as tasks:
            pending = tuple(tasks.create_task(read(key)) for key in batch)
        for key, task in zip(batch, pending):
            yield key, task.result()
```

Each group ends before the first result of its batch reaches the caller. Iteration preserves order and duplicate keys. Stopping early leaves no read running, though the rest of the batch has already run. One slow read delays the entire batch. Use a bounded queue with a fixed number of consumers when work must continue as each slot becomes free.

Use this form when an unexpected exception should stop the batch. For independent refusals, return a typed outcome from each read. Keep earlier results if callers can resume from them.

## [04]-[OUTCOMES]

Use the result type the operation already supplies. [Operation results][models] distinguish failure of the call from the subject's state.

- On `reply["status"] == "failed"`, keep `reply["failure"]` with its class, diagnostics, suggested call and any run handle or partial result
- For a completed `APPLY`, inspect `reply["result"]["kind"]`. A receipt identifies a run whose result can still change
- For a completed `RUN_FOLLOW`, read `reply["result"]["status"]["state"]`. A failed run has its own failure and possible partial result
- For a completed `EXEC`, keep `exitCode`, `signal` and `interruption`. A program can exit unsuccessfully after a successful launch

### [04.1]-[INTERRUPTED_CALLS]

When Python cannot find the engine executable, it raises `FileNotFoundError` before dispatch. Once the engine starts, [`Engine.invoke`][engine] can raise `OperationError` for an unreadable or incomplete reply, including a completed status without a result. The run may already exist. Preserve the exception's `operation`, `status` and `diagnostics`.

`RUN_FOLLOW`, `RUN_CANCEL` and `RUN_RESUME` preserve the requested run and any supplied cursor in `error.follow` even with progress disabled. For an operation that starts a run, the SDK can learn its identity from a `run` notification through `on_progress`. When `error.follow` is present, `await engine.invoke(RUN_FOLLOW, error.follow)` observes the existing run without repeating the interrupted action.

Each `runEvent` advances the saved position after the callback finishes. Return the awaitable that processes the event so the SDK waits for that work. Live progress can extend past the report's page. Save the run ID, environment and last processed sequence together. If the callback raises or the caller cancels the await, the exception propagates. Reconnect from the position you saved.

### [04.2]-[EXTERNAL_EFFECTS]

[`job.step_external`][jobs] reserves a key for this occurrence of the step. The asynchronous dispatch callback receives that key and returns an `EffectOutcome[T]`. After an uncertain attempt the lookup receives the same key and any saved receipt. Only lookup can return `"absent"`.

| [INDEX] | [EVIDENCE]                                 | [LOOKUP_RESULT]                  | [NEXT_ACTION]               |
| :-----: | :----------------------------------------- | :------------------------------- | :-------------------------- |
|  [01]   | Supplier returns a confirmed result        | `EffectApplied(result, receipt)` | Use the result              |
|  [02]   | Request may have reached the supplier      | `EffectUnknown(receipt)`         | Retain the key for recovery |
|  [03]   | Supplier confirms another dispatch is safe | `"absent"`                       | Permit another dispatch     |

Losing a response can leave the key without a receipt. Timeouts, expired lookup records and unread responses leave the outcome uncertain. Preserve the key and any receipt from `EffectUnknownError`. During shutdown, a worker can record a lookup result but cannot start another dispatch.

Put work that depends on the confirmed result after the step. When a lookup confirms the result, the worker skips dispatch. Replaying a recorded result skips both callbacks.

## [05]-[LIFETIMES]

Keep acquisition, use and release under one owner. Explicitly separate effects that commit together from work another service can finish independently.

- Use the app's transaction for `send` and `signal`. For a forwarded send, the outbox ID identifies the local write
- Give `step_in_transaction` an idle connection to the job's database. Make the callback use the connection it receives
- Use `complete_in_transaction` for the last writes that must commit with the delivery's completion
- Keep the job and delivery IDs from `CommitUnknownError` when the commit reply and the recovery read both fail
- Keep the supplier's key for recovery. Rolling back the database transaction cannot undo the supplier's work
- Let cancellation reach the task owner after cleanup. Closing a follow call leaves the worker running
- Keep `asyncio.run` at program entry. Return an awaitable to callers that already own a loop

Use the [workflow design][workflows] to identify which effects can repeat. Follow the [ownership rules](../quality/API.md#03-ownership) when exposing completion and release to callers.

[engine]: ../../sdks/python/zirbana/python/zirbana/engine.py
[evaluator]: ../../sdks/python/zirbana/python/zirbana/evaluation.py
[fixtures]: ../../sdks/python/zirbana/python/zirbana/testing.py
[jobs]: ../../sdks/python/zirbana/python/zirbana/jobs.py
[models]: ../../sdks/python/zirbana/python/zirbana/operations.py
[results]: ../design/releases.md#03-interruption
[workflows]: ../design/jobs-and-streams.md#05-workflows
