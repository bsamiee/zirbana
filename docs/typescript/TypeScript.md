# [TYPESCRIPT]

TypeScript can retain the relationship between an operation and its result, a resource and its fields, or a receiver and its messages. Start with the declaration that supplies that information. Use [SDK architecture](../architecture/TypeScript.md) to find the declaration's owner and [functional TypeScript](../functional/TypeScript.md) to make decisions from the result.

## [01]-[INFERENCE]

### [01.1]-[OPERATIONS]

In [operations.ts][operations], each property of `Operations` pairs an input with its output. [`Engine.invoke`][engine] infers the argument tuple as `Call extends Invocation`. Its first element selects the return type through `Operations[Call[0]]['output']`. A literal operation name selects one input and one output.

```ts
import type { Engine } from 'zirbana/engine';
import type { Operations } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const submit = (engine: Engine, environment: string) => {
    const request = { environment, detach: true } satisfies Operations['apply']['input'];
    return engine.invoke('apply', request);
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { submit };
```

Here `'apply'` selects `ApplyInput` and `ApplyReport`. The inferred return type of `submit` is `Promise<OperationResult<ApplyReport>>`. The `detach` argument affects the engine's behavior. It leaves the declared return type unchanged. Narrow the returned report by its `kind` before reading its value as a receipt.

[`satisfies`](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-4-9.html) checks an expression against a target and keeps the type inferred in that context. An annotation gives the variable the target type. A type assertion can hide a mismatch.

### [01.2]-[CORRELATED_ARGUMENTS]

For a queue of different operations, use the SDK's [`Invocation`][engine] type. It maps each name to a tuple of the name, input and optional call settings. Indexing that map by `keyof Operations` gives a [union of matching tuples](https://github.com/microsoft/TypeScript/pull/47109). Here a client can request a plan for an environment or follow a run it already knows.

```ts
import type { Invocation } from 'zirbana/engine';
import type { RunHandle } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const requests = (run: RunHandle) => [
    ['plan', { environment: run.environment }],
    ['run follow', run],
] satisfies Invocation[];

// --- [EXPORTS] -------------------------------------------------------------------------

export { requests };
```

For a union of names, each position in `[Names, Operations[Names]['input']]` varies independently. That tuple can pair `'run follow'` with an input that lacks `id`. In `Invocation`, narrowing the first position narrows the second. Pass each tuple intact with `engine.invoke(...request)` or destructure both positions into `const` bindings together to keep the [dependency between the values](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-4-6.html).

Here `satisfies Invocation[]` preserves the tuple types inferred for `plan` and `run follow`. To accept any follow request in a signature, use `Extract<Invocation, { 0: 'run follow' }>`. That projection includes the optional third argument.

Plain object types permit additional properties on structurally compatible values. A fresh literal can trigger an excess property error that an existing variable avoids. Neither a tuple nor `satisfies` inspects JSON at runtime.

### [01.3]-[LITERALS_AND_TUPLES]

[`Engine.start`][engine] uses `const Stdio extends StdioOptions` to retain the positions of an inline `stdio` array. Its return type `Child<Stdio>` projects each position through `Piped`.

```ts
import type { Engine } from 'zirbana/engine';

// --- [OPERATIONS] ----------------------------------------------------------------------

const open = (engine: Engine, args: readonly string[]) =>
    engine.start(args, { stdio: ['ignore', 'pipe', 'inherit'] });

// --- [EXPORTS] -------------------------------------------------------------------------

export { open };
```

Here the caller requests a pipe only for `stdout`, so the child exposes a readable `stdout` and sets `stdin` and `stderr` to `null`. Widening the array to `string[]` before the call loses the type at each position. Using a [`const` type parameter](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-5-0.html) preserves literal candidates that fit its constraint. Accept a readonly tuple when a function only reads it. Requiring a mutable tuple can force inference to fall back to a wider type.

TypeScript uses a type parameter's default when inference supplies no candidate. Supplying the first type argument explicitly can also select defaults for the remaining parameters. When callers need to specify one type and infer the rest, consider letting them choose that type on the enclosing object and infer the others at each method call.

## [02]-[TYPE_PROJECTION]

### [02.1]-[RESOURCE_FIELDS]

When you call the generated [app builder][definition], TypeScript infers `Resources`, `Settings` and `Input` from the declarations. `ProgramEnvironment` uses [`NoInfer`](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-5-4.html) so `env` can refer to those choices without contributing new candidates. With `connectionField(key, field)`, the enclosing declaration determines which app supplies the resource. Passing `{ app }` lets TypeScript check the key and field against that app at the call site.

```ts
import { app, connectionField, join, node, type Request } from 'zirbana';

// --- [TYPES] ---------------------------------------------------------------------------

type Service = Extract<Request, { postgres: unknown } | { cache: unknown }>;

// --- [OPERATIONS] ----------------------------------------------------------------------

const api = (service: Service) =>
    app('api', node('./api'), {
        resources: { service },
        env: { ENDPOINT: join([connectionField('service', 'host'), ':', connectionField('service', 'port')]) },
    });

// --- [EXPORTS] -------------------------------------------------------------------------

export { api };
```

[`Scoped`][values] pairs each string resource key with its allowed fields, then indexes that map by `keyof Resources & string`. It applies the same rule to every part of a join. For the key `service`, `Fields` applies `keyof` to the union of the PostgreSQL and cache records. Only names common to both records qualify. Here `host` and `port` work for either service. Choosing `poolUrl` would fail because only PostgreSQL offers it.

For each resource, the [generator](../../crates/definition/bindings/typescript.rs) derives public and private fields from the [Rust connection model](../../crates/definition/project/resource/connection.rs). When the app's source type permits static files, TypeScript allows a database's `host` but excludes its `url` because it contains credentials. Rust applies separate [app rules](../design/definition.md#061-static_files) to the resource itself. For example, a static app cannot request another app's process even when the selected field is public.

### [02.2]-[MAPPED_TYPES]

[Mapped types](https://www.typescriptlang.org/docs/handbook/2/mapped-types.html) over `keyof T` can preserve the source's `readonly` and optional modifiers. Add `-readonly` or `-?` only when the operation returns writable or required properties. Remapping a key to `never` omits it.

`Keyed` in [values.ts][values] describes which settings a caller can override. For a local setting, it uses the deployed value. It drops keys for which `Extract` finds no eligible value and gets the primitive type of each remaining value through `valueOf`. Callers can then replace a string with any other string even when TypeScript inferred a literal for the original value.

In a [conditional type](https://www.typescriptlang.org/docs/handbook/2/conditional-types.html), choose the scope of the comparison deliberately.

| [INDEX] | [FORM]                                     | [MEANING]                                               |
| :-----: | :----------------------------------------- | :------------------------------------------------------ |
|  [01]   | `T extends U ? A<T> : B<T>`                | Choose a branch for each member of `T`                  |
|  [02]   | `[T] extends [U] ? A<T> : B<T>`            | Compare `T` as a whole with `U`                         |
|  [03]   | `[T] extends [never] ? A : B`              | Detect an empty union                                   |
|  [04]   | `Extract<T, { kind: K }>`                  | Keep members of `T` that have the selected tag          |
|  [05]   | `T extends { value: infer V } ? V : never` | Collect the value types from members with that property |

Distributing a conditional over `never` yields `never` because the union has no members. Inside each branch, `T` represents the current member. Since [TypeScript 7.1](https://devblogs.microsoft.com/typescript/announcing-typescript-7-1/), the compiler distinguishes that member from the original parameter. Given `Selected extends All`, the selected type can fit the whole union while failing to fit one member of `All`. Apply constraints on the whole union before distributing or narrow again within each branch.

### [02.3]-[GENERATED_READERS]

In the [fixture reader](../../sdks/typescript/zirbana/database.ts), each connection field has a pair of literals. The first names an environment variable suffix. The second names its encoding. For example, `port` has `['PORT', 'port']` and `tls` has `['TLS', 'flag']`. Keeping the pairs as constant tuples lets the [reader template](../../crates/definition/configuration/typescript/reading.ts) project the public type from the same descriptions it decodes.

1. For a scalar encoding, `Parsed<Form>` looks up `Scalars[Form]`. A port becomes a number and a flag becomes a Boolean
2. For a record, it maps each property and uses `infer` to extract the second member of a pair
3. It applies `Parsed` again to that member. A literal field such as the role of a queue stays a literal

TypeScript's `number` includes values outside the port range. At runtime the reader requires an integer from 1 through 65,535 in canonical decimal form. It collects faults across the requested fields before returning a result or throwing. Keep the scalar types and their decoders together when changing an encoding.

[Named queries](../../crates/definition/configuration/typescript/queries.rs) infer a second kind of result from the client that executes the SQL. When `keyof Client['typed']` is `never`, the generated query uses the database's column types and nullability. With custom parsers, the query keeps the column names but gives each value type `unknown`. Pass the concrete client or transaction so the return type reflects that choice. The [guestbook API](../../examples/guestbook/api/server.ts) passes its client to `queries.db.search`.

### [02.4]-[RECORDED_VALUES]

Recording a step can change the type of its result. [`Recorded<Value>`][jobs] describes what the worker returns after recording the callback's result and on later attempts.

```ts
import type { Recorded } from 'zirbana/jobs';

// --- [TYPES] ---------------------------------------------------------------------------

type Entry = Recorded<readonly [Date, bigint, undefined]>;

// --- [EXPORTS] -------------------------------------------------------------------------

export type { Entry };
```

Here `Entry` is `readonly [string, number | bigint, null]`. The type infers the result of `Date.toJSON`, allows small integers to return as numbers and preserves tuple positions. Object properties whose values can be `undefined` need their own rule because JSON can omit them. See [JavaScript](../javascript/JavaScript.md) for the runtime encoding.

[`Awaited<T>`](https://www.typescriptlang.org/docs/handbook/utility-types.html) unwraps promise-like values recursively. It says nothing about storage. A function that reads a step result needs the recorded type. Restrict inputs to values the protocol supports, since even `object` can include cycles and functions.

## [03]-[FUNCTIONS]

### [03.1]-[CALLBACKS]

In [jobs.ts][jobs], `send` takes the message type from the connection, then applies `NoInfer` to the payload. `work` and `subscribe` take it from the receiver and apply `NoInfer` to the handler's type argument. A callback's annotation cannot expand the set of messages the connection declares.

Optional symbol properties on the connections describe the direction a message moves. Suppose every invoice is a document. Under [`strictFunctionTypes`](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-2-6.html), the position of `Message` determines which connections can replace each other.

| [INDEX] | [TYPE]                   | [POSITION]             | [SUBSTITUTION]                                         |
| :-----: | :----------------------- | :--------------------- | :----------------------------------------------------- |
|  [01]   | `QueueProducer<Message>` | Function parameter     | Producers that accept any document can accept invoices |
|  [02]   | `QueueReceiver<Message>` | Readonly property      | Receivers that yield invoices can supply documents     |
|  [03]   | `Stream<Message>`        | Parameter and property | Both directions must hold                              |

Function-valued properties enforce the parameter comparison. Method parameters permit bivariance, so a method can appear compatible even when its implementation accepts fewer cases than a caller can send. [Variance annotations](https://www.typescriptlang.org/docs/handbook/2/generics.html#variance-annotations) apply to certain comparisons between instantiations of the same generic. They cannot change a structural comparison with another declaration.

Functions that return a value can satisfy `() => void`, but callers using that signature see the result as `void`. When callers need asynchronous work to finish, declare the callback's return type as `void | Promise<void>` and await its result, as `Engine.invoke` does with `OperationOptions.onProgress`. See [function return types](https://www.typescriptlang.org/docs/handbook/2/functions.html).

### [03.2]-[SIGNATURES]

Keep the part of the signature that determines the result visible to inference.

- Use a [variadic tuple][variadic] to preserve argument order through partial application
- Declare `this: Receiver` to check the receiver. Bind extracted methods that use instance state
- Put a type parameter on a call signature for a choice per call, or on the enclosing object for one choice per object
- Use an [instantiation expression][instantiation] to specialize compatible signatures of a function

[`fixture`](../../sdks/typescript/zirbana/testing.ts) accepts a generated `Fixture<Resource>` and returns `Promise<Resource & AsyncDisposable>`. A PostgreSQL request selects the overload with `RelationalDatabase`. `Parameters` and `ReturnType` infer from the last overload signature. They cannot recover the input and result of a particular call. Let the call select the overload before extracting a type from the result.

### [03.3]-[INFERENCE_FROM_FIELDS]

For a heterogeneous object, let one member of each entry supply a type that another member consumes. TypeScript can infer an input by working backward through a [mapped type](https://github.com/microsoft/TypeScript/wiki/Reference-Checker-Inference). Here it infers each field of a running worker's report independently.

```ts
import type { RunStateRunning } from 'zirbana/operations';

// --- [OPERATIONS] ----------------------------------------------------------------------

const columns = <Row>(fields: {
    readonly [Key in keyof Row]: {
        readonly value: Row[Key];
        readonly render: (value: NoInfer<Row[Key]>) => string;
    };
}, order: readonly NoInfer<keyof Row>[]): readonly string[] =>
    order.map(key => fields[key].render(fields[key].value));

const line = ({ attempt, worker }: RunStateRunning) => columns({
    attempt: { value: attempt, render: count => count.toString(10) },
    worker: { value: worker, render: name => name.trim() },
}, ['worker', 'attempt']);

// --- [EXPORTS] -------------------------------------------------------------------------

export { line };
```

TypeScript infers `number | bigint` for `attempt` and `string` for `worker`. The renderers receive those types through contextual typing. The order selects the columns to render without adding keys to the inferred row. Preserve the original keys during inference and remap them later if the output requires other names. For positional data, a [mapping over a tuple](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-3-1.html) can retain a distinct type at each position.

## [04]-[NARROWING]

### [04.1]-[PRESENCE]

With the [shared compiler options][base], TypeScript distinguishes a missing property from an explicit `undefined` and a declared key from an unchecked lookup. Compare the inputs each declaration permits with the type of a read.

| [INDEX] | [DECLARATION]             | [ALLOWED_INPUT]                            | [READ]                        |
| :-----: | :------------------------ | :----------------------------------------- | :---------------------------- |
|  [01]   | `id: string`              | Required text                              | `string`                      |
|  [02]   | `id?: string`             | Omission or text                           | `string \| undefined`         |
|  [03]   | `id?: string \| null`     | Omission, text or explicit `null`          | `string \| null \| undefined` |
|  [04]   | `id: string \| undefined` | Required key, text or explicit `undefined` | `string \| undefined`         |

With [`exactOptionalPropertyTypes`](https://www.typescriptlang.org/tsconfig/exactOptionalPropertyTypes.html), `'id' in item` rules out omission. For row 02 the value is then a string. Row 04 still permits `undefined`. Use a required key with a union when callers have to state a choice, and an optional key when they can omit it.

In [jobs.ts][jobs], `Job` declares `position?: number | bigint` because queue jobs omit the field. The indexed access type `Job['position']` includes `undefined` on read. With `from?: 'start' | 'end' | Job['position']`, `SubscribeOptions` accepts both an omitted `from` and an explicit `from: undefined`.

For stream records, the [decoder](../javascript/JavaScript.md#04-json_and_numbers) returns safe integer positions as `number` and larger positions as `bigint`. To request that exact position for a [new group](../design/jobs-and-streams.md#07-streams) on the same stream, pass `{ from: record.position }` to `subscribe`. Existing groups continue from their saved position.

[`noUncheckedIndexedAccess`](https://www.typescriptlang.org/tsconfig/noUncheckedIndexedAccess.html) adds `undefined` to unchecked array and index signature reads. A finite `Record<Key, Value>` with a known key has a required entry. A `ReadonlyMap<Key, Value>` can contain only some of those keys. Use bracket access for properties known through an index signature alone.

### [04.2]-[TYPE_GUARDS]

Keep external data as `unknown` until the decoder establishes the required shape. An assertion on a parsed reply trusts the wire contract. In particular, the generic type of `Engine.invoke` describes what the corresponding engine promises. Parsing JSON alone cannot establish that the result matches the selected operation.

Use a [type predicate](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-5-5.html) when the result partitions the input in both directions. `values.filter(value => value !== undefined)` retains zero. A truthiness test can drop a valid sequence number. TypeScript can infer a predicate from a single return expression that narrows its unmodified parameter. It trusts explicit predicates even when their false branch excludes too much.

[Discriminated unions](https://www.typescriptlang.org/docs/handbook/2/narrowing.html) narrow by a literal property. After every case has been handled the remaining value has type `never`. Preserve the whole record until the discriminant identifies its fields. A `readonly` annotation prevents writes through that reference. Another part of the program can still mutate the object. Capture the exact identity needed after suspension before passing control to a callback.

Declaring a key as a `unique symbol` gives it a distinct type identity. In [jobs.ts][jobs], `declare const` introduces the keys of the optional message properties without creating symbols at runtime. TypeScript uses those properties to compare connection types. In [values.ts][values], the evaluator reads the declaration symbol at runtime, so the module creates it with `Symbol.for`.

## [05]-[COMPILER]

### [05.1]-[PROGRAMS]

SDK development uses the compiler from the [workspace catalog](../../pnpm-workspace.yaml). Both the [SDK project][config] and the [discovery project](../../crates/definition/configuration/discovery/tsconfig.json) inherit `module: "nodenext"` and Node types from the [base configuration][base].

| [INDEX] | [PROJECT]     | [INPUTS]                    | [OUTPUTS]                                 |
| :-----: | :------------ | :-------------------------- | :---------------------------------------- |
|  [01]   | SDK           | `*.ts` and `providers/*.ts` | JavaScript and declarations under `dist/` |
|  [02]   | App discovery | `typescript.mts`            | No emitted files                          |

Setting [`rootDir`](https://www.typescriptlang.org/tsconfig/rootDir.html) to the package root preserves the SDK's directory layout under `dist/`. Project files, patterns and dependencies determine which sources the compiler includes. For the SDK, `allowImportingTsExtensions` is `false`. App discovery inherits `noEmit` and can import files by their TypeScript extensions.

[`erasableSyntaxOnly`](https://www.typescriptlang.org/tsconfig/erasableSyntaxOnly.html) restricts the source to TypeScript syntax the runtime can erase. Compiler library declarations can describe operations the installed runtime lacks. See [JavaScript](../javascript/JavaScript.md) for Node's loading rules.

### [05.2]-[MODULES_AND_DECLARATIONS]

Under [`verbatimModuleSyntax`](https://www.typescriptlang.org/tsconfig/verbatimModuleSyntax.html), `import type { Progress }` disappears from emitted JavaScript. A mixed import keeps the values. An import with only inline `type` modifiers can leave an empty import that still evaluates the module. Use `import type` when the dependency is entirely a type.

TypeScript applies [extension substitution](https://www.typescriptlang.org/docs/handbook/modules/reference.html) after resolving an installed package entry. For a target ending in `.js` the compiler can use an adjacent `.d.ts` while Node loads the JavaScript. A `paths` entry changes compiler lookup without rewriting the emitted specifier. Use the [package mappings](../architecture/TypeScript.md) for imports that survive emission.

Declaration emit must describe every exposed signature. A named public result can avoid repeating an inferred structure in every consumer's declaration. A private implementation type can appear in the same declaration file, but an inferred export in another module can require a name that module cannot import. Keep distinct result and failure types reachable through the entry that publishes the operation.

### [05.3]-[APP_DISCOVERY]

For a [Node source](../../crates/definition/configuration/discovery.rs), the compiler that locates the app's reader can differ from the SDK's compiler. The [Rust caller][locate] searches from the app directory up to the workspace root. It stops at the nearest directory with `tsconfig.json` or `jsconfig.json`. It also accepts `tsconfig.*.json` in the app directory itself. Static files without a build source get JavaScript in the served folder directly.

- Without a configuration, Rust selects `zirbana/resources.ts` in the app directory without starting the compiler
- With only `jsconfig.json`, it requests `zirbana/resources.js`. A TypeScript configuration in the same directory takes precedence
- With a configuration, Rust runs the embedded [discovery module][discovery] in Node and receives a folder or a typed failure

Configured projects need [TypeScript 7.1 or later](https://devblogs.microsoft.com/typescript/announcing-typescript-7-1/). Discovery resolves `typescript/sync` from the app and then the compiler root, which defaults to the workspace root. It loads `typescript/fs` from the same installation.

On a first run the reader does not exist yet. The module asks `API.parseConfigFile` which paths the project includes. During another parse, `getAccessibleEntries` presents candidate directories and reader paths while configuration reads still use the real file system. The compiler can then apply the project's patterns before the reader is written.

1. Search the main configuration and its references in order. Try the full set of configurations only when that search yields no root
2. Within each search, try candidates the compiler includes under `rootDir` first, then existing source directories under that root
3. Within each project, rank candidates by how many local projects can use them. A composite project counts only when it includes the file
4. Take the first match in the main search. In the full search, distinct roots require an explicit choice

When neither search finds a root, discovery uses the app folder unless a local configuration places it outside `rootDir`. For competing projects, list them in the desired order under `references` in `tsconfig.json`.

Empty input lists are allowed during discovery. Other configuration diagnostics can return `Refused` with the project and reason. Failure to load the compiler returns `Unavailable`. Rust maps these replies to separate [project errors](../../crates/definition/configuration/errors.rs).

### [05.4]-[COMPILER_LIFETIMES]

Discovery needs configuration parsing alone. A tool that also needs symbol resolution or inferred types must create a program. The [native compiler API](https://devblogs.microsoft.com/typescript/announcing-typescript-7-1/#snapshots) offers synchronous and asynchronous clients. The client owns compiler resources outside the JavaScript heap.

- Use `api.createProgram` for a single set of root files and options
- Use `api.createSnapshot` for a version of the projects and files. Derive the next snapshot with `snapshot.update`
- Pass a program ID to `ensurePrograms` when updating. Obtain the new program from the new snapshot before reading changed types
- Keep nodes, symbols and types with their snapshot. Store paths and spans with the version that produced them
- Scope synchronous handles with `using`. Acquire the client, snapshot and program in that order so the program releases first

### [05.5]-[TYPE_COST]

For large generated declarations, preserve the relationships that a call needs and limit the number of types the compiler must compare. Select a single operation by name before projecting its output. Build a union of all requests only when the collection really holds different operations.

- Prefer named interfaces for stable records. An intersection of incompatible properties can reduce a field to `never`
- Generate large finite sets from the owning schema. Template literal types expand independent unions into their Cartesian product
- Put a recursive conditional's next call in tail position when an accumulator can hold the work already done

[Compiler performance](https://github.com/microsoft/TypeScript/wiki/Performance) describes how the checker reuses named types. [Tail recursion elimination](https://www.typescriptlang.org/docs/handbook/release-notes/typescript-4-5.html) can reduce intermediate instantiations. Different accumulator states and large unions still cost work.

[variadic]: https://www.typescriptlang.org/docs/handbook/release-notes/typescript-4-0.html
[instantiation]: https://www.typescriptlang.org/docs/handbook/release-notes/typescript-4-7.html
[base]: ../../tsconfig.base.json
[config]: ../../sdks/typescript/zirbana/tsconfig.json
[locate]: ../../crates/definition/configuration/discovery/typescript.rs
[discovery]: ../../crates/definition/configuration/discovery/typescript.mts
[operations]: ../../sdks/typescript/zirbana/operations.ts
[engine]: ../../sdks/typescript/zirbana/engine.ts
[definition]: ../../sdks/typescript/zirbana/definition.ts
[values]: ../../sdks/typescript/zirbana/values.ts
[jobs]: ../../sdks/typescript/zirbana/jobs.ts
