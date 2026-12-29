# [RUST]

Where Rust code goes: its crate, its module, who may read it and under which feature it is built. [Architecture](../quality/Architecture.md) and [file organization](../quality/FileOrganization.md) have the rules all languages share, and the [overview](../ARCHITECTURE.md) says what each package owns. Use `rust:build` for manifests and toolchains.

## [01]-[CRATES]

Cargo refuses crates that depend on each other, dev-dependencies aside. A crate can implement the trait of another one only for its own type, or with its own type as an argument. Contracts stand where both rules allow it.

- Define a trait in the crate that owns the types of its methods, and implement it where the implementing type or a type argument is declared
- Re-export a type of another crate where callers construct or match it, so that they need no dependency for it
- Put cases in the package's test target. Every library sets `test = false`, so no run includes a `#[cfg(test)]` module inside one

[`Supplier<T>`](../../crates/cloud/accounts/supplier.rs) belongs to `zirbana-accounts`, as does the AWS account. [`Zone`](../../crates/networking/dns/zones.rs) belongs to `zirbana-dns`, so its Route 53 module can implement `Supplier<Zone>` for that account, and the account library knows nothing of DNS. [Coherence](https://doc.rust-lang.org/nightly/reference/items/implementations.html#trait-implementation-coherence)

## [02]-[MODULES]

Modules of one crate can import each other in both directions, and neither the compiler nor Clippy reports it. Each such pair can only be read, moved and changed together. Give the modules of a crate an order, and import from below alone. In the engine, `errors`, `host`, `definition` and `state` are at the bottom, `controller` and `requests` at the top.

Inherent `impl` blocks can stand in any module of their type's crate, and read the fields that module can see. Declare a type as low as its lowest reader, and write each operation on it in the module of that operation, as the methods of `Docker` stand with images, containers and networks.

| [INDEX] | [LOWER_MODULE_IMPORTS]                         | [REBUILD]                                                                |
| :-----: | :--------------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Type it stores for an operation above          | Type and the questions about it beside the record, its transitions above |
|  [02]   | Request, report or progress type of an entry   | Type of its own, which the entry converts with `From`                    |
|  [03]   | Operation it has to call back                  | Closure parameter, passed by the module that knows both                  |
|  [04]   | Command and arguments of a program it installs | Their encoding below, the program above, as with `host::duty`            |
|  [05]   | Errors of the modules above, for one enum      | Case with a boxed source, `From` in the module that raises the error     |
|  [06]   | Answer that a module above computes            | Calculation in the lowest module that has its inputs                     |
|  [07]   | Module that imports it back at every change    | One module                                                               |

- Give a parent the type or operation its children serve. Children read its private items, so what siblings share stands there without a scope
- Open a child for a type or an invariant of its own. A child without a private item hides nothing, and its parent still has to know all of it

## [03]-[VISIBILITY]

Scopes promise who reads an item. The compiler reports a `pub` item without a public path. It says nothing about `pub(crate)` on an item that one folder reads, or about a public item that no other crate names.

- Start private, and widen to the nearest module above all readers: `pub(super)`, `pub(in crate::projects)`, `pub(crate)`
- Drive an operation that callers use from a case in `tests/`, which is another crate. Items made `pub` for one case show that an input is missing
- Give an item one public path: its public module, or the crate root with the module private

## [04]-[FEATURES]

Cargo builds a package once with the features of all its dependents, so a feature may only add. What a program does follows from the values it passes, and a feature decides which implementations it can choose from.

- Keep types that a definition or report holds outside the feature of the client, so that `definition/project` uses them without it
- Gate a group of modules with its exports in one `cfg_select!` under `[MODULES]`, as [PostgreSQL](../../crates/databases/postgres/lib.rs) does
- Put what the same suppliers share into one module, and state `any(…)` once, at its `mod`. Items inside then need no gate

## [05]-[GENERATED_RUST]

| [INDEX] | [OUTPUT]                                   | [SOURCE]                                               | [WRITER]               |
| :-----: | :----------------------------------------- | :----------------------------------------------------- | :--------------------- |
|  [01]   | Connection types of `definition/resources` | Connections of the [project model][project]            | `cargo xtask generate` |
|  [02]   | Resources file of a Rust app               | Its definition, through [configuration][configuration] | `zirbana generate`     |
|  [03]   | Commands, MCP tools and SDK operations     | `operations!` in [`requests`][requests]                | One `Visitor` each     |

- Generate declarations for a macro (`record!`), and keep logic in the hand-written module that defines it
- Keep `reading.rs` of `definition/resources` to `std` and stable Rust. Apps without the crate get its source, built by their own toolchain

## [06]-[SMELLS]

| [INDEX] | [SMELL]                                                   | [REBUILD]                                                     |
| :-----: | :-------------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Functions in a row that all take `&Snapshot` first        | `impl Snapshot` in the module of the operation                |
|  [02]   | Function over the client of another crate (`&Docker`)     | Method in that crate, unless it needs the definition          |
|  [03]   | Guard of an operation above, called by modules below      | Question to the record, answered where the record is declared |
|  [04]   | `pub use crate::<other>::<Item>` in a module beside it    | Import from the module that declares the item                 |
|  [05]   | Type at the crate root and in its public module           | Private module, or the module path alone                      |
|  [06]   | File without a private item                               | Items back in the module that reads them                      |
|  [07]   | `pub` item that tests alone name                          | Case through the operation, or a parameter it lacks           |
|  [08]   | Same `#[cfg(feature = …)]` on line after line of `lib.rs` | One `cfg_select!` around the group                            |
|  [09]   | `cfg(any(…))` over imports and items of one file          | Module per group of suppliers, gated at its `mod`             |

[configuration]: ../../crates/definition/configuration/
[project]: ../../crates/definition/project/
[requests]: ../../crates/infrastructure/deployment/requests.rs
