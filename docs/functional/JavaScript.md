# [FUNCTIONAL_JAVASCRIPT]

Deployment history needs every event in sequence. To show the latest change at each address, keep only the last event for that address.

Use [functional programming](../quality/Functional.md) for the division between decisions and effects, [JavaScript](../javascript/JavaScript.md) for runtime behavior and [functional TypeScript](TypeScript.md) for expressing the cases in types.

## [01]-[IDENTITY]

Each [run report](../../sdks/typescript/zirbana/operations.ts) gives the environment and run ID once for the whole page. Live `runEvent` notifications include both fields on every event. Keep both identifiers when combining sources. Within a run, `sequence` identifies an event across attempts. An address can appear in many events.

| [INDEX] | [QUERY]                       | [REPRESENTATION]                     |
| :-----: | :---------------------------- | :----------------------------------- |
|  [01]   | Presence of an address        | Set of addresses                     |
|  [02]   | History of an address         | Events grouped by address            |
|  [03]   | Latest change at each address | Last event by address in run order   |
|  [04]   | Overlap between observations  | Sequence keys shared by both sources |
|  [05]   | History of an attempt         | Ordered events for that attempt      |

For a single run, project live notifications to the fields of a stored event. Index both sources by `bigint` so `7` and `7n` name the same event. Keep the original sequence in the event.

```js
const history = ({ environment, id, events }, notifications) => {
    const live = Iterator.from(notifications)
        .filter(event => event.kind === 'runEvent' && event.environment === environment && event.id === id)
        .map(({ sequence, attempt, at, address, phase }) => ({ sequence, attempt, at, address, phase }));
    const bySequence = new Map(Iterator.concat(events, live).map(event => [BigInt(event.sequence), event]));
    const ordered = Array.from(bySequence.keys()).sort((left, right) => Number(left - right));
    return { environment, id, events: ordered.map(sequence => bySequence.get(sequence)) };
};
```

Use this projection for a finite collection of notifications and a page from the same run. It keeps the live copy on overlap and assumes the sources agree. If they can disagree, retain both observations under the same key until the owner resolves the difference.

Subtract the exact integers before converting their difference to a number. This preserves the sign of the comparison. Converting each operand first can make adjacent sequences compare equal. `history` returns the run identity but omits the page cursor because events may be missing between the page and the first notification.

## [02]-[SELECTION]

Bind the address set once when a caller repeats the same query over different histories. For each history, return the earliest recorded failures at those addresses with their sequence numbers.

```js
const failuresFor = addresses => (events, limit) => Iterator.from(events)
    .filter(({ address, phase }) => addresses.has(address) && phase.status === 'failed')
    .take(limit)
    .map(({ sequence, address, phase }) => ({ sequence, address, failure: phase.failure }))
    .toArray();
```

Supply events in ascending sequence order and a nonnegative integer limit. The closure shares the address set. Build a new set at selection time if later edits must leave earlier requests unchanged. An empty selection matches nothing. For all addresses, accept a predicate that expresses that choice or omit the restriction at its owner.

Place `take` after `filter` to limit the number of matches. This can require reading every event. Place it before `filter` to limit the number of events examined, which can yield fewer matches. Moving a decoder after a filter also hides decoding failures in skipped items. Do that only when the caller needs to decode the selected items alone.

| [INDEX] | [DEMAND]                    | [TRAVERSAL]          | [STOP]                    |
| :-----: | :-------------------------- | :------------------- | :------------------------ |
|  [01]   | First matching event        | `find`               | First match or end        |
|  [02]   | Any failure                 | `some`               | First failure or end      |
|  [03]   | One projection per event    | `map`                | Last requested item       |
|  [04]   | Each unmet dependency       | `flatMap`            | Last requested dependency |
|  [05]   | All occurrences per address | `Map.groupBy`        | End of input              |
|  [06]   | Final summary               | `reduce` with a seed | End of input              |

Here `map` and `flatMap` operate on iterators. Use an array to repeat queries over the same data. Opening a fresh cursor on live state can expose changes between queries. Consumers that share a cursor divide its input among them.

## [03]-[JOINS]

Withheld changes list the addresses they need. To explain the dependencies of a change, index the last event for each address in the supplied history. Then look up the requested addresses in order.

```js
const latestByAddress = events => new Map(
    Iterator.from(events).map(event => [event.address, event]),
);

const dependencies = (needs, latest) => Array.from(needs, address => ({
    address,
    observed: latest.get(address),
}));
```

Pass `latestByAddress` an ordered sequence from one run. A missing lookup means no observation of that dependency in the input. The dependency stays in the output. A report of unmet needs at the time of a particular event must use the prefix ending at that event. Later progress can change the answer.

- For the full history of each dependency, use `Map.groupBy(events, event => event.address)` and retain every matching event
- For only the missing addresses, use `new Set(needs).difference(latest)` when duplicates have no meaning
- To retain repeated requests and their order, traverse `needs` and look up each address independently
- Use positional pairing when a producer promises one reply per request in that order. Match concurrent replies by their request IDs

Building the index visits each event once and holds one reference per distinct address. With `n` events and `m` dependencies, searching the whole history for each dependency can inspect `n × m` events. Build once per snapshot when readers share it. Keep the snapshot's run and cursor with a cached index.

## [04]-[COMBINING_PAGES]

Combine the address maps in page order to find the last event at each address. The later page supplies the value for every key it contains.

```js
const combine = (earlier, later) => new Map(Iterator.concat(earlier, later));
```

Grouping the merges differently preserves the result. Each key takes its value from the last map that contains it and its iteration position from the first occurrence. The empty map is an identity. Combining a page with itself leaves its entries unchanged. Swapping pages can change both the values and their order.

Suppose one page records `app:shop` failing at sequence 128 and the next page records it completing at sequence 132. Combining in page order selects 132. Applying the older page again selects 128. Remove replays and order by sequence before merging pages. The run's final state comes from its report.

| [INDEX] | [SUMMARY]               | [COMBINATION]                 | [LIMIT]                              |
| :-----: | :---------------------- | :---------------------------- | :----------------------------------- |
|  [01]   | Addresses seen          | Set union                     | Loses multiplicity                   |
|  [02]   | Number of failures      | Addition                      | Counts replays in overlapping inputs |
|  [03]   | Latest event by address | Later entries replace earlier | Requires chronological page order    |
|  [04]   | Mean over measurements  | Sum and count together        | Needs count even for an empty page   |

Use the merge for independently prepared maps. Copying a growing map for each event can take quadratic time. For one ordered traversal, feed the entries directly to `new Map`. Before splitting a numeric calculation, decide whether the result can tolerate rounding differences from regrouping the terms.

## [05]-[PROGRESS]

[`Engine.invoke`](../../sdks/typescript/zirbana/engine.ts) delivers progress in order. Select the events the caller needs and let the writer record its position with each observation.

```js
const follow = (engine, save) => (input, signal) => engine.invoke(
    'run follow',
    input,
    {
        signal,
        onProgress: event => event.kind === 'runEvent' ? save(event) : undefined,
    },
);
```

Pass a [follow request](TypeScript.md#02-progress) with the run's `environment`, `id` and any saved `after` position. The promise from `save` must cover the whole write. Returning immediately lets the [SDK](../javascript/JavaScript.md#08-process_streams) deliver the next event while the previous write is pending.

Store each event and the last processed sequence together when possible. Otherwise make the write repeatable by run and sequence, then advance the position. A failure between those actions can repeat a write. Advancing before the write can skip an event permanently.

Use the [release protocol](../design/releases.md#03-interruption) for paging and interruption. A page's `cursor` covers its returned events. Live notifications can run ahead of that page. When saving events concurrently, advance `after` only through consecutive completed writes. If the consumer saved events through 40 and then saved 42 while 41 was still pending, follow from 40. The consumer can then recover 41 and recognize 42 as a replay.

## [06]-[CONCURRENT_READS]

Start independent operations together when they can safely share resources. Defer each call until its inputs and the resources it needs are available. For example, `runs.map(run => engine.invoke('run follow', run))` starts every call before a consumer can limit concurrency.

This async generator follows a finite list of independent runs in groups. Each group contains at most `width` calls. The owner supplies a dense, stable array of run handles, a positive safe integer width and an abort signal.

```js
async function* reports(engine, runs, width, signal) {
    const starts = runs.keys().filter(index => index % width === 0);
    for (const start of starts) {
        signal.throwIfAborted();
        const group = runs.slice(start, start + width);
        const pending = group.values().map(run => engine.invoke('run follow', run, { signal }));
        const replies = await Promise.allSettled(pending);
        yield* replies.values().map((reply, index) => ({ run: group[index], reply }));
    }
}
```

`Promise.allSettled` consumes the iterator immediately, starting every call in the group. Results stay in input order, so the index associates each reply with its handle even on rejection. A fulfilled call holds an operation result, which can report failure with partial data. A completed follow gives a report whose `status.state` describes the run.

This traversal waits for the slowest call in a group and for the consumer to request the next group. One long-running deployment can delay every later group. When latency matters more than group order, give a bounded set of workers a shared synchronous cursor over indexed inputs. Each worker requests the next item after completing its current one. For ordered output, also bound how far workers can read ahead of the earliest unfinished item.

Stopping iteration prevents the next group from starting. To interrupt calls already waiting for replies, send them a cancellation signal. Wait for all users of a borrowed resource before releasing it. Cancelling a follow ends observation of that run. Request cancellation of the deployment separately.

## [07]-[REPLAY]

During a retry or after a suspension, a [job handler](../../sdks/typescript/zirbana/jobs.ts) starts again. Capture the payment client once and pass each delivery's job and signal when the handler reaches the charge. Keeping the calls inside the callbacks lets the worker skip both on replay of a recorded result.

```js
const chargeWith = supplier => (job, signal) => job.stepExternal(
    'charge',
    (key, receipt) => supplier.lookup(key, receipt, signal),
    key => supplier.charge(job.payload, key, signal),
);
```

Inside the handler, await the charge and use the payment result to decide what to do next. Keep that result separate from the outcome returned to the worker. The step supplies the same key to both callbacks. Use the [supplier reply types](TypeScript.md#042-supplier_replies) to distinguish confirmed results, unknown outcomes and permission to dispatch again.

Local cancellation can leave a supplier request in progress. If the worker starts draining during lookup, the SDK skips dispatch even when lookup returns `'absent'`. Keep the key and any receipt from `EffectUnknownError` for recovery. Use the [job protocol](../design/jobs-and-streams.md#05-workflows) for step identity, call order and transaction boundaries.
