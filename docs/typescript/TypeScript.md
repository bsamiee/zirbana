# [TYPESCRIPT]

What the compiler and the runtime do with our TypeScript, for whoever changes it. Use [functional TypeScript](../functional/TypeScript.md) to choose a form, [architecture](../architecture/TypeScript.md) for the place of a declaration and [JavaScript](../javascript/JavaScript.md) for files without types.

Our sources compile with the nightly of the native compiler that the [workspace catalog](../../pnpm-workspace.yaml) names. Node 26 and later runs them, from the sources during development and compiled in the published package. Development uses an alpha of 27.

## [01]-[HOSTS]

| [INDEX] | [FIRST_NODE] | [MEMBERS]                                                                                                            |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | 22           | `Array.fromAsync`, `{Object,Map}.groupBy`, `Promise.withResolvers`, `AbortSignal.any`, `isWellFormed`, `Set` methods |
|  [02]   | 22           | Iterator methods `map`, `filter`, `take`, `find` and `toArray`, `JSON.rawJSON`, `source` in a reviver                |
|  [03]   | 24           | `Promise.try`, `Error.isError`, `RegExp.escape`, `using`, `AsyncDisposableStack`                                     |
|  [04]   | 26           | `getOrInsertComputed`, `Iterator.concat`, `Uint8Array.fromBase64`, `Temporal`                                        |
|  [05]   | 27           | `Math.sumPrecise`, `Iterator.zip`, iterator methods `join` and `includes`                                            |
|  [06]   | None         | `Promise.allKeyed`, iterator methods `chunks` and `windows`                                                          |

Readers generated into an app use row 01 alone. All browsers have it since June 2024, and row 02 since March 2025, which is too new for some visitors. Browsers also lack `process` and every `node:` module. [Clients of described processes](../design/definition.md#063-typed_clients) run in Node alone, so they use row 02 and `node:https` too. The compiler of an app skips their runtime (`@ts-nocheck`), as its `lib` can be older than its Node. Our own case for these clients removes that line and holds the runtime to its types.

Declarations of the compiler do not follow the runtime. `target` is unset, so the SDK sees ES2026 and the DOM: `Math.sumPrecise` and `document` compile there and throw on Node 26. Tests set `lib: ["esnext"]`, which also declares `Temporal`, `Iterator.zip`, `chunks` and `Promise.allKeyed`. As development runs on 27, no test here reports a member that 26 lacks.

## [02]-[MODULES]

Node replaces types with spaces, so lines and columns stay those of the source. It checks nothing and reads no `tsconfig.json`, so `paths` changes what the compiler finds and never what runs.

- Relative imports name the file with its extension. For `./name.js` the compiler finds `name.ts`, and Node does not
- Projects that emit refuse `.ts` in a relative import (TS5097), unless they set `rewriteRelativeImportExtensions`
- `imports` in the manifest maps `#name` to the source or to the output. Declaration files keep that specifier, so publish the map with them
- `import { type A }` still loads the module. `import type { A }` loads nothing
- Node strips no types under `node_modules`, so a published package holds JavaScript
- Links in `node_modules` count by the real path behind them, so a package of the workspace runs from its sources
- `enableCompileCache()` of `node:module` shortens the next start of a program. Call it, then load the rest with `await import()`
- `import.meta.resolve(specifier)` finds a package as this module does, and `createRequire(join(folder, 'package.json'))` as that folder does
- `import()` fails with `ERR_MODULE_NOT_FOUND` for a missing dependency of a package too. `import.meta.resolve(name)` fails for the package alone
- `/** … */` comments pass into the declaration, and an editor shows them at each call

### [02.1]-[HOOKS]

`registerHooks` changes resolution and loading in the same thread, in the turn that calls it. Static imports of the registering module are already loaded, so import what the hooks should reach with `await import()`.

- Hooks registered last run first. `nextResolve` and `nextLoad` call the one before, down to Node's own
- Let the normal resolution fail first, then retry with another `parentURL`. Packages the author installed then win over ours
- `format: 'module-typescript'` in the context of `load` makes Node strip a file whatever its extension or package says

### [02.2]-[POSITIONS]

Errors record their call sites when they are made and format them when somebody first reads `stack`. An `Error` created in a function the author calls is therefore a cheap record of the author's line.

- `Error.prepareStackTrace` receives the call sites at that first read. Set it, read `stack` and restore it in one turn
- `getFileName()` gives a URL for modules and a path for CommonJS. Lines and columns start at one
- Skip frames of our own package and of `node:` to find the author's. Raise `Error.stackTraceLimit` from ten, as helpers can go deeper
- `setSourceMapsSupport(true)` applies to modules loaded after it. `findSourceMap(file)` then has their maps
- `findOrigin(line, column)` takes positions from one, as call sites have them. `findEntry` takes offsets from zero

## [03]-[TYPES]

### [03.1]-[INFERENCE]

Calls infer type arguments in a fixed order. Give the argument that decides a type an early place, and let the others follow.

- One type argument written by the caller ends inference for all. The rest take their defaults
- Arguments are read from left to right, and functions that have a parameter without annotation wait. What is known by then fixes their parameters
- Values infer the supertype among them, never their union, so `same(1, 'a')` is refused. Object literals infer the union of their shapes
- Without a candidate, a parameter silently becomes its default or `unknown`
- Mapped types over `keyof Row` infer `Row` backwards, so one member of a row types the callback beside it. An `as` clause ends that
- `Parameters`, `ReturnType` and `infer` see the last overload alone
- `T extends U ? A : B` runs per member of a union. `[T] extends [U]` compares the whole, and `[T] extends [never]` finds the empty one
- Since 7.1, `T` in such a branch is the member at hand. What was constrained to the whole union no longer fits it, so test it again there
- `Pick` and `Omit` make one record of a union's common keys. `T extends unknown ? Omit<T, Key> : never` keeps its cases

### [03.2]-[ASSIGNABILITY]

- Write operations of a public type as function-valued properties. Methods accept an implementation that takes fewer cases than its callers send
- Annotate an interface that gives (`out Message`) or takes (`in Message`) its parameter. The compiler holds the members to it (TS2636)
- Annotated variance also saves work, as the compiler then compares the arguments and not the members
- Parameters no member uses check nothing. Give one that exists for the checker an optional member under a `declare const …: unique symbol` key
- Type that member `(value: T) => void` where the value takes a `T` from its callers, and `T` where it supplies one
- Fresh object literals refuse unknown keys. The same object read from a variable passes
- `readonly` arrays do not fit mutable ones, so accept them where you only read. `readonly` properties fit mutable ones and protect nothing
- `as` compiles when either type fits the other, so it also narrows without proof

### [03.3]-[NARROWING]

- Assignments inside a callback do not reach the code around the call. After `let isDone = false`, that code reads `false` whatever the callback set
- Callbacks keep the narrowing of a `const`, and of a `let` after its last assignment. They lose it for a property of a mutable object
- Fields destructured together from a union stay related while nobody assigns them. A rest object loses its relation to the tag
- `'id' in item` proves text for `id?: string`, and still allows `undefined` for `id: string | undefined`
- `Job['id']` of an optional field includes `undefined`, so an option declared with it accepts an explicit one
- `filter((value) => value !== undefined)` narrows the array, and `filter(Boolean)` does not

### [03.4]-[COST]

Checking stops with TS2589, TS2590 or TS5114 at 100 nested instantiations, 1,000 steps of a tail-recursive conditional type, 5,000,000 instantiations in one statement or 100,000 members of a union.

- Extend an interface where records share fields. Its members are computed once, and a conflict is an error (TS2430)
- Intersections are expanded at each comparison and turn a conflict into `never`
- Put the recursive call of a conditional type in tail position, with its result in an accumulator parameter
- Interpolating unions in a template literal multiplies their sizes. Generate large sets of names from their schema
- Select one entry of a large map by a type parameter. Building the union of all entries first compares each of them
- `--extendedDiagnostics` counts types and instantiations, `--generateTrace` attributes them to files and `--pprofDir` profiles the compiler
- Add `--singleThreaded` for comparable numbers, as parallel checkers repeat the declarations they share

## [04]-[CHECKS]

Projects extend [`tsconfig.base.json`](../../tsconfig.base.json), and [`.oxlintrc.json`](../../.oxlintrc.json) turns on whole categories, performance and nursery rules included. These options and rules decide the form of code:

| [INDEX] | [CHECK]                                   | [REFUSES]                                   | [WRITE]                                        |
| :-----: | :---------------------------------------- | :------------------------------------------ | :--------------------------------------------- |
|  [01]   | `exactOptionalPropertyTypes`              | `{ delay: undefined }` for `delay?: string` | No key, or `\| undefined` in the option's type |
|  [02]   | `noUncheckedIndexedAccess`                | `rows[0].id`, `record[name].id`             | `for…of`, a default in the pattern, `Map`      |
|  [03]   | `noPropertyAccessFromIndexSignature`      | `reply.status` for a key nobody declared    | Decoded type                                   |
|  [04]   | `erasableSyntaxOnly`                      | `enum`, parameter property, `namespace`     | Table, assigned field, module                  |
|  [05]   | `typescript/no-unsafe-assignment` and kin | `any`, also from `JSON.parse`               | `unknown` at the source, then a decoder        |
|  [06]   | `no-await-in-loop`                        | `await` in `for…of` or `while`              | `Promise.all`, `Array.fromAsync`, recursion    |
|  [07]   | `unicorn/no-array-callback-reference`     | `items.map(read)`                           | `items.map((item) => read(item))`              |
|  [08]   | `typescript/no-confusing-void-expression` | `() => controller.abort()`                  | `() => { controller.abort(); }`                |
|  [09]   | `typescript/strict-boolean-expressions`   | Optional text or number as a condition      | `=== undefined`, as `''` and `0n` are values   |
|  [10]   | `typescript/no-floating-promises`         | Promise as a statement                      | `await`, or `void` where it cannot reject      |
|  [11]   | `typescript/switch-exhaustiveness-check`  | Missing case, also beside a `default`       | Every case                                     |
|  [12]   | `max-classes-per-file`                    | Second class in a module                    | Module of its own, or a function               |

- `for await…of` is exempt from row 06, as each round already waits for its source
- Narrowing by `as` and taking a method off its object pass without a finding, so prove them yourself
- Decorators pass `erasableSyntaxOnly` and end Node with a `SyntaxError`. Write a function that takes what they would wrap
- Fixtures state what an author must not be able to write as `// @ts-expect-error <reason>`, which fails once the error is gone

## [05]-[JSON]

Numbers are exact up to 2^53. `JSON.parse` rounds a longer integer before anyone sees it, and its digits survive in `source` alone.

- Decode in a reviver: `Number.isSafeInteger(value) ? value : BigInt(source)`, for a `source` of digits alone. `1e3` and `1.0` are numbers too
- Encode a bigint as `JSON.rawJSON(String(value))`. `JSON.stringify` throws on a plain one
- `JSON.stringify` writes `NaN` and infinities as `null`. Refuse them in the replacer, before a transaction or request starts
- Replacers get the result of `toJSON`, so a `Date` is already text there
- `Date` drops the digits after milliseconds. Keep the text of a timestamp that identifies a row
- `undefined` disappears as a field and becomes `null` in an array. Encode `[value]` where nothing is a valid result
- Types of what JSON returns test `toJSON` first, then primitives, arrays and objects, as a `Date` and an array are objects too
- Text can hold half a surrogate pair, which Rust and PostgreSQL refuse. Test `isWellFormed()`, or send `toWellFormed()`
- `Number('')` is zero and `Number('0x10')` is 16. Compare `String(number) === text` to accept canonical decimals alone

## [06]-[STREAMS_AND_ITERATORS]

Pipes deliver chunks that end anywhere, also inside a character and inside a message. Decode bytes with state, then split at the separator and keep the rest.

- `stream.setEncoding('utf8')` holds back an unfinished character. `chunk.toString()` turns both halves into `\ufffd`
- Split protocol lines at `\n` alone. `readline` also splits at `\r`, and from Node 24 at U+2028 and U+2029, which JSON text can contain
- Lines that end without `\n` come from a writer that stopped. Drop such a message, and keep such a line of diagnostics
- `for await` over a stream destroys it on `break` and on a throw. `stream.iterator({ destroyOnReturn: false })` leaves it to the next reader
- Iterator methods read their source once, on demand. A second chain over the same iterator goes on where the first stopped
- `find`, `some`, `every` and `take` close their source when they have the answer, which runs the `finally` and `using` of a generator
- Array methods skip holes. `Array.from`, `values` and `find` visit them as `undefined`

## [07]-[EVENT_LOOP]

Code runs in turns. All microtasks (`await`, `then`) of a turn run before the next timer, event or I/O, so a loop that awaits ready values starves I/O.

- Top-level `await` on a promise that nothing settles ends the process with status 13, after `beforeExit`
- `process.exit()` cuts off output that a pipe has not taken yet. Set `process.exitCode` and let the program end
- Where code of others keeps the program alive, exit in the callback of `stdout.write('', done)`, which waits for everything written before
- Children, servers and timers keep a process alive until `unref()`. Pipes of a child count apart, so call `process.unref(child.stdout)` too
- Listeners for `SIGTERM` or `SIGINT` replace the default end of the process. Remove yours when the drain starts, so that a second signal ends it
- Emitters warn at more than ten listeners for one event. Share one listener on `process` among all users of it
- `emit` calls listeners at once, in order, and ignores what they return. An `async` listener that fails is a rejection without a handler
- `once(emitter, event)` listens from the moment of the call and rejects on `error`. Call it before the action that causes the event

`AsyncLocalStorage.run` gives a value to a callback and to all async work it starts. Work started by an earlier attempt still reads its own old value, so compare the ID in it with the current one. Event listeners see the store of whoever emits.

### [07.1]-[SIGNALS]

- `AbortSignal.any` takes the first reason among its sources. `throwIfAborted()` throws the reason itself, which can be any value
- Functions of Node reject with an `AbortError` that has the reason as its `cause`. `fetch` rejects with the reason itself
- `addAbortListener` returns a disposable registration. It calls a listener one microtask later if the signal is already aborted

### [07.2]-[DISPOSAL]

- `using` and `await using` skip `undefined`, so an optional resource needs no branch
- Stacks take a disposable with `use`, a value and its release with `adopt` and an action with `defer`. Disposing one again does nothing
- Children, servers, timers, file handles and temporary folders (`mkdtempDisposable`) are disposable already
- Disposing a child sends `SIGTERM` and waits for nothing

## [08]-[CHILD_PROCESSES]

Programs block once a pipe is full, and a parent that waits for the end first waits forever. Read both outputs, send the input and wait for `close` at the same time:

```ts
import { spawn } from 'node:child_process';
import { addAbortListener, once } from 'node:events';
import { Readable } from 'node:stream';
import { text } from 'node:stream/consumers';
import { pipeline } from 'node:stream/promises';

const run = async (command: string, args: readonly string[], input: string, signal: AbortSignal) => {
    signal.throwIfAborted();
    const child = spawn(command, args, { stdio: ['pipe', 'pipe', 'pipe'] });
    using _stopping = addAbortListener(signal, () => { child.kill(); });
    const [stdout, stderr] = await Promise.all([
        text(child.stdout),
        text(child.stderr),
        pipeline(Readable.from([input]), child.stdin).catch((error: unknown) => error),
        once(child, 'close'),
    ]);
    signal.throwIfAborted();
    return { stdout, stderr, status: child.exitCode, signal: child.signalCode };
};
```

Programs may end without reading their input, so a failed write is no failure of the run. The listener asks the program to stop, and `run` still returns after its end. With the `signal` option of `spawn`, `once` rejects at the abort, while the program can go on for as long as it likes.

| [INDEX] | [EVENT] | [MEANING]                                                                     |
| :-----: | :------ | :---------------------------------------------------------------------------- |
|  [01]   | `spawn` | Program started                                                               |
|  [02]   | `error` | Program could not start or be signalled, or the `signal` option was aborted   |
|  [03]   | `exit`  | Program ended with a status or by a signal. Its pipes can still hold output   |
|  [04]   | `close` | All pipes closed too. The only event after `error` when the program never ran |

- Processes that the program leaves behind keep its pipes, so `close` waits for them. After `exit`, limit that wait and destroy the pipes
- When a reader fails, kill the child, call `resume()` on the pipe it left and wait for `close` before the failure goes on
- `killed` says that a signal was sent, also by the `timeout` option, and nothing about the end
- Children end by `status` or by `signal`, and the other one is `null`. Programs that handle the signal end with a status
- Writes to a child that closed its input raise `EPIPE` on `stdin`. Without an `error` listener there, it ends the parent
- `write` returns `false` when its buffer is full and accepts the text anyway. `pipeline` waits, and `write` in a loop fills the memory
- Variables set to `undefined` in `env` are left out
- Missing folders in `cwd` report `ENOENT` for the program

Workers and the engine exchange messages in both directions for as long as the child lives:
- One reader owns `stdout` and goes on while handlers run, as they wait for replies that only it delivers
- `stdin.write` queues whole frames in order, so all handlers share it. Its `error` listener does nothing, as the end of the output reports the loss
- End in order: ask for the shutdown, let the handlers send their last frames, read until the child confirms, call `stdin.end()` and wait for `close`

`process.execve` replaces the running program and keeps its process ID and standard streams. No `exit` handler runs, and it throws when the file cannot be started. A launcher that uses it passes on signals and exit status without code for either.

## [09]-[COMPILER_API]

[Discovery](../../crates/definition/configuration/discovery/) asks the compiler of an app where a generated file belongs, before that file exists. `typescript/sync` answers in the same turn. It starts the native compiler as a process, so close the client with `using` in a program that goes on.

Callbacks under `fs` replace what the compiler sees of the disk. An invented folder listing makes it apply the project's own `files`, `include` and `exclude` to a file nobody wrote yet. Matching those patterns by hand repeats the compiler and misses `${configDir}`, inherited options and defaults.

- `serverFS.useOS` from `typescript/fs` hands a callback, or one answer of it, back to the disk. Leave reading of configurations there
- Callbacks run while the compiler waits for them, so they must not call the client
- `parseConfigFile` returns options and files after `extends`. Its `raw` is what the file itself states
- `readConfigFile` reports a syntax error of the file. TS18002 and TS18003 say that a project has no files yet, which is expected before generation
- Apps may still state `baseUrl`, `outFile`, `target: es5`, `moduleResolution: node10` or `esModuleInterop: false`, which version 7 refuses (TS5108)
- `typescript` itself exports its version alone. Tools of an app that load the former API from it need version 6 beside ours
- Load the client from the app with `createRequire`, and use members of 7.1 alone. `typeof import('typescript/sync')` types it and loads nothing

## [10]-[DEBUGGING]

Node evaluates an expression at a line of a running program, without a change to the source:

```sh
node inspect --probe <file>:<line> --expr '<expression>' <program> <arguments>
```

It prints the value at each hit and goes on. Lines are those of the TypeScript source, as stripped types leave them in place.

- `--cond '<expression>'` selects hits and `--max-hit <count>` ends them. `--json` prints one record for the whole run
- State `--probe` and `--expr` again for each further line
- At the `return` of a function with a destructured parameter, its locals have ended. Probe an earlier statement, or the parameter
- `--pid <pid>` reaches a program that already runs, such as a worker under the engine

[Node](https://nodejs.org/api/) · [Module hooks](https://nodejs.org/api/module.html) · [Type stripping](https://nodejs.org/api/typescript.html) · [Modules](https://www.typescriptlang.org/docs/handbook/modules/reference.html) · [TypeScript 7.1](https://devblogs.microsoft.com/typescript/announcing-typescript-7-1/) · [Lint rules](https://oxc.rs/docs/guide/usage/linter/rules.html) · [Browser support](https://web-platform-dx.github.io/web-features/)
