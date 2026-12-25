# [RUST]

`rust-toolchain.toml` selects a nightly toolchain. Use its language and library features, unstable ones included, where they express the contract directly.

## [01]-[CARGO]

- Make an optional implementation with dependencies of its own an additive feature, such as `aws` of `zirbana-dns`, through `dep:<package>`
- Gate the implementation together with its exports. Shared request types and traits stay available, so calls to one provider compile beside any other
- Keep language feature attributes in the targets that use them
- Declare a dependency feature in the package that uses it
- Give packaged path dependencies registry versions. Include embedded assets, and name the toolchain a consumer needs

Builds of this workspace enable the features of all members together, which hides a feature that one package forgot to declare. This command builds each package with its own features, as a consumer does:

```sh
cargo check --workspace --config 'resolver.feature-unification="package"'
```

## [02]-[PUBLIC_TYPES]

- Keep implementation modules private by default. Open a public path to the types, operations and traits a caller uses together
- Select single `pub use` items for types used often, or for an item of a private module
- Give each input, error and associated type a path a caller can name. Depend directly on a package whose types appear in the public contract
- Use the smallest scope that includes the readers of an item. Keep fields private when a write must preserve a relationship between them
- Use distinct types for incompatible identities. `Id<const KIND: Kind>` separates app and machine IDs, and shares parsing and representation
- Use `#[non_exhaustive]` for a public enum that can grow, such as `Provider`
- Keep an unknown wire value when a provider can add cases, as `Engine::Other(String)` of `managed-databases` does
- Use `default_field_values` for defaults in Rust initializers, and keep them equal to the defaults in the document schema
- Use `type_changing_struct_update` when a change of one field changes the type, as in `Observation::map`

## [03]-[DISPATCH_AND_BORROWING]

- Take a closure for one supplied decision, and a trait for operations that share a contract
- Seal a trait when only its owner can uphold it
- Use generics for static dispatch, and a trait object when the caller chooses the implementation at runtime
- Return `impl Trait` when callers need its bounds alone, and a named associated type when they must constrain the result themselves
- Limit what an opaque return captures with `use<…>`. `Docker::open_stream` returns `use<>`, so its stream outlives the borrow of the client
- Use an associated type with a lifetime when the return borrows storage of the receiver
- Take `AsyncFnOnce`, `AsyncFnMut` or `AsyncFn`, by call pattern, when the future of the call borrows arguments or captures
- Box the future of a large operation at its entry point. Each package that awaits an `async fn` compiles its body and everything it awaits
- State whether the future of a method can move to another thread, with `Send` in its return type or with return type notation at the caller

Two traits show the choice on threads. `ZoneClient` holds the `ZoneProvider` its caller chose, as a trait object. `#[async_trait]` erases the type of its futures and requires `Send`, so a caller can spawn an operation on any runtime. `Request::answer` of `deployment` returns a `LocalBoxFuture`, which stays on the thread that called it.

## [04]-[SUSPENSION]

- Take a coherent snapshot before you await external work. Apply the answer to its original request or lease, as `Input::Leased` holds both
- When a match scrutinee would hold a guard across an await, end the guard with a block first
- In a `select!` loop, keep the partial request or read state that a future dropped by another branch needs to resume
- Reserve channel capacity before you give up a pending value, when a cancelled send must leave it with its caller
- Keep the original key on unordered futures. Stop waiting on independent effects only if each can be abandoned or recovered
- Bound work where its resource is held, and keep the permit through the request, stream or payload it limits
- Move blocking operations off the runtime workers
- Use fallible lazy initialization (`get_or_try_init`) for reads and repeatable creation. A failure leaves the cell empty for the next attempt

[Ownership](API.md#03-ownership) has the rules on tasks, cancellation and release.
