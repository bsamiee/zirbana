# [API]

Publish complete operations with the choices, results and recovery a caller needs. Show one operation from installation through completion in the package README. When deployment assembles steps that outside callers need together, give the capability an operation that owns those steps.

## [01]-[INPUTS]

- Give callers constructors for values they choose. Return issued identifiers from discovery or creation and keep the account or host that scopes them
- Give an operation the receiver that owns its state. Use a free function for a calculation across independent inputs
- Use cases for mutually exclusive modes and fields for independent choices. Derive consequences where the operation owns the rule
- Distinguish omission, an empty selection and a request for a default
- Retain units, currency and scope in values. Expose caller-controlled limits and state defaults where their meaning is defined
- Decode text at the boundary and carry typed values through planning and execution

## [02]-[OUTCOMES]

- Distinguish an absent resource from a failed read. Return a receipt for pending work and ready values when their prerequisites hold
- Distinguish an unchanged resource, a refused request and an unknown result after dispatch. Give callers the identity needed to recover
- Return the source failure directly when it identifies the operation. Add a type or case when the caller gains a recovery choice
- Retain the source, subject and any available request ID or retry advice. Preserve the primary failure when cleanup fails
- Report definition faults together with source positions. Elsewhere, return the first failure and retain completed results
- Attach per-item failures to their resource identity when a caller can continue. End the sequence with a failure when its producer stops

## [03]-[OWNERSHIP]

- Give connections, leases, listeners and child processes an owner with an explicit lifetime
- Borrow inputs used within a call and transfer values the result needs later
- Expose cancellation and completion on the operation's owner. Define which work can continue after cancellation and how callers collect its outcome
- Await release before returning from the operation that acquired a scoped resource
- Expose explicit shutdown when release can fail after ownership transfers

## [04]-[DISTRIBUTIONS]

Rust definition types own the document schema and builder annotations. `cargo xtask generate` renders TypeScript and Python declarations through `definition/bindings`, the connection types of Rust and .NET through `definition/configuration`, and the fingerprint of the worker protocol into each SDK. From .NET, `Zirbana.Engine` runs the engine, queue handlers and fixtures. `Zirbana` supplies jobs and the connection types generated C# code shares with libraries. [App configuration](../design/definition.md)

- Emit the same document shape across languages, preserving optional fields, tags, references and each declaration's source location
- Change a generated declaration at its schema or generator. Keep each language's evaluation and process API with that SDK
- Publish declarations and runtime files for each TypeScript `exports` path. Declare runtime dependencies in `package.json`
- Use publicly accessible type names in exported TypeScript signatures
- Include `py.typed` with the Python package's annotations and list the supported names in `__all__`
- Expose the result types a .NET caller must read or match. Use factories where construction must maintain an invariant
- Package the engine for each supported OS and architecture
- Preserve exit status and send machine-readable output and diagnostics on separate streams

[Node package entry points](https://nodejs.org/api/packages.html#package-entry-points) · [Python type distribution](https://typing.python.org/en/latest/spec/distributing.html)
