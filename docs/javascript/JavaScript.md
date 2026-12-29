# [JAVASCRIPT]

Node evaluates `backend.ts` and runs the TypeScript SDK. Generated JavaScript readers run in Node or a browser. Use [functional JavaScript](../functional/JavaScript.md) for decisions about data, traversal and effects, and [TypeScript](../typescript/TypeScript.md) for the compiler.

## [01]-[MODULES]

[ECMAScript](https://tc39.es/ecma262/) defines the language. Each host chooses which features to implement, how to resolve imports and which APIs to provide. Type declarations supply no implementation. New syntax must parse before any code in the module can select an alternative.

### [01.1]-[NODE]

Use Node 26 or later, as required by the [SDK manifest](../../sdks/typescript/zirbana/package.json). Node runs the checkout's TypeScript sources directly. Installed callers load JavaScript from `dist`. Node normally refuses to strip types from files under `node_modules`. [SDK architecture](../architecture/TypeScript.md) lists the package entries.

[Type stripping](https://nodejs.org/api/typescript.html) replaces erasable syntax with whitespace and preserves source positions. Node neither checks types nor reads `tsconfig.json` to resolve imports.

- Use `import type` for a binding that disappears at runtime. A value import still needs a matching export
- Use JavaScript values for runtime data. Enums, parameter properties and namespaces with executable code need a transform
- Give relative imports the extension of the file Node loads, including `.ts` for application source that runs directly
- State `"type": "module"` for packages using ES modules. The `.mts` and `.mjs` extensions select ESM independently of that setting
- Use `with { type: 'json' }` for a JSON module. Its default export holds the parsed document

[ES modules](https://nodejs.org/api/esm.html) import live bindings. In a cycle a module can read a binding before its initializer runs. Top-level `await` delays dependent evaluation. A [CommonJS caller](https://nodejs.org/api/modules.html#loading-ecmascript-modules-using-require) can use `require` for an ES module only when its dependency graph evaluates synchronously. Use `await import(specifier)` when any dependency needs top-level `await`.

Relative file imports resolve from the importing module. Node caches ES modules by URL, so distinct queries or fragments can initialize separate copies of the same file. A relative filesystem path resolves from the working directory.

| [INDEX] | [INPUT]                | [OPERATION]                               |
| :-----: | :--------------------- | :---------------------------------------- |
|  [01]   | File beside the module | `new URL('./data.json', import.meta.url)` |
|  [02]   | Path for `import()`    | `pathToFileURL(path).href`                |
|  [03]   | Local file URL         | `fileURLToPath(url)`                      |
|  [04]   | Package specifier      | `import.meta.resolve(specifier)`          |

Use [Node's URL conversions](https://nodejs.org/api/url.html) for spaces, percent signs and literal `#` characters in filenames. Reading `url.pathname` can leave escapes in the path.

### [01.2]-[DEFINITIONS]

Before calling `await import(entry)`, the [evaluator](../../sdks/typescript/zirbana/evaluation.ts) installs synchronous [module hooks](https://nodejs.org/api/module.html). Static imports would load before registration. The load hook sets `module-typescript` for the entry URL. The resolve hook tries normal resolution first. On `ERR_MODULE_NOT_FOUND` for `zirbana` or one of its subpaths, it retries from the evaluator's URL.

Each [builder](../../sdks/typescript/zirbana/values.ts) records its call site before the evaluator walks the default export. For transformed sources, enable source maps before loading the modules. [`findOrigin(line, column)`](https://nodejs.org/api/module.html#sourcemapfindoriginlinenumber-columnnumber) takes the one-based positions from a call site. `findEntry` takes zero-based offsets. Keep the generated location when no mapping exists.

### [01.3]-[APP_READERS]

[Generated readers](../../crates/definition/configuration/typescript.rs) read their inputs when called. Importing the module opens no connections. Use the [definition guide](../design/definition.md#06-app_access) to locate the generated file.

| [INDEX] | [CALL]                     | [SOURCE]                                      |
| :-----: | :------------------------- | :-------------------------------------------- |
|  [01]   | Server `resources()`       | Current `process.env`                         |
|  [02]   | `resources(values)`        | Supplied variable names and string values     |
|  [03]   | `getDb(values)` for `db`   | Fields of one connection in the supplied map  |
|  [04]   | `loadResources(url, init)` | Browser response, default URL `/zirbana.json` |

[Fetch](https://fetch.spec.whatwg.org/) can return a response for an HTTP error. The [browser reader](../design/definition.md#061-static_files) checks `response.ok` before reading JSON, then checks that the values are strings before decoding them. Call `loadResources(undefined, { signal })` to keep the default URL and let the caller interrupt the fetch or body read. Browser readers require an explicit map for `resources(values)` even when Node runs them.

## [02]-[EVALUATION]

[Expressions](https://tc39.es/ecma262/multipage/ecmascript-language-expressions.html) determine which operands run and which value the caller receives. Defaults have different triggers.

| [INDEX] | [FORM]                    | [BEHAVIOR]                                              |
| :-----: | :------------------------ | :------------------------------------------------------ |
|  [01]   | `const { limit = 1 } = x` | Defaults for a missing or `undefined` field             |
|  [02]   | `limit ?? fallback()`     | Calls the fallback on `null` or `undefined`             |
|  [03]   | `Object.hasOwn(x, key)`   | Finds an own property even if its value is `undefined`  |
|  [04]   | `client?.read?.(key)`     | Skips a nullish client or method and keeps the receiver |
|  [05]   | `session ??= open()`      | Starts opening on a nullish read and stores the result  |

Nullish coalescing preserves `false`, zero and empty text. Destructuring preserves `null`. Parentheses end an optional chain, so `(client?.job).id` can throw. An optional call still throws on a present value that cannot be called.

Arrow functions capture the surrounding `this`. Passing `engine.invoke` as a callback loses its receiver. A closure such as `input => engine.invoke('run follow', input)` looks up the method at each call. `engine.invoke.bind(engine, 'run follow')` fixes the method and receiver when bound. Array callbacks can receive the index and array as extra arguments. In `items.map(item => read(item))` the arrow keeps the index out of `read`'s options.

## [03]-[OBJECTS_AND_KEYS]

When a [definition](../../sdks/typescript/zirbana/evaluation.ts) refers to a declaration by its key in an enclosing collection, the evaluator compares the objects by identity. Repeating the builder call with identical arguments creates a different object. Reusing the same object under different keys makes the reference ambiguous.

### [03.1]-[PROPERTIES]

[Property operations](https://tc39.es/ecma262/multipage/fundamental-objects.html) differ in which keys they visit and whether they read a value or its descriptor.

- `Object.entries` reads enumerable own string keys and their values. `Reflect.ownKeys` includes nonenumerable keys and symbols
- Object spread reads enumerable own strings and symbols. It can run getters and shares nested objects
- `Object.assign` can also run setters on the target. `Object.getOwnPropertyDescriptors` preserves accessor definitions
- `Object.freeze` is shallow. It leaves nested objects, private fields and entries of a `Map` mutable
- `Array.isArray` and `Error.isError` recognize their built-in types across JavaScript contexts with distinct constructors

Before freezing each record, the [generated decoder](../../crates/definition/configuration/typescript/reading.ts) adds nonenumerable `toJSON` and Node inspection methods. These methods hide fields declared as secrets. Spreading a connection into a plain object copies its fields and loses those methods. Select the fields a report needs. The [fixture implementation](../../sdks/typescript/zirbana/testing.ts) preserves descriptors when it adds `Symbol.asyncDispose`.

### [03.2]-[COLLECTIONS]

[Maps and sets](https://tc39.es/ecma262/multipage/keyed-collections.html) compare keys with SameValueZero. Signed zeros match, `NaN` matches itself and objects match by identity. The number `1`, the bigint `1n` and the string `'1'` are distinct keys. On an ordinary object, each selects the property `'1'`.

- `new Map(entries)` keeps the last value at the first insertion position of a repeated key
- `Map.groupBy` keeps every item in its group. `Object.groupBy` converts keys to property keys and returns a null-prototype object
- `set.intersection(other)` follows the smaller input's order. Equal sizes favor the receiver. A map supplies its keys as a set-like input
- `getOrInsert(key, value)` evaluates `value` on every call. `getOrInsertComputed(key, make)` calls `make(key)` only on a miss
- Stored `undefined` counts as a hit. If the factory writes to the same key, `getOrInsertComputed` replaces that value with the returned one

[Fixture sessions](../../sdks/typescript/zirbana/testing.ts) use a `WeakMap` keyed by the `Engine` object. The factory returns a promise, so concurrent callers sharing that engine await the same opening operation. Rejection alone leaves a promise in the map. The SDK deletes the entry when opening fails or the session ends. Weak keys provide no deadline for cleanup.

## [04]-[JSON_AND_NUMBERS]

`JSON.parse` can round a number before the [reviver](https://tc39.es/ecma262/multipage/structured-data.html) sees it. For an unchanged primitive, the third argument's `source` holds the token as written. For example, parsing `9007199254740993` as a `number` gives `9007199254740992`. Converting the rounded value to `bigint` cannot recover the original.

Operation requests, replies and progress records share the [exchange codec](../../sdks/typescript/zirbana/exchange.ts) for integers.

- `encodeNumber` refuses nonfinite numbers and magnitudes above `Number.MAX_SAFE_INTEGER`
- For a `bigint` it supplies `JSON.rawJSON(String(value))` so the writer emits an integer token
- `decodeInteger` reads an unsafe integer from `source` with `BigInt`. Fractional and exponent spellings stay numbers
- Small bigints can return as numbers. Normalize before indexing when both representations name the same sequence

Ordinary `JSON.stringify` throws on an unhandled bigint. It omits `undefined` in object fields and emits `null` for it in arrays. The [worker](../../sdks/typescript/zirbana/jobs.ts) encodes an ordinary step result as an array element, so returning nothing records `null`. A `Date` runs its `toJSON` method before the replacer sees it. A valid date returns on replay as a string.

Definition evaluation rejects bigint values. Generated readers decode integer inputs from canonical decimal text within the safe range. For example, `'01'` and `'1e0'` both convert to one but neither matches `String(1)`.

[Number arithmetic](https://tc39.es/ecma262/multipage/numbers-and-dates.html) rounds intermediate results. `Math.sumPrecise` rounds a finite sum of number terms once, so `Math.sumPrecise([1e20, 1, -1e20])` gives one. It cannot recover precision lost in earlier products. Keep exact counts in one integer representation through the calculation. Bigint division truncates toward zero. Sort comparators return a number even for bigint keys.

## [05]-[BYTES_AND_TEXT]

[Node buffers](https://nodejs.org/api/buffer.html) can occupy part of a larger allocation. For a view `bytes`, `new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)` preserves its bounds. A read beyond those bounds throws. Specify byte order when the format differs from `DataView`'s big-endian default.

- `subarray` borrows storage. `new Uint8Array(bytes)` copies a byte view and lets the larger allocation go
- `ArrayBuffer.prototype.transfer` detaches the original and affects every view. Transfer only storage the sender owns in full
- `Uint8Array.fromBase64` and `fromHex` allocate. `setFromBase64` and `setFromHex` write into existing storage
- To decode Base64 in parts, use `lastChunkHandling: 'stop-before-partial'` and keep the unread suffix for the next chunk
- Advance the input by `read` and the output by `written`. Decode the final suffix with the format's padding rules

[Text encoding](https://encoding.spec.whatwg.org/) and message framing need separate state. A read can end inside a UTF-8 character or between characters of one message. The SDK's [message reader](../../sdks/typescript/zirbana/exchange.ts) uses `setEncoding('utf8')` to handle split characters. It parses each line and keeps the text after the last newline for the next read. Worker and fixture messages need a final newline even when the writer closes the pipe.

For byte input in a browser, keep one `TextDecoder` per stream. Pass `{ stream: true }` while more bytes can arrive and call `decode()` at the end. Select `{ fatal: true }` when malformed input must throw. `TextEncoder.encodeInto` counts UTF-16 code units read and bytes written.

[String indices](https://tc39.es/ecma262/multipage/text-processing.html) count UTF-16 code units. Iteration gives code points. [`Intl.Segmenter`](https://tc39.es/ecma402/#segmenter-objects) can select whole grapheme clusters and reports offsets in the original string. Normalization can move those offsets. Keep the original text for diagnostics. Use `RegExp.escape` for literal text in a pattern and the `d` flag for capture indices.

## [06]-[ITERATION]

[Array methods](https://tc39.es/ecma262/multipage/indexed-collections.html) and [iterator methods](https://tc39.es/ecma262/multipage/control-abstraction-objects.html) differ in when they read an item. An iterable can supply a fresh cursor or return the same cursor. `Iterator.from` adapts a synchronous source without making it replayable.

- Array `map`, `filter` and `reduce` skip a position if no property supplies it. Array `values` and `find` read each position
- `Array.from(source, project)` builds a dense array in one traversal. `toSorted`, `toReversed`, `toSpliced` and `with` produce dense copies
- Iterator `map` and `filter` return lazy cursors. Each stage counts its own input positions from zero
- `Iterator.concat` looks up iteration methods at the call, then opens each iterable in order as the consumer requests values
- `find`, `some` and `every` close an active iterator on a decisive result. A manual `next()` can leave it suspended
- `yield*` delegates to the active iterator. On early exit from a `for await...of` body, the loop awaits the iterator's `return` when present
- `Array.fromAsync` awaits each mapped result before requesting the next item. It cannot delay work a producer already started

Where the host supports [joint iteration](https://tc39.es/ecma262/multipage/control-abstraction-objects.html#sec-iterator.zip), `Iterator.zip` yields tuples and `Iterator.zipKeyed` yields null-prototype records. Default `shortest` mode stops at the first exhausted source. `longest` pads exhausted sources. `strict` reports uneven lengths only when a pull reaches the mismatch. An earlier source can advance before a later one ends. Pair by position only when the producer guarantees correspondence.

## [07]-[PROMISES_AND_CANCELLATION]

Async functions start work when called. `Promise.try(work, input)` calls `work` synchronously and turns a throw into a rejection. `Promise.resolve(work(input))` evaluates `work` before calling `resolve`. [Job handlers](../../sdks/typescript/zirbana/jobs.ts) can return directly, throw or return a promise.

Even when a promise is already fulfilled, `await` schedules the continuation as a [microtask](https://nodejs.org/api/process.html#when-to-use-queuemicrotask-vs-processnexttick). Repeatedly awaiting ready values can delay I/O and timers. In Node, await [`setImmediate()`](https://nodejs.org/api/timers.html#timerspromisessetimmediatevalue-options) from `node:timers/promises` when a long calculation needs to yield to the event loop.

[Promise combinators](https://tc39.es/ecma262/multipage/control-abstraction-objects.html#sec-promise-objects) observe their inputs. A result leaves the other operations running unless an owner stops them.

| [INDEX] | [OPERATION]          | [RESULT]                              | [EMPTY_INPUT]       |
| :-----: | :------------------- | :------------------------------------ | :------------------ |
|  [01]   | `Promise.all`        | Ordered values or first rejection     | Fulfilled with `[]` |
|  [02]   | `Promise.allSettled` | Ordered outcomes after all finish     | Fulfilled with `[]` |
|  [03]   | `Promise.any`        | First fulfillment or `AggregateError` | Rejected            |
|  [04]   | `Promise.race`       | First fulfillment or rejection        | Pending             |

`Promise.withResolvers()` returns a promise and its resolve and reject functions. A request dispatcher can store them by request ID before sending, then remove the entry on reply. When the connection ends, reject the outstanding requests so no caller waits for a reply that cannot arrive.

In the [worker](../../sdks/typescript/zirbana/jobs.ts), receiving a reply to `ask` resolves the pending promise. The SDK sends `decoded` only after it decodes the final result. If decoding fails during an active attempt, it sends `failed` with the reason. Both messages identify the delivery and the original request.

[`AbortSignal.any`](https://nodejs.org/api/globals.html) combines cancellation sources, including a deadline from `AbortSignal.timeout`. `throwIfAborted()` propagates a reason already present. [`addAbortListener`](https://nodejs.org/api/events.html) returns a disposable registration. Keep it until the operation finishes.

[`AsyncLocalStorage.run`](https://nodejs.org/api/async_context.html) supplies a value to the callback and async work it creates. In a worker, the parent step includes the delivery and request IDs. Independent steps can overlap without replacing each other's parent. The SDK checks the delivery before attaching a nested request to that parent.

## [08]-[PROCESS_STREAMS]

To replace Node with the native engine, the [launcher](../../sdks/typescript/zirbana/launcher.ts) calls [`process.execve`](https://nodejs.org/api/process.html). On success the process keeps its standard streams and runs no JavaScript exit handlers. [`Engine.start`](../../sdks/typescript/zirbana/engine.ts) returns a [child process](https://nodejs.org/api/child_process.html) to a caller that stays active.

| [INDEX] | [EVENT] | [OBSERVATION]                                         |
| :-----: | :------ | :---------------------------------------------------- |
|  [01]   | `spawn` | Node started the program                              |
|  [02]   | `error` | Node could not start or signal the child, for example |
|  [03]   | `exit`  | Node reports the child's exit code or signal          |
|  [04]   | `close` | Standard streams closed after exit or a failed start  |

Descendants can hold a pipe open after `exit`. A successful `kill()` indicates that Node sent a signal. Observe termination separately. Register dependent event listeners before awaiting the first event. [EventEmitter](https://nodejs.org/api/events.html) calls listeners synchronously and ignores their return values.

Pipes have finite capacity. Read stdout and stderr concurrently while sending input, and end stdin when the request is complete. [`pipeline`](https://nodejs.org/api/stream.html) handles backpressure and reports stream errors. A manual writer pauses when `write` returns `false` and accounts for errors and closure while waiting for `drain`. Early exit from ordinary async iteration destroys a Node readable. Use `readable.iterator({ destroyOnReturn: false })` if another reader will continue.

[`Engine.run`](../../sdks/typescript/zirbana/engine.ts) collects command output through process exit and briefly drains the pipes before closing them. Use `start` when the caller needs to keep reading until every writer closes its pipe.

[`Engine.invoke`](../../sdks/typescript/zirbana/engine.ts) reads one reply from stdout and separates prefixed progress records from diagnostics on stderr. It takes the next position from each `runEvent` before calling `onProgress` and advances the cursor only after the callback succeeds.

When the SDK detects malformed progress, a different run or a sequence gap, it stops calling `onProgress` for that invocation but continues reading both streams. If the callback throws or rejects, the invocation rejects with that error. In either case, recover missing events by following the run from the [last saved event](../functional/JavaScript.md#05-progress).

Passing an already aborted `AbortSignal` prevents launch. After the exchange, a complete reply fulfills the promise even if the caller requested cancellation or the operation reported `status: 'failed'`. For a missing, malformed or incomplete reply, the promise rejects with the abort reason if the signal fired. Otherwise it rejects with `OperationError`, whose optional [`follow` request](../functional/TypeScript.md#011-outcomes) can identify the run.

## [09]-[DISPOSAL]

[Explicit resource management](https://tc39.es/proposal-explicit-resource-management/) pairs acquisition with scope exit. `using` registers `Symbol.dispose`. `await using` prefers `Symbol.asyncDispose` and can use a synchronous disposer. A synchronous disposer must finish before it returns because the fallback ignores its return value. The separate `await` on the right waits for acquisition.

```js
import { fixture } from 'zirbana/testing';

// --- [OPERATIONS] ----------------------------------------------------------------------

const withDatabase = async (source, read) => {
    await using database = await fixture(source);
    return await read(database);
};
```

Here `source` is a database request or generated fixture. Writing `return await read(database)` keeps the database available until the read finishes. Returning a pending promise directly could start release during the read. Return data the caller can use after release.

Disposers run in reverse order. A cleanup failure during another failure produces a `SuppressedError` with the cleanup failure in `error` and the earlier one in `suppressed`. For a variable number of resources, `AsyncDisposableStack` takes disposable values through `use`, a value and callback through `adopt` or a cleanup action through `defer`. `move()` transfers responsibility to a new stack. Follow the [API ownership rules](../quality/API.md) for work that can outlive its caller.

## [10]-[TIME]

Use [`performance.now()`](https://nodejs.org/api/perf_hooks.html) for elapsed time within a process. Persist a wall-clock timestamp for an event shared across processes. To group run events by local date, convert each timestamp in the reporting zone. Keep the event sequence for ordering, since clock adjustments can move timestamps backward.

[`Temporal`](https://tc39.es/proposal-temporal/docs/) is available by default in [Node 26](https://nodejs.org/en/blog/release/v26.0.0). For a timestamp with an offset, `Temporal.Instant.from(event.at).toZonedDateTimeISO(zone).toPlainDate()` gives its date in the chosen zone. Adding one calendar day to a zoned date-time can differ from adding 24 hours across a clock change. For recurring jobs, preserve the schedule and named zone. The [job scheduler](../design/jobs-and-streams.md) defines how recurring times in a gap or a repeated hour run.
