# [RUST]

[`rust-toolchain.toml`](../../rust-toolchain.toml) selects the workspace nightly. Use [Rust program design](../rust/Rust.md) or its [searchable edition](../rust/Rust.html) for language features and [Rust architecture](../architecture/Rust.md) for crate boundaries and public paths.

## [01]-[CARGO]

[`zirbana-dns`](../../crates/networking/dns/Cargo.toml) groups the Route 53 client and its account support under `aws`. The same feature enables the implementation, its public path and the test targets that need it. Consumers can use the shared zone types and traits without enabling a provider.

- Keep language feature attributes in the targets that use them
- State in a member only what it adds to the [workspace table](../../Cargo.toml), by the rules for [features](../architecture/Rust.md#06-features)
- List each test package that has a suite as a member. Cargo adds the others on its own while a member depends on them
- Give packaged path dependencies registry versions. Include embedded assets and name the toolchain a consumer needs

[`.cargo/config.toml`](../../.cargo/config.toml) unifies dependency features across the workspace even with `-p <package>`. Another member can supply a feature a package forgot to declare. Set `CARGO_RESOLVER_FEATURE_UNIFICATION=selected` on a command that selects only that package to isolate its feature requests.

## [02]-[PUBLIC_TYPES]

- [`Id<const KIND: Kind>`](../../crates/definition/project/reference.rs) separates app and machine IDs while sharing their parser
- Use `#[non_exhaustive]` for open enums such as `zirbana_accounts::Provider`. Keep closed enums such as `SettingValue` exhaustive
- Give each operation the state it requires. Consume a handle when the operation ends its lifetime
- Keep an unknown wire value when a provider can add cases, as `Software::Other(String)` of `managed-databases` does
- State a default once, as `field: T = value` (`default_field_values`). `#[record]` gives it to the decoder and the schema of a declaration too
- Default a callback to `None` where generic or async code builds the struct. rustc gives other crates no MIR of a closure default
- Declare what stands for an object with `#[record(managed)]`, which adds its `origin` and `options`

## [03]-[DISPATCH_AND_BORROWING]

[`ZoneClient`](../../crates/networking/dns/zones.rs) can hold an `Arc<dyn ZoneProvider>` chosen at runtime. The provider's `#[async_trait]` methods return boxed `Send` futures that can borrow the client and request. To spawn one with `tokio::spawn`, move owned inputs into the task and await the call there. The task and its output must both be `Send + 'static`.

[`Operation::perform`](../../crates/infrastructure/deployment/requests.rs) is a plain `async fn` without a promise of `Send`. A caller awaits it locally while its `Reply` borrows the writer. The associated type `Report<'answer>` lets an operation [lend its reports](../rust/Rust.md#041-lent_items). Most answer once, with the report their call returns, and the row that declares them sends it. [Futures](../rust/Rust.md#051-bounds) has the bounds for callbacks and for `Send`.

- Keep static dispatch when the caller knows the implementation. Box a future for type erasure, recursion or a measured size problem
- Keep only type-dependent work generic. Share the concrete work across instantiations

## [04]-[SUSPENSION]

- Take a coherent snapshot before you await external work. Apply the answer to its original request or lease, as `Input::Updated` holds both
- In a `select!` loop, keep the partial request or read state that a future dropped by another branch needs to resume
- Keep the original key on unordered futures. Stop waiting on independent effects only if each can be abandoned or recovered
- Bound independent work where its resource is held, and keep the permit through the request, stream or payload it limits
- Move blocking operations off the runtime workers
- Reserve `get_or_try_init` for repeatable work. A failed initializer leaves the cell empty even if a remote change took effect

[Cancellation](../rust/Rust.md#052-cancellation) says which waits lose nothing, and [ownership](API.md#04-ownership) has the rules on tasks and release.
