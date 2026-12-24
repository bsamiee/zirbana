# [RUST]

`rust-toolchain.toml` selects nightly. Cargo manifests select the edition and dependency features. Use the selected toolchain's language and library features where they express the contract directly.

## [01]-[CARGO]

- Specify library and binary targets in their owning manifests. Keep language feature attributes in the targets that use them
- Give optional implementations additive features. Use `dep:<package>` for optional dependencies and gate implementations with their exports
- Keep shared request types and traits available across provider selections. Enabling one provider preserves calls to another
- Declare dependency features in the package that uses them. A consumer building one package may enable fewer features than a workspace build
- Give packaged path dependencies registry versions. Include embedded assets and identify the toolchain a consumer needs for the package

[Cargo features](https://doc.rust-lang.org/nightly/cargo/reference/features.html) · [Cargo dependency sources](https://doc.rust-lang.org/nightly/cargo/reference/specifying-dependencies.html#multiple-locations)

## [02]-[PUBLIC_TYPES]

- Keep implementation modules private by default. Open a public path to the types, operations and traits a caller uses together
- Select individual `pub use` items for frequently used types or to expose an item from a private module
- Give the caller a nameable path for each input, error and associated type. Declare dependencies that appear in the public contract directly
- Use the smallest scope that includes the readers of an item. Keep fields private when writes must preserve a relationship between them
- Use distinct types for incompatible identities. `Id<const KIND: Kind>` distinguishes project identifiers while sharing parsing and representation
- Use `#[non_exhaustive]` for public cases that can grow. Preserve unknown wire values when the provider can add cases
- Use `default_field_values` for defaults in Rust initializers. Keep serialized defaults consistent with the document schema
- Use `type_changing_struct_update` to preserve compatible fields during a transition whose changed field carries the next state

[Rust visibility](https://doc.rust-lang.org/nightly/reference/visibility-and-privacy.html) · [Cargo compatibility](https://doc.rust-lang.org/nightly/cargo/reference/semver.html) · [Default field values](https://doc.rust-lang.org/nightly/unstable-book/language-features/default-field-values.html) · [Type-changing updates](https://doc.rust-lang.org/nightly/unstable-book/language-features/type-changing-struct-update.html)

## [03]-[DISPATCH_AND_BORROWING]

- Use a closure for one supplied decision and a trait for operations that must share a contract. Seal a trait when only its owner can uphold it
- Use generics for static dispatch and a dyn-compatible trait when a client selects interchangeable implementations at runtime
- Return `impl Trait` when callers rely on the declared bounds. Use a named associated type when callers need to constrain the result themselves
- Use `use<…>` to limit captures in an opaque return. Use a lifetime-indexed associated type when the return borrows reusable receiver storage
- Use `AsyncFnOnce`, `AsyncFnMut` or `AsyncFn` when the call's future borrows arguments or captures. Select the trait by call pattern
- Box the future of a large operation at its entry point. Each package that awaits an `async fn` compiles its body and everything it awaits
- State whether method futures support spawning across threads
- Require `Send` in the method's return contract or use return type notation to constrain the future at the caller

`Zones` holds a `ZoneProvider` chosen by the caller. Its `#[async_trait]` methods erase the future's type and require `Send`, so a caller can spawn an operation on any runtime. The trait requires `Send + Sync` of the provider itself.

[Trait objects](https://doc.rust-lang.org/nightly/reference/items/traits.html#dyn-compatibility) · [Opaque return types](https://doc.rust-lang.org/nightly/reference/types/impl-trait.html) · [Closure traits](https://doc.rust-lang.org/nightly/reference/types/closure.html) · [Async trait futures](https://docs.rs/async-trait/latest/async_trait/#non-threadsafe-futures) · [Return type notation](https://doc.rust-lang.org/nightly/unstable-book/language-features/return-type-notation.html)

## [04]-[SUSPENSION]

- Take a coherent snapshot before awaiting external work. Apply completion to its original request or lease
- End guard lifetimes with a block before awaiting when a match scrutinee retains them
- In a `select!` loop, retain any partial request or read state required to resume a future dropped by another branch
- Reserve channel capacity before taking ownership of a pending value when cancelling a send must leave the value with its caller
- Keep the original key on unordered futures. Stop waiting on independent effects only if each can be abandoned or recovered
- Bound independent work where its resource is held. Keep the permit through the request, stream or payload it limits
- Own spawned tasks until their intended completion. Dropping a Tokio `JoinHandle` detaches its task
- Move blocking operations off runtime workers. Keep ownership of the result because blocking work can continue after the waiting future is cancelled
- Use an explicit result-bearing shutdown for work that can fail or must be awaited. Use `Drop` for local synchronous release
- Use fallible lazy initialization for reads or repeatable creation. Failure leaves the cell empty for later retries

[Tokio selection](https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety) · [Channel capacity](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Sender.html#method.reserve) · [Task ownership](https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html) · [Blocking tasks](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html) · [Fallible initialization](https://docs.rs/tokio/latest/tokio/sync/struct.OnceCell.html#method.get_or_try_init) · [Rust temporary scopes](https://doc.rust-lang.org/nightly/edition-guide/rust-2024/temporary-tail-expr-scope.html)
