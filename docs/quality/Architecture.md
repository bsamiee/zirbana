# [ARCHITECTURE]

Start with the operation an outside caller needs. Each package is a complete product with its own manifest, public API and reader, and the engine is one composition of them.

## [01]-[PACKAGES]

Packages exist for someone outside this repository who installs one alone. Workspace members share build settings and a lockfile.

- Place packages at `crates/<category>/<package>`, the category naming a field a caller searches for
- Open a category for more than one product, present or on the roadmap. A lone package joins the field its caller already searches
- Never split a package to fill a category, or move code between packages without a caller who installs one alone
- Name packages in kebab case. Cargo derives the crate identifier with underscores. The registry prefix `zirbana-` belongs to the package name alone
- Keep formats, algorithms and optional backends of one model together. A backend with a large dependency tree is a feature
- Merge siblings that exchange private state, repeat each other's types or force a caller to assemble one operation across packages
- Keep a separate package when its API solves an independent problem. A shared dependency or a shared caller establishes no boundary
- Library packages take their own inputs. A package reading the definition model to do its work belongs to the engine or takes plain values
- Suites repeat the package path under `tests/crates/`

## [02]-[TARGETS]

[Cargo targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html) have separate crate roots. A package holds at most one library and any number of executables. Manifests name each root's path.

| [INDEX] | [TARGET]         | [ROOT]               | [HOLDS]                                                     |
| :-----: | :--------------- | :------------------- | :---------------------------------------------------------- |
|  [01]   | Library          | `lib.rs`             | Crate attributes, module tree, selected `pub use` items     |
|  [02]   | Executable       | `main.rs`            | Crate attributes, module tree, `main` calling one operation |
|  [03]   | Integration test | Manifest target path | Module tree of the suite                                    |
|  [04]   | Build script     | `build.rs`           | Build-time work Cargo cannot express through the manifest   |

Roots hold no type, function, trait implementation or error. Packages have the roots their targets need: a library has no `main.rs`, and a program has no `lib.rs` until another package calls its operations.

- Binaries use their package's library through the crate name when both targets exist
- Executables own process inputs, runtime setup, shutdown and exit status. Libraries own the work
- Declare a shared file in one module tree. A second `mod` compiles a second copy with distinct types
- Crate attributes belong to the target using them. Gate an unstable feature with `cfg_attr` when optional modules alone need it

## [03]-[PUBLIC_API]

Start with the imports a caller writes. A primary type is reachable at the root. Operations, parameters, results and traits of one capability sit together in rustdoc.

```rust
mod encoding;
pub mod layout;
pub mod text;

pub use encoding::Document;
pub use text::Span;
```

- Let a domain module choose the paths of its children. `layout.rs` can declare `mod flow;` and export `pub use flow::Lines;`
- Use `pub use` to hide an implementation choice, make a signature nameable or shorten a common import. A root listing every item hides its domains
- Name each re-exported item, as a glob publishes every item the module adds later
- Give a method the receiver whose state it reads or consumes. A free function fits a composition across peers
- Import foreign types from their owner, or re-export one an exported signature names
- Mark each dependency appearing in the public contract `public = true`

## [04]-[VISIBILITY]

[Rust visibility](https://doc.rust-lang.org/reference/visibility-and-privacy.html) takes the smallest scope that includes every reader.

| [INDEX] | [READERS]                        | [FORM]                                    |
| :-----: | :------------------------------- | :---------------------------------------- |
|  [01]   | One expression or calculation    | Local binding, closure or nested function |
|  [02]   | Declaring module and descendants | Private item                              |
|  [03]   | Parent and its descendants       | `pub(super)`                              |
|  [04]   | Subtree of a named ancestor      | `pub(in crate::domain)`                   |
|  [05]   | Domains within one target        | `pub(crate)`                              |
|  [06]   | Other targets or packages        | `pub` reachable through a public path     |

- Name algorithms, resource lifetimes and recovery decisions even with one caller. Inline simple expressions at their one use
- Make public parameter and result types nameable
- Seal a trait when the defining crate alone can uphold its contract

## [05]-[MODULES]

[Module lookup](https://doc.rust-lang.org/reference/items/modules.html) reads `text.rs` beside `text/`, and `text/shaping.rs` for its child. Modules take snake case after their subject.

- Group a model with its invariants and operations. Types in the same decision share a file
- Split at a distinct responsibility with its own inputs. Lift a lone child into its parent
- Parent modules hold the type or operation their children serve. A parent with `mod` lines alone goes, and its children move up a level
- Place embedded assets (SQL, HTML, TOML) beside their reader
- No `mod.rs`, inline `mod` block or `#[path]`

Implementations of one contract sit in a folder named for the kind, one file per implementation, and the contract sits one level above:

```text
dns.rs
dns/
├── cloudflare.rs
├── route53.rs
└── propagation.rs
```

## [06]-[FEATURES]

[Cargo unifies features](https://doc.rust-lang.org/cargo/reference/features.html#feature-unification) of every consumer in a build. A feature adds a capability and changes no existing call.

- Name a feature for its capability and enable optional dependencies with `dep:<package>`
- Gate the module that needs the dependency
- Mark a public enum `#[non_exhaustive]` when a feature adds variants
- Declare dependency features where their APIs are used

## [07]-[FAILURES]

Return a source error when it describes the failure. A new error type gives a caller another recovery choice or the subject the source lacks.

- `errors.rs` holds the recovery contract modules share. A failure one operation creates sits beside that operation
- Carry the source and the path, position or resource it lacks
- Keep each independent refusal. The program boundary renders diagnostics and chooses the exit status

## [08]-[ENFORCEMENT]

| [INDEX] | [CHECK]                   | [REFUSES]                                      | [SOURCE]                                 |
| :-----: | :------------------------ | :--------------------------------------------- | :--------------------------------------- |
|  [01]   | `mod_module_files`        | `mod.rs` files                                 | `[workspace.lints.clippy]`               |
|  [02]   | `inline_modules`          | Inline `mod` blocks                            | `[workspace.lints.clippy]`               |
|  [03]   | `error_impl_error`        | Error types named `Error`                      | `[workspace.lints.clippy]`               |
|  [04]   | `module_name_repetitions` | Items repeating their module's name            | `[workspace.lints.clippy]`               |
|  [05]   | `redundant_feature_names` | Feature names with `use-`, `with-`, `-support` | `[workspace.lints.clippy]` `cargo` group |
|  [06]   | `unreachable_pub`         | `pub` items with no accessible path            | `[workspace.lints.rust]`                 |
|  [07]   | `unnameable_types`        | Public types consumers cannot name             | `[workspace.lints.rust]`                 |
|  [08]   | `dead_code_pub_in_binary` | `pub` items of binary crates nothing reads     | `[workspace.lints.rust]`                 |
|  [09]   | `non_kebab_case_packages` | Package names off kebab case                   | `[workspace.lints.cargo]`                |
