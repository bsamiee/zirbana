# [API]

A package publishes whole operations, with the choices, results and recovery a caller needs. Its README shows one operation from installation to completion.

## [01]-[INPUTS]

- Let callers construct the values they choose. Return an ID that a provider issues from discovery or creation, with the account or host it belongs to
- Put an operation on the value that owns its state. Use a free function for a calculation across independent inputs
- Use cases for modes that exclude each other and fields for independent choices. `InitialPosition` of a stream is `Start`, `End` or `At(u64)`
- When one choice follows from another, derive it in the operation that owns the rule
- Keep omission, an empty selection and a request for the default apart. `ZoneClient::records` reads all for `None` and nothing for an empty set
- Keep unit, currency and scope with a value, as `Price` does with `currency`, `measure` and `period`
- Take deadlines, concurrency and other limits from the caller, within those of the provider. State a default where its meaning is defined
- Decode text at the boundary. Planning and execution work with typed values

## [02]-[OUTCOMES]

- Keep absence apart from a failed read. [`existing`](../../crates/hosts/filesystem/lib.rs) returns `None` for a missing path and every other failure as it is
- Treat a missing path as absence only where the operation allows it. Every other I/O failure keeps the path
- Keep an unknown capacity or price apart from zero. `Hardware::memory_bytes` is `None` when a supplier states none
- Return a receipt for pending work, such as `Submission`, and a ready value only when its prerequisites hold
- Tell an unchanged resource, a refused request and an unknown result after dispatch apart, with the identity a caller needs to recover
- Return the source error itself when it names the operation. Add a type or case only when it gives the caller another way to recover
- Keep the source and subject of an error, with any request ID or retry advice. When cleanup fails as well, the first failure stays the primary one
- Report all faults of a definition together, each with its source position. Elsewhere, return the first failure and keep the completed results
- When a caller can continue, attach each failure to the identity of its item. When the producer stops, end the sequence with its failure

## [03]-[OWNERSHIP]

- Give connections, leases, listeners, child processes and tasks an owner with an explicit lifetime
- A dropped `JoinHandle` detaches its task. Hold an `AbortOnDropHandle` or a `TaskTracker` until the task has ended
- Put cancellation and completion on that owner. State what continues after cancellation, and how a caller collects the outcome
- Blocking work continues when the future that waits for it is cancelled, so keep an owner for its result
- Release a scoped resource, and await the release, before the operation that acquired it returns
- When release can fail or needs an await, publish a method that returns its result, such as `Forward::close` of `hosts/ssh`
- Use `Drop` for local synchronous release

## [04]-[DISTRIBUTIONS]

The Rust types of `definition/project` own the document schema and the text of the builders. `cargo xtask generate` writes what the SDKs take from Rust:

| [INDEX] | [OUTPUT]                               | [SOURCE]                   |
| :-----: | :------------------------------------- | :------------------------- |
|  [01]   | TypeScript and Python builders         | `definition/bindings`      |
|  [02]   | Rust and .NET connection types         | `definition/configuration` |
|  [03]   | Worker protocol fingerprint, every SDK | `messaging/jobs`           |

- Change a generated file at its schema or generator. The evaluation and process API of a language belongs to its SDK
- Emit one document shape from every language: optional fields, tags, references and the source location of each declaration
- Publish declarations and runtime files for each path in the `exports` of a TypeScript package. Declare its runtime dependencies in `package.json`
- Use names a caller can import in exported TypeScript signatures
- Include `py.typed` in the Python package, and list the supported names of each module in `__all__`
- Publish the result types a .NET caller reads or matches. Use a factory where construction must keep an invariant
- Put what runs the engine, queue handlers and fixtures in `Zirbana.Engine`. `Zirbana` holds connection types and jobs, for apps without an engine
- Package the engine for each supported operating system and architecture
- Pass on the exit status of the engine. Keep machine-readable output and diagnostics on separate streams
