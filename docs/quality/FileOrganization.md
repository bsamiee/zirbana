# [FILE_ORGANIZATION]

Group packages by field, modules by subject and declarations by their role in that subject.

## [01]-[PACKAGES]

- Put Rust libraries in `crates/<category>/<package>`, the engine executable in `cli/` and language packages under `sdks/<language>/`
- Use categories to group related packages. Keep the manifest, README and target roots of a package at its root
- Set the path of every library, binary and test target in the `Cargo.toml` that owns it
- Use `lib.rs` for module declarations and public paths, and `main.rs` for the entry point and its composition
- Repeat library and SDK paths under `tests/crates/` and `tests/sdks/`. Keep fixtures with the suites that use them

## [02]-[MODULES]

- Put a model, its invariants and its operations in one module. A private step stays with its caller unless it is an operation of its own
- Use `name.rs` for a module and `name/child.rs` for its child. Lift a sole child that shares its parent's subject
- Keep sparse packages flat. Add a directory when sibling modules share a distinct subject or public path
- Put an implementation beside its contract or in a child module. The DNS providers are in `zones/`, beside the `ZoneProvider` trait in `zones.rs`
- When a parameter can express the choice, keep the variants of an operation in its module
- Put an embedded asset beside its reader, as `reaper.sh` is beside `removal.rs`
- Give each Rust file one declaring module or target. A binary imports the library of its package by crate name

`accounts/aws/pricing.rs` is a sole child that stays, as reading a price list is another subject than connecting to an account.

## [03]-[DECLARATIONS]

Put the preamble and imports first, then each section that applies, in this order. The order gives way to what the language requires, to initialization order, to field layout and to the order of generated output.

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

- Keep an error with its operation, or under `[TYPES]` when modules share it
- Keep a value with the operation that defines it, as `sought_rows` does with its `CONCURRENT_READS`
- Order operations by lifecycle. Place constructors and derived properties before their users. Alphabetize interchangeable names

A section divider fills its line to column 90. A subsection divider ends at its bracket, and its subject name tells it from the other groups. Both have a blank line on each side.

```rust
// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONES]
```

Generated code and literal inputs keep the format of their producer.

## [04]-[CONFIGURATION]

- Put identity and defaults before inputs and dependencies, and outputs after the steps that produce them
- Keep related settings under their tool's own tables. Overrides, match priority, YAML anchors and other evaluation order come before grouping
- Group editor settings by tool and keep workspace paths relative to the checkout
