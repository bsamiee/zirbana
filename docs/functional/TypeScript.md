# [FUNCTIONAL_TYPESCRIPT]

Types record decisions: which states exist, which calls fit together and which outcomes a caller has to answer. Make each decision in the declaration that first has its inputs. Later types and values follow from it.

Use [functional programming](../quality/Functional.md) for the rules all languages share, and [TypeScript](../typescript/TypeScript.md) for what the compiler and the runtime do.

| [INDEX] | [CODE]                        | [RUNS_ON]                                                                 |
| :-----: | :---------------------------- | :------------------------------------------------------------------------ |
|  [01]   | SDK and its tests             | Node 26 and later                                                         |
|  [02]   | Discovery module              | Node 26 and later, compiler API of the app's TypeScript 7.1 or later      |
|  [03]   | Readers generated into an app | Node 22, 24 or later as the app chooses, or a browser, also without types |

Forms below are for the SDK and discovery. A reader has the members that [all its hosts](../typescript/TypeScript.md#01-hosts) share.

## [01]-[SHAPES]

### [01.1]-[STATES]

Decide which combinations of values can exist. Give each one a case in a union, with the data its readers need in that state.

```ts
interface RunHandle {
    readonly environment: string;
    readonly id: string;
}

type RunState =
    | { readonly state: 'queued' }
    | { readonly state: 'running'; readonly worker: string; readonly attempt: number | bigint }
    | { readonly state: 'failed'; readonly failure: Error }
    | { readonly state: 'succeeded'; readonly released: readonly string[] };

interface Run extends RunHandle {
    readonly status: RunState;
    readonly supersedes?: string;
}

type Finished = Extract<RunState, { readonly state: 'failed' | 'succeeded' }>;
```

`worker` exists on a running run alone, so no other reader tests for it. `Finished` follows the union when one of its cases gains a field. One record with `state: string`, `worker?: string` and `failure?: Error` allows combinations that never occur, and each reader decides again what they mean.

| [INDEX] | [FACT]                                    | [FORM]                                                                      |
| :-----: | :---------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | States that exclude each other            | Union with one literal tag, data inside its case                            |
|  [02]   | Cases an author writes without a tag      | `{ result: T; unknown?: never } \| { unknown: true; result?: never }`       |
|  [03]   | Messages a wire names by their key        | Union of records with one key each, narrowed by `'key' in message`          |
|  [04]   | Fixed set whose members have facts        | `as const` table, its union read as `keyof typeof table`                    |
|  [05]   | Type a value, call or record already has  | `typeof`, `Parameters`, `Awaited<ReturnType<typeof open>>`, `Run['status']` |
|  [06]   | Text with a grammar                       | Template literal type (`` `app:${string}` ``)                               |
|  [07]   | Value that one function alone may produce | `declare class` with a private member, returned by that function            |
|  [08]   | Record that others extend or name         | `interface`. Unions, tuples and mapped types take `type`                    |
|  [09]   | Identity, private state or lifetime       | `class` with `#fields`, or a closure that returns its operations            |

- Without a tag, a literal may mix the keys of different cases. `?: never` in each case refuses the mixture
- Omit a key that does not apply (`supersedes?: string`). Allow `undefined` in options that callers pass on, and `null` where a wire writes it
- Put fields that are present together into one optional record. Optional fields side by side also allow one without the other
- Give a case one spelling. `'failed'` beside `{ failed: {} }` makes every reader normalize first
- Type integers of the wire as `number | bigint` from the decoder to the last reader
- Mark fields and collections `readonly` in signatures. Mutable types stay inside the function that builds the value

### [01.2]-[COLLECTIONS]

Decide which questions readers ask of a collection. Build the value that answers them once, where the collection arrives.

```ts
const reconcile = <Resource extends { readonly digest: string }>(
    desired: ReadonlyMap<string, Resource>,
    current: ReadonlyMap<string, Resource>,
) =>
    new Set(desired.keys()).union(current).values()
        .map((address) => ({ address, from: current.get(address), to: desired.get(address) }))
        .filter(({ from, to }) => from?.digest !== to?.digest)
        .toArray();
```

Each change without `from` creates a resource, one without `to` removes it and one with both updates it. Separate scans for created, updated and removed resources repeat the comparison and can disagree.

- Index wire integers by `BigInt(value)`. Small ones arrive as `number` and large ones as `bigint`, and a map treats `7` and `7n` as different keys
- Look up names from outside in a `Map`, as `table['constructor']` finds a member of every object
- Build `new Map(pairs)` in chronological order to keep the latest entry of each key, and take `Map.groupBy(rows, key)` where every row counts
- Return an empty collection when readers treat absence and emptiness alike. Loops, `map` and `Promise.all` then need no test before them

## [02]-[FUNCTIONS]

Decide which argument fixes the type of the others, and which arguments are known before the rest. Infer from the first. Return a function where a value outlasts one call.

```ts
type Values = Readonly<Record<string, string | undefined>>;

const refuse = (expected: string, input: unknown): never => {
    throw new TypeError(`Expected ${expected}, got ${String(input)}`);
};

const oneOf = <Choice extends string>(variable: string, choices: readonly Choice[], fallback?: NoInfer<Choice>) =>
    (values: Values): Choice => {
        const text = values[variable] ?? fallback;
        return choices.find((choice) => choice === text) ?? refuse(`${variable} to be ${choices.join(' or ')}`, text);
    };

const placement = oneOf('PLACEMENT', ['spread', 'pack'], 'spread');
```

`choices` decides `Choice`, and `NoInfer` refuses a fallback outside it. `placement` keeps the declaration and takes the values of each call. `refuse` returns `never`, so a refusal fits wherever an expression needs a value.

| [INDEX] | [CALLER]                                | [SIGNATURE]                                                                    |
| :-----: | :-------------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Selects input and result by a name      | `<Name extends keyof Table>(name: Name, input: Table[Name]['input'])`          |
|  [02]   | Passes a name and its input on together | Tuple per name: `{ [Name in keyof Table]: [Name, Table[Name]] }[keyof Table]`  |
|  [03]   | Relies on positions or nested literals  | `const` type parameter. `extends string` keeps a single literal without it     |
|  [04]   | Hands over work to start, repeat, skip  | `() => Result \| PromiseLike<Result>`, never a promise that already runs       |
|  [05]   | Supplies a callback that is awaited     | `() => void \| PromiseLike<void>`. `() => void` accepts a promise and drops it |
|  [06]   | Gives one subject in alternative forms  | Union, narrowed on the first line. Overloads where the result follows the form |
|  [07]   | Chooses between behaviors               | Function in place of a flag: `spread: () => number` for `jitter: boolean`      |

- Give the environment, the clock and random numbers a parameter whose default is the real one (`values = process.env`)
- State the result type of an exported function. Infer the types of locals and of inline callbacks
- Constrain a type parameter to what the body reads. One that occurs once relates nothing, so write its constraint in its place
- Return the operations over one private state together (`{ ask, answer }`). Callers of a lone function rebuild the others outside

## [03]-[BRANCHING]

Decide once which case a value is, and let the compiler refuse a case nobody answers.

```ts
interface Events {
    readonly work: { readonly id: string; readonly attempt: number | bigint };
    readonly cancel: { readonly id: string; readonly reason: string };
}

declare const eventType: unique symbol;

type Route<Event> = ((input: unknown) => void) & { readonly [eventType]?: (event: Event) => Event };

const route = <Event>(decode: (input: unknown) => Event, handle: (event: Event) => void): Route<Event> =>
    (input) => { handle(decode(input)); };

const createReceiver = (routes: { readonly [Name in keyof Events]: Route<Events[Name]> }) => {
    const receivers = new Map(Object.entries(routes));
    return (message: Readonly<Record<string, unknown>>): void => {
        for (const [name, input] of Object.entries(message)) receivers.get(name)?.(input);
    };
};

const createWorker = (decodeWork: (input: unknown) => Events['work'], decodeCancel: (input: unknown) => Events['cancel']) => {
    const attempts = new Map<string, AbortController>();
    return createReceiver({
        work: route(decodeWork, ({ id }) => { attempts.set(id, new AbortController()); }),
        cancel: route(decodeCancel, ({ id, reason }) => { attempts.get(id)?.abort(reason); }),
    });
};
```

Rust writes a variant as a record with one key (`{ work: … }`), and the key chooses the route. `route` ties a decoder to the handler of the same event. `Route` ties both to their key, through a member that exists for the checker alone. A new event in `Events` fails to compile until it has a route. Separate tables of decoders and handlers lose that tie, as `handlers[name]` over the union is a union of functions that refuses every event. Names from outside find nothing in the `Map`, `constructor` included. Messages with their tag in a field call `receivers.get(message.kind)?.(message)`.

| [INDEX] | [CASES]                                  | [FORM]                                                 |
| :-----: | :--------------------------------------- | :----------------------------------------------------- |
|  [01]   | Differ in a value                        | Table read by the tag                                  |
|  [02]   | Differ in work                           | Table of functions, so the chosen row alone runs       |
|  [03]   | Read fields of a union declared inline   | `switch` that returns in every case, without `default` |
|  [04]   | Arrive from an engine newer than the SDK | Miss answered in the decoder, closed union behind it   |

- Declare the result type of a `switch` without `undefined`. A missing case then ends without a return, which the compiler refuses
- Close a `default` that has to exist with `value satisfies never`. The value at run time can still be a new case
- Let the compiler infer `value is T` from a predicate of one expression. It believes a stated predicate even when the body is wrong

## [04]-[ITERATION]

Decide what the reader gets back and when the answer is known. The member that returns that value also stops there.

```ts
interface Resource {
    readonly address: string;
    readonly needs: readonly string[];
}

function* dependencies(roots: Iterable<string>, read: (address: string) => Resource): Generator<Resource, void> {
    const addresses = new Set(roots);
    for (const address of addresses) {
        const resource = read(address);
        yield resource;
        for (const need of resource.needs) addresses.add(need);
    }
}
```

Iterating a `Set` also visits members added on the way, each once. Cycles end, a shared dependency is read once, and no stack grows with the depth of the graph. `dependencies(roots, read).find((resource) => test(resource))` reads no further than its answer.

| [INDEX] | [RESULT]                         | [MEMBER]                                                                                |
| :-----: | :------------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | First answer                     | `items.values().map((item) => read(item)).find((answer) => answer !== undefined)`       |
|  [02]   | At most `count` matches          | `filter`, then `take(count)`. Before `filter`, `take` limits what is examined           |
|  [03]   | Items split by a test            | `const { ready = [], waiting = [] } = Object.groupBy(items, ({ state }) => state)`      |
|  [04]   | Sources one after another        | `Iterator.concat(first, second)`                                                        |
|  [05]   | Async results, one after another | `Array.fromAsync(items, (item) => read(item))`                                          |
|  [06]   | Pages or an endless source       | `async function*` that yields items and keeps the cursor                                |
|  [07]   | State after a stream of events   | One `let` in the `for await`, `state = next(state, event)`, as streams have no `reduce` |

Sort mixed wire integers with `toSorted((left, right) => Number(BigInt(left) - BigInt(right)))`. Converting first can make neighbors equal.

## [05]-[FAILURE]

Decide who can act on a failure. Give it a type there, and let it pass unchanged everywhere else. Input from outside gets its type from the decoder that proved it.

```ts
type Decode<Value> = (input: unknown, path: string) => Value;
type Fields = Readonly<Record<string, Decode<unknown>>>;
type Decoded<Row extends Fields> = { readonly [Name in keyof Row]: ReturnType<Row[Name]> };

const refuse = (path: string, expected: string): never => {
    throw new TypeError(`${path} must be ${expected}`);
};

const text: Decode<string> = (input, path) => (typeof input === 'string' ? input : refuse(path, 'text'));

const integer: Decode<number | bigint> = (input, path) =>
    typeof input === 'bigint' || (typeof input === 'number' && Number.isSafeInteger(input)) ? input : refuse(path, 'an integer');

const record = <Row extends Fields>(fields: Row): Decode<Decoded<Row>> => (input, path) => {
    const values = typeof input === 'object' && input !== null && !Array.isArray(input) ? new Map<string, unknown>(Object.entries(input)) : refuse(path, 'a record');
    return Object.fromEntries(Object.entries(fields).map(([name, decode]) => [name, decode(values.get(name), `${path}.${name}`)])) as Decoded<Row>;
};

const runEvent = record({ address: text, sequence: integer });
type RunEvent = ReturnType<typeof runEvent>;
```

Fields of the decoder are the fields of `RunEvent`, so decoder and type cannot differ. One assertion remains, where the loop over names loses which value belongs to which name. A guard that returns `boolean` and an `as RunEvent` after it leave the compiler nothing to compare when a field is added.

| [INDEX] | [OUTCOME]                               | [FORM]                                                               |
| :-----: | :-------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Caller continues either way             | Case of the result (`{ status: 'failed', failure }`)                 |
|  [02]   | Caller recovers in its own way          | `Error` subclass per recovery, with the identity it needs as a field |
|  [03]   | Caller lacks the subject of the failure | `throw new Error(message, { cause })`                                |
|  [04]   | One known failure means absence         | `catch` that compares `code` and throws every other failure again    |
|  [05]   | Every faulty input counts               | `{ value } \| { fault }` per input, split once by whoever has all    |
|  [06]   | More than one failure explains it       | `new AggregateError(failures, message)`                              |
|  [07]   | Every outcome counts                    | `Promise.allSettled`, each outcome paired with its input             |
|  [08]   | Callback of others throws or rejects    | `Promise.try(callback, input)`, which calls it at once               |

- Decode what an app or a person wrote, and each field the SDK decides by
- Give text of an engine built from the same schema its generated type by one `as`, where it is parsed
- Recover by class, `code` or `signal.reason`. Message text belongs to its reader and changes with a release
- Give an error the value it is about (`readonly run: RunHandle`), not copies of its fields. Assign it in the constructor and accept `ErrorOptions`
- Attach a handler in the turn that creates a promise read later. Without one, a rejection in between ends the process with status 1

## [06]-[EFFECTS]

Decide who starts the work, how much of it runs at once and who waits for its end. Return the decision as a value (`['plan', { environment }]`). Whoever owns the connection performs it.

### [06.1]-[CONCURRENCY]

Start independent calls together, and limit them when the number of inputs has no bound.

```ts
const mapConcurrently = async <Item, Result>(
    items: readonly Item[],
    width: number,
    work: (item: Item) => Promise<Result>,
): Promise<readonly Awaited<Result>[]> => {
    const cursor = items.values().map((item, index) => [index, item] as const);
    const consume = () => Array.fromAsync(cursor, async ([index, item]) => [index, await work(item)] as const);
    const parts = await Promise.all(Array.from({ length: Math.min(width, items.length) }, consume));
    return parts.flat().toSorted(([left], [right]) => left - right).map(([, result]) => result);
};
```

`width` consumers share one cursor, so a slow item delays no other. Results return in the order of `items`. When `work` fails, its consumer closes the cursor, and the others stop after the item they have. Array iterators such as `items.entries()` cannot be closed, so the others would go on to the end. Work that already runs still needs a signal to end.

| [INDEX] | [NEED]                              | [FORM]                                                                          |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | One run for concurrent callers      | `sessions.getOrInsertComputed(engine, open)`, deleted when it rejects           |
|  [02]   | One run, one key                    | `opening ??= open()` in the closure that owns it                                |
|  [03]   | End of a set that still grows       | `Promise.allSettled(calls)` in a function that calls itself until none are left |
|  [04]   | Order between writes of one subject | Callback awaited before the next event is read                                  |
|  [05]   | End of work in this process         | Its event (`once(child, 'close')`), never a timer that looks again              |
|  [06]   | Deadline                            | `AbortSignal.any([signal, AbortSignal.timeout(30_000)])`                        |

### [06.2]-[CONNECTIONS]

Match replies to requests by ID, in the one closure that writes and reads the connection. `AbortSignal` already is a state that changes once, has a reason and tells its listeners, so it stands for the end of the connection.

```ts
import { addAbortListener } from 'node:events';

type Reply = { readonly id: number } & ({ readonly result: unknown } | { readonly error: Error });

const createRequests = (write: (message: object) => void, signal: AbortSignal) => {
    const pending = new Map<number, PromiseWithResolvers<unknown>>();
    let last = 0;
    addAbortListener(signal, () => {
        for (const { reject } of pending.values()) reject(signal.reason);
    });
    return {
        ask: async (body: object): Promise<unknown> => {
            signal.throwIfAborted();
            const id = ++last;
            const reply = Promise.withResolvers<unknown>();
            pending.set(id, reply);
            try {
                write({ id, ...body });
                return await reply.promise;
            } finally {
                pending.delete(id);
            }
        },
        answer: (reply: Reply): void => {
            const request = pending.get(reply.id);
            if ('error' in reply) request?.reject(reply.error);
            else request?.resolve(reply.result);
        },
    };
};
```

Each request is known before `write`, as an answer can come in the same turn, and `finally` forgets it when `write` refuses the body. With `let ended` beside the map, `ask`, `answer` and the reader each have to consult it.

### [06.3]-[LIFETIMES]

Return what a caller has to release as an `AsyncDisposable`. The scope that acquires a resource releases it, or moves it to the caller once nothing can fail any more.

```ts
interface Lease {
    readonly values: Readonly<Record<string, string>>;
    readonly release: () => Promise<void>;
}

const open = async <Resource>(acquire: () => Promise<Lease>, read: (values: Lease['values']) => Resource) => {
    await using scope = new AsyncDisposableStack();
    const { values, release } = await acquire();
    scope.defer(release);
    const resource = read(values);
    const owner = scope.move();
    return { resource, [Symbol.asyncDispose]: () => owner.disposeAsync() };
};
```

When `read` refuses the values, the scope releases the lease. If the release fails too, the caller gets a `SuppressedError` with the failed release in `error` and the refusal in `suppressed`. `move` empties the scope, so its end closes nothing the caller received. A second lease in the same scope is released before the first. Leases acquired together need `Promise.allSettled` before the scope ends, as one that arrives later has no owner.

- Write `return await` inside such a scope. Returning the promise releases the resource while the work still uses it
- Pass callbacks the resource and its signal, and keep its release to the owner
- Declare values alone when a module loads. Processes, listeners and connections start in a call

## [07]-[DENSITY]

Decide which facts belong to one key. Put them in one row, and derive types, lists and tests from the rows.

```ts
interface Encodings {
    readonly text: string;
    readonly secret: string;
    readonly port: number;
    readonly flag: boolean;
}

type Fields = Readonly<Record<string, readonly [variable: string, encoding: keyof Encodings]>>;

const database = {
    host: ['HOST', 'text'],
    port: ['PORT', 'port'],
    password: ['PASSWORD', 'secret'],
    tls: ['TLS', 'flag'],
} as const satisfies Fields;

type Connection<Rows extends Fields> = { readonly [Name in keyof Rows]: Encodings[Rows[Name][1]] };

type PublicConnection<Rows extends Fields> = {
    readonly [Name in keyof Rows as Rows[Name][1] extends 'secret' ? never : Name]: Encodings[Rows[Name][1]];
};
```

One row states the variable, the decoder and the type of a field, and whether a browser may see it. `satisfies` checks the rows and keeps their literals, which the annotation `: Fields` would widen. A new field is one line.

| [INDEX] | [SIBLINGS]                                      | [ONE_DECLARATION]                                                      |
| :-----: | :---------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Declared, observed and changed form of a record | Mapped type over the record: `{ [Key in keyof T]: Reading<T[Key]> }`   |
|  [02]   | Interface per case, joined in a union           | Cases inline, `Extract<Union, { kind: 'receipt' }>` at a reader of one |
|  [03]   | Tables with the same keys                       | One table whose row has every fact                                     |
|  [04]   | Function per kind                               | Function over the row, or over `Name extends keyof Table`              |
|  [05]   | Error class per message                         | One class with a union that names the reason                           |
|  [06]   | Overload per builder over one body              | Generated signatures, one untyped body that reads the call's metadata  |

- Name a type when readers share it or a public signature shows it. Write it in place otherwise
- Build patterns, formatters and tables once at module scope. Caches belong to the closure or object that owns their inputs
- Copy the path that changes (`{ ...run, status }`) and share the rest. Copying a growing collection in each step of a fold is quadratic

## [08]-[SMELLS]

Follow each form to the declaration that made it necessary, and rebuild there. Assertions and second checks at the reader leave the decision where it was.

| [INDEX] | [SMELL]                                                         | [REBUILD]                                                        |
| :-----: | :-------------------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `boolean` guard, then `as`                                      | Decoder whose result is the type                                 |
|  [02]   | Message with an optional field per kind, read by an `if` chain  | Union of its cases, table of handlers                            |
|  [03]   | `Partial<Options>` read as "one of these"                       | Union with one case per option                                   |
|  [04]   | `null` and `undefined` with different meanings in one result    | Named cases                                                      |
|  [05]   | `{ failed: undefined, retry: undefined, ...outcome }`           | Case found by `typeof`, then by `in`                             |
|  [06]   | `let phase` and `let receipt` shared by closures                | Union of stages, one function from stage and event to the next   |
|  [07]   | `const state = { isDone: false }` to keep a type from narrowing | Result of the callback, or a promise it settles                  |
|  [08]   | `let` set around a call so that its callback reads it           | Argument, or an object built for that call                       |
|  [09]   | `faults.push(…)` into a parameter, `return void list.push(…)`   | Value or fault per item, joined by the caller                    |
|  [10]   | `any` that ends a recursion                                     | Generic over the input (`Parsed<Form>`), `unknown` inside        |
|  [11]   | `argv.slice(2) as [string, string]`                             | `const [folder = refuse('a folder', undefined)] = argv.slice(2)` |
|  [12]   | `(error as Error).message`                                      | `Error.isError(error)`, or `error` as `cause`                    |
|  [13]   | `message.includes(…)`, `error.name === 'AbortError'`            | `code` or class, and `signal.aborted` for an abort               |
|  [14]   | Repeated `await setImmediate()`, `setInterval` until work ends  | Its event, with a limit where others hold its pipe               |
|  [15]   | `const [out, err] = [read(a), read(b)]`                         | Declaration each                                                 |
|  [16]   | `let` assigned in a `try` and read after it                     | Function that returns the outcome                                |
|  [17]   | `void \| T \| Promise<void \| T>`                               | One `Awaitable<T>`, used by every callback                       |
|  [18]   | `type Target = string`, `type Each = 'each'`                    | Primitive or literal in place                                    |
|  [19]   | Same guard (`isRecord`) in different modules                    | Export of the module that decodes                                |
|  [20]   | `text.split('/')[1]`, `startsWith('app:')` at each reader       | One parse with named groups, its record passed on                |
|  [21]   | `promise.catch(() => {})`                                       | Outcome kept as a value and read by the owner of the work        |
