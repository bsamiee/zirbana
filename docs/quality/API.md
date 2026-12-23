# [API]

Design public APIs around complete operations. A caller renting a machine needs discovery, price, creation, adoption, observation and deletion.

## [01]-[CALLERS]

Start from the package a caller imports. Follow each input back to its source and each result forward to the decision it feeds.

| [INDEX] | [CALLER_NEEDS]    | [EXPOSE]                                        | [KEEP_PRIVATE]                      |
| :-----: | :---------------- | :---------------------------------------------- | :---------------------------------- |
|  [01]   | Choose a resource | Discovery, identity and capabilities            | Registry, cache and platform lookup |
|  [02]   | Create a value    | Constructor accepting valid inputs              | Storage and derived fields          |
|  [03]   | Select behavior   | Policy, independent options and units           | Branches implementing each choice   |
|  [04]   | Use a result      | Operations, projections and cases               | Intermediate representations        |
|  [05]   | Recover           | Distinct failures and the data each holds       | Translation of wire errors          |
|  [06]   | Finish work       | Completion, cancellation and ownership transfer | Locks, callbacks and release order  |

When a sibling crate combines private steps to do work an outside caller needs, the owning crate exposes that operation. Capabilities stay public without a local caller.

- Show the first use in the README: construct, act, handle a failure. Imports it needs are the entry points, and other public items justify themselves
- Give every package one shape: a primary type at the root, operations as methods on it, failures beside them
- Keep a public module for a subject a caller browses. A module one caller reaches through is private

## [02]-[INPUTS]

- Put an operation on the value holding the state it reads, changes or consumes, named for its result
- Give mutually exclusive modes separate cases, each with the inputs its mode requires
- Distinguish an omitted choice, an explicit empty value and a request for the default
- Hold units, currency, region and account in the value crossing the call
- Resolve a default where its meaning is known and pass the resolved choice onward
- Take limits, timeouts and concurrency from the caller, the protocol or the target. No constant of ours stands in for one
- Decode text once into the type it stands for. No later step reads its spelling

## [03]-[RESULTS]

- Return absence for a lookup with no match. Keep a failed lookup apart from an empty one
- Give each outcome the data valid in that state. A pending operation has no resource and a finished one owns it
- Report a failure on its item when the rest can continue
- Preserve the original failure when cleanup fails
- Return the provider's identifiers, request ID and retry advice with its failures

## [04]-[LIFETIMES]

- Tie a connection, lock, listener or child process to a value whose end releases it
- Borrow storage for work finished within the call. Transfer or copy what outlives it
- Keep state transitions under one owner, and take one snapshot before suspension
- Define what cancellation leaves behind for each external effect

## [05]-[EXTENSION]

Give a capability with more than one implementation a trait beside its shared types, and each implementation its own module. Adding an implementation edits its module and one registration, never a `match` at each operation.

- State the contract every implementation satisfies, and test it once over all of them
- Let an implementation report an unsupported operation through its declared capabilities before any effect
- Keep provider types inside the provider module. Callers receive the shared type and the raw identifier

## [06]-[LANGUAGES]

| [INDEX] | [LANGUAGE] | [RULE]                                                                                          |
| :-----: | :--------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Rust       | Each public item has a path through a public module or a selected `pub use`                     |
|  [02]   | TypeScript | Name the public type at its declaration, and declare dependencies per `exports` subpath         |
|  [03]   | Python     | List public names in `__all__`, include `py.typed`, and keep generated modules private          |
|  [04]   | C#         | Public cases have public types and readable properties, and factories enforce their invariants  |
|  [05]   | SQL        | Desired tables, keys and checks sit in the schema, and a rename or removal is stated explicitly |

One declaration in the definition model produces the same document from every language.
