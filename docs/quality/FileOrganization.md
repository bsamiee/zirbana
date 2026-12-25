# [FILE_ORGANIZATION]

Group packages by field, modules by subject and declarations by their role in that subject.

## [01]-[PACKAGES]

- Put Rust libraries in `crates/<category>/<package>`, the engine executable in `cli/` and language packages under `sdks/<language>/`
- Open a category for more than one product, present or on the roadmap. The package is the product, never the category
- Keep the manifest, README and target roots of a package at its root
- Set the path of every library, binary and test target in the `Cargo.toml` that owns it
- Use `lib.rs` for module declarations and public paths, and `main.rs` for the entry point and its composition
- Repeat library and SDK paths under `tests/crates/` and `tests/sdks/`. Keep fixtures with the suites that use them

## [02]-[MODULES]

- Put a model, its invariants and its operations in one module. A private step stays with its caller unless it owns a separate operation
- Use `name.rs` for a module and `name/child.rs` for its child. Lift a sole child that shares its parent's subject
- Give a parent the type or operation its children serve. One with `mod` lines alone goes, and its children move up a level
- Keep sparse packages flat. Add a directory when sibling modules share a distinct subject or public path
- Put an implementation beside its contract or in a child module, as `zones/` has the DNS providers of the trait in `zones.rs`
- When a parameter can express the choice, keep the variants of an operation in its module
- Put an embedded asset beside its reader
- Give each Rust file one declaring module or target. A binary imports the library of its package by crate name

`accounts/aws/pricing.rs` stays a sole child, as a price list is another subject than the connection to an account.

## [03]-[DECLARATIONS]

Put the preamble and imports first, then each section that applies, in this order. Language requirements, initialization order and field layout come before it. Generated code and literal inputs keep the format of their producer.

| [INDEX] | [LABEL]          | [CONTENTS]                                                 |
| :-----: | :--------------- | :--------------------------------------------------------- |
|  [01]   | `[MODULES]`      | Module declarations                                        |
|  [02]   | `[VALUES]`       | Independent data and settings                              |
|  [03]   | `[TYPES]`        | Traits, schemas, types and their implementations           |
|  [04]   | `[OPERATIONS]`   | Functions and implementations for types declared elsewhere |
|  [05]   | `[FIXTURES]`     | Inputs and resources shared by cases                       |
|  [06]   | `[TESTS]`        | Cases grouped by behavior                                  |
|  [07]   | `[COMPOSITION]`  | Registrations and dependency assembly                      |
|  [08]   | `[ENTRY_POINTS]` | Executable and host entry points                           |
|  [09]   | `[EXPORTS]`      | Separate lists of public names                             |

- Keep a dependent value with the operation that defines it. Do the same with an error, or put it under `[TYPES]` when modules share it
- Order operations by lifecycle. Place constructors and derived properties before their users. Alphabetize interchangeable names

Section dividers fill the line to column 90. Subsection dividers end at the bracket, with a subject name that tells the groups apart. Leave a blank line on both sides.

```rust
// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONES]
```

## [04]-[CONFIGURATION]

- Put identity and defaults before inputs and dependencies, and outputs after the steps that produce them
- Keep related settings under their tool's own tables. Overrides, match priority, YAML anchors and other evaluation order come before grouping
- Group editor settings by tool and keep workspace paths relative to the checkout
