# [RUST]

Design packages around operations callers can complete. Cargo resolves and distributes packages. A package groups targets, and each target has its own crate root and module tree. Public paths, trait implementations and macro expansions define the Rust contract across those trees.

Use [architecture](../ARCHITECTURE.md) for package responsibilities, [API design](../quality/API.md) for caller contracts and [file organization](../quality/FileOrganization.md) for source layout. Use `rust:build` for manifests and toolchains.

## [01]-[PACKAGES]

Start with one library crate and split at a capability that callers can use and evolve independently. A package boundary adds a dependency edge, a public contract and a release decision.

- Keep types and operations together when they share construction rules, inspect the same private state or change to preserve one invariant
- Give a separately usable capability its own package when it has a distinct API, dependency stack or release cadence
- Define a shared type once in the crate that owns its invariants. Let consumers depend on that declaration
- Let the library that needs a capability define the trait. Put the implementation on the backend's own type and select it at the entry point
- Extract a shared contract when both sides can consume it independently. Keep downstream implementation dependencies out of that contract's crate
- Use a local adapter when the orphan rules prevent implementing a foreign trait for a foreign type

[`zirbana-accounts`](../../crates/cloud/accounts/supplier.rs) defines `Supplier<T>` and the AWS account type. [DNS](../../crates/networking/dns/zones.rs) defines `Zone` and extends `Supplier<Zone>` with `ZoneProvider`. Its [Route 53 module](../../crates/networking/dns/zones/route53.rs) can implement `Supplier<Zone>` for that account because the DNS crate owns the concrete trait argument `Zone`. The account library stays independent of DNS. [Cargo dependency resolution](https://doc.rust-lang.org/nightly/cargo/reference/resolver.html) · [Trait coherence](https://doc.rust-lang.org/nightly/reference/items/implementations.html#trait-implementation-coherence)

## [02]-[TARGETS]

Cargo allows at most one library target per package and any number of binaries. Add a crate root for work with a distinct consumer or compilation role. Binaries, examples and integration tests import the library by its crate name.

| [INDEX] | [TARGET]         | [RESPONSIBILITY]                                                   |
| :-----: | :--------------- | :----------------------------------------------------------------- |
|  [01]   | Library          | Owns operations, types and their public paths                      |
|  [02]   | Executable       | Owns process input, resource lifetimes and exit status             |
|  [03]   | Host library     | Exposes loader entry points and converts across the host ABI       |
|  [04]   | Proc macro       | Transforms tokens in the compiler's host environment               |
|  [05]   | Build script     | Supplies build metadata or artifacts Cargo cannot express directly |
|  [06]   | Example or suite | Consumes the public contract in its own crate                      |

- Declare a shared module in its owning crate. A second `mod` in another target defines different types and separate statics
- Give library operations typed inputs and outcomes. The executable owns shutdown, diagnostics and exit status
- Use a host entry point to adapt the same operations to host-owned resources and translate failures into the host's error contract
- Move helpers shared with ordinary libraries into a library crate. A proc-macro crate exports macro entry points

Targets outside Cargo's discovery layout need an explicit `path`. Cargo rejects cycles among library and build artifacts. It permits dev-dependency cycles that leave those artifacts acyclic. Unit tests can then link a second instance of the library under test and encounter incompatible types. [Cargo targets](https://doc.rust-lang.org/nightly/cargo/reference/cargo-targets.html) · [Dev-dependency cycles](https://doc.rust-lang.org/nightly/cargo/reference/resolver.html#dev-dependency-cycles) · [Procedural macros](https://doc.rust-lang.org/nightly/reference/procedural-macros.html).

## [03]-[MODULES]

Put shared state in the module that owns its transitions and give readers the narrowest visibility they need.

| [INDEX] | [READERS]                         | [VISIBILITY]                            |
| :-----: | :-------------------------------- | :-------------------------------------- |
|  [01]   | Declaring module and descendants  | Private item                            |
|  [02]   | Parent module and its descendants | `pub(super)`                            |
|  [03]   | Named ancestor and descendants    | `pub(in crate::domain)`                 |
|  [04]   | Any module in the crate           | `pub(crate)`                            |
|  [05]   | Downstream crates                 | `pub` through a publicly reachable path |

Children can use their ancestors' private items. Give a sibling access through the closest common ancestor's scope. A binary target in the same package is a different crate, so `pub(crate)` stays inside the library. [Module lookup](https://doc.rust-lang.org/nightly/reference/items/modules.html) · [Visibility and privacy](https://doc.rust-lang.org/nightly/reference/visibility-and-privacy.html).

## [04]-[PUBLIC_API]

Choose public paths from the caller's task. Keep related operations and the concrete types callers construct or match in a capability module. Expose the primary type at the root when it is the usual starting point.

[DNS](../../crates/networking/dns/lib.rs) exposes `ZoneClient` and `ZoneProvider` at its crate root. Callers construct `records::RecordSet` and `records::Ttl` together. They can match `DnsError` without importing the private `errors` module.

In the deployment crate, [`requests`](../../crates/infrastructure/deployment/requests.rs) defines `Request` and `Reply`. It re-exports `invoke` and `OperationResult` from its private `results` module. Callers use the request protocol through one module.

- Name each re-export explicitly at the public module that owns the capability. Remove intermediate modules that only forward names
- Give public inputs, results, errors and associated types accessible paths. Depend directly on the crate that defines each foreign type
- Re-export a foreign type where callers need the exact dependency type to supply a value or use its result
- With Cargo's nightly `public-dependency` feature enabled, mark direct dependencies exposed in the API with `public = true`
- Put a failure type at the operation or capability whose consumers need its recovery choices. Share it across capabilities when those choices agree
- Treat names referenced by exported macro expansions as dependencies of the public macro, even when rustdoc hides them

Re-exporting a type preserves its identity. Different resolved versions of the defining crate can produce incompatible types even with the same path spelling. Inspect public paths in rustdoc alongside the calls that use them. [Rustdoc re-exports](https://doc.rust-lang.org/nightly/rustdoc/write-documentation/re-exports.html) · [Public dependencies](https://doc.rust-lang.org/nightly/cargo/reference/unstable.html#public-dependency) · [Version incompatibilities](https://doc.rust-lang.org/nightly/cargo/reference/resolver.html#version-incompatibility-hazards).

## [05]-[FEATURES]

Cargo can unify requests for a dependency's features. Add capabilities so each consumer's calls and their documented behavior survive when another consumer selects more. Disabling default features on one dependency edge leaves other edges free to enable them.

- Give a feature the capability's name. Use `dep:<package>` to activate its optional implementation dependency without exposing the dependency's name
- Forward `<package>?/<feature>` when the capability needs a dependency feature only while that optional dependency is active
- Gate the module or implementation that requires the dependency. Keep shared model types usable across feature sets
- Let optional formats or backends expose constructors. Select the concrete value at startup or per operation when consumers need different choices
- Make platform implementations follow target configuration. Use target dependency tables when a platform alone needs a dependency
- Declare the features each package uses directly. Other workspace members or dev targets may supply missing features in a combined build

Resolver versions 2 and 3 separate host build and proc-macro features from normal dependency features. They also ignore inactive target edges and omit dev feature requests when the build does not need those edges. [Cargo features](https://doc.rust-lang.org/nightly/cargo/reference/features.html) · [Resolver feature scopes](https://doc.rust-lang.org/nightly/cargo/reference/resolver.html#features).

## [06]-[EVOLUTION]

Choose which parts of the API callers can rely on before publishing a new capability. For unpublished packages, update consumers in the same change and remove the old path.

- Keep fields private when the owner must control construction or change storage. Publish operations and accessors that preserve the invariant
- Use `#[non_exhaustive]` from the first release when downstream callers must handle future variants. Keep a closed enum exhaustive
- Seal a public trait when downstream crates use its operations and the defining crate owns every implementation
- Treat bounds, associated types, trait implementations and dyn compatibility as part of the public contract
- Preserve observable auto traits such as `Send` when replacing a private field or the concrete type behind return-position `impl Trait`
- Limit opaque lifetime capture with `use<..>` when callers need a result to outlive an input. Adding a capture later can break those calls

Published features, accepted inputs, ordering, ownership and failure semantics can affect compatibility as much as an import path. Keep those promises with the operation that exposes them. [Cargo SemVer compatibility](https://doc.rust-lang.org/nightly/cargo/reference/semver.html) · [Non-exhaustive types](https://doc.rust-lang.org/nightly/reference/attributes/type_system.html#the-non_exhaustive-attribute) · [Opaque type capture](https://doc.rust-lang.org/edition-guide/rust-2024/rpit-lifetime-capture.html).
