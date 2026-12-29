# [RUST]

[`rust-toolchain.toml`](../../rust-toolchain.toml) selects the workspace nightly. Use [Rust program design](../rust/Rust.md) or its [searchable edition](../rust/Rust.html) for language features and [Rust architecture](../architecture/Rust.md) for crate boundaries and public paths.

## [01]-[CARGO]

[`zirbana-dns`](../../crates/networking/dns/Cargo.toml) groups the Route 53 client and its account support under `aws`. The same feature enables the implementation, its public path and the test targets that need it. Consumers can use the shared zone types and traits without enabling a provider.

- Keep language feature attributes in the targets that use them
- Give packaged path dependencies registry versions. Include embedded assets and name the toolchain a consumer needs

[`.cargo/config.toml`](../../.cargo/config.toml) unifies dependency features across the workspace even with `-p <package>`. Another member can supply a feature a package forgot to declare. Set `CARGO_RESOLVER_FEATURE_UNIFICATION=selected` on a command that selects only that package to isolate its feature requests.

## [02]-[PUBLIC_TYPES]

- [`Id<const KIND: Kind>`](../../crates/definition/project/reference.rs) separates app and machine IDs while sharing their parser
- Use `#[non_exhaustive]` for open enums such as `zirbana_accounts::Provider`. Keep closed enums such as `DocumentError` exhaustive
- Give each operation the state it requires. Consume a handle when the operation ends its lifetime
- Keep an unknown wire value when a provider can add cases, as `Software::Other(String)` of `managed-databases` does
- Use `default_field_values` for defaults in Rust initializers, and keep them equal to the defaults in the document schema
- Use `type_changing_struct_update` when a change of one field changes the type, as in `Observation::map`

## [03]-[DISPATCH_AND_BORROWING]

[`ZoneClient`](../../crates/networking/dns/zones.rs) can hold an `Arc<dyn ZoneProvider>` chosen at runtime. The provider's `#[async_trait]` methods return boxed `Send` futures that can borrow the client and request. To spawn one with `tokio::spawn`, move owned inputs into the task and await the call there. The task and its output must both be `Send + 'static`.

[`Request::answer`](../../crates/infrastructure/deployment/requests.rs) uses `#[async_trait(?Send)]`. A caller can await it locally while it borrows the reply writer. Its associated type `Item<'answer>` lets each request choose an answer that borrows data for the duration of a reply.

- Keep static dispatch when the caller knows the implementation. Box a future for type erasure, recursion or a measured size problem
- Keep only type-dependent work generic. Share the concrete work across instantiations
- Use a higher-ranked bound when a callback must accept every borrow its caller supplies. Tie borrowed results to that call
- Use `AsyncFnOnce`, `AsyncFnMut` or `AsyncFn` by call pattern when the future borrows arguments or captures
- Use return type notation when a generic caller needs `Send` on one method's future and local callers can do without it

## [04]-[SUSPENSION]

- Take a coherent snapshot before you await external work. Apply the answer to its original request or lease, as `Input::Leased` holds both
- In a `select!` loop, keep the partial request or read state that a future dropped by another branch needs to resume
- Reserve channel capacity before you give up a pending value, when a cancelled send must leave it with its caller
- Keep the original key on unordered futures. Stop waiting on independent effects only if each can be abandoned or recovered
- Bound independent work where its resource is held, and keep the permit through the request, stream or payload it limits
- Move blocking operations off the runtime workers
- Reserve `get_or_try_init` for repeatable work. A failed initializer leaves the cell empty even if a remote change took effect

[Ownership](API.md#03-ownership) has the rules on tasks, cancellation and release.
