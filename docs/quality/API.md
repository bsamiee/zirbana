# [API]

Publish whole operations, with the choices, results and recovery a caller needs. Show one in the package README, from installation to completion.

## [01]-[CALLERS]

Start from the path a caller imports. Follow each input back to its source and each result forward to the decision the caller makes with it.

| [INDEX] | [CALLER_NEEDS]    | [EXPOSE]                                    | [KEEP_PRIVATE]                        |
| :-----: | :---------------- | :------------------------------------------ | :------------------------------------ |
|  [01]   | Choose a resource | Discovery, identity and capabilities        | Registry, cache and platform lookup   |
|  [02]   | Create a value    | Constructor or factory with valid inputs    | Storage and derived fields            |
|  [03]   | Select behavior   | Policy, independent options and units       | Branches that implement each choice   |
|  [04]   | Use a result      | Operations, projections and cases           | Intermediate representations          |
|  [05]   | Recover           | Distinct failures and the data each carries | Translation of provider errors        |
|  [06]   | Finish work       | Completion, cancellation and transfer       | Locks, callbacks and order of release |

- Read what sibling modules do with privileged access
- When sibling modules combine private steps for work a caller needs, publish that operation and keep its steps private
- Judge a public name by what a program outside this repository needs. A step of another operation is private
- Give operations that differ by one input a single name with that parameter. Functions sharing a first argument are missing methods of its type

## [02]-[INPUTS]

- Let callers construct the values they choose. Return an ID a provider issues from discovery or creation, with its account or host
- Put an operation on the value that owns its state. Use a free function for a calculation across independent inputs
- Use variants for mutually exclusive modes (`InitialPosition`) and fields for independent choices
- Keep omission, an empty selection and a request for the default apart. `ZoneClient::records` reads all for `None` and nothing for an empty set
- Keep unit, currency and scope with a value, as `UnitPrice` does with `currency`, `measure` and `per`
- Take deadlines and concurrency from the caller, within the limits of the provider. State a default where its meaning is defined
- Decode text at the boundary. Keep IDs, units and status typed through planning and execution. Render them at the output boundary

## [03]-[OUTCOMES]

- Keep absence apart from a failed read. [`existing`](../../crates/hosts/filesystem/lib.rs) maps `NotFound` and `NotADirectory` to `None`
- Keep an unknown capacity or price apart from zero, as `Hardware::memory_bytes` does with `None`
- Return a receipt for pending work (`Submission`), and a ready value only when its prerequisites hold
- Tell an unchanged resource, a refused request and an unknown result after dispatch apart, with the identity a caller needs to recover
- Return the source error itself when it names the operation. Add a type or case only when it gives the caller another way to recover
- Keep the source and subject of an error, with any path, request ID or retry advice. A failed cleanup never replaces the first failure
- Report all faults of a definition together, with source positions. Elsewhere, return the first failure and keep the completed results
- When a caller can continue, attach each failure to the identity of its item. End the sequence with a failure when its producer stops

## [04]-[OWNERSHIP]

- Give connections, leases, listeners, child processes and tasks an owner with an explicit lifetime. A dropped `JoinHandle` detaches its task
- Put cancellation and completion on that owner. State what continues after cancellation, as blocking work does, and how to collect its outcome
- Await the release of a scoped resource before the operation that acquired it returns
- When release can fail or needs an await, publish a method that returns its result. Use `Drop` for local synchronous release

[`Forward::close`](../../crates/hosts/ssh/forwarding.rs) consumes the SSH forwarding handle, requests cancellation and awaits the serving task. Dropping the handle requests cancellation alone. Only `close` returns the outcome of the task.

## [05]-[DISTRIBUTIONS]

Rust types own the document schema, the text of the builders and the worker protocol. `cargo xtask generate` writes them into the SDKs.

- Change a generated file at its schema or generator. Each SDK keeps its own evaluation and process API
- Emit one document shape from every language, with optional fields, tags, references and source locations
- Publish declarations and runtime files for each path in the `exports` of a TypeScript package, and its runtime dependencies in `package.json`
- Use names a caller can import in exported TypeScript signatures
- Include `py.typed` in the Python package, and list the supported names of each module in `__all__`
- Publish the result types a .NET caller reads or matches. Use a factory where construction must keep an invariant
- Put what runs the engine in `Zirbana.Engine`. `Zirbana` has connection types and jobs for apps without it
- Package the engine for each supported operating system and architecture. Pass on its exit status
- Keep machine-readable output and diagnostics on separate streams
