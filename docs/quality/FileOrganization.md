# [FILE_ORGANIZATION]

Group packages by field, modules by subject and declarations by their role in that subject.

## [01]-[PACKAGES]

- Put Rust libraries in `crates/<category>/<package>`, the engine executable in `cli/` and language packages under `sdks/<language>/`
- Use categories to group related packages. Keep each package's manifest, README and Cargo target roots at its root
- Set target paths in `Cargo.toml`. Use `lib.rs` for module declarations and public paths, and `main.rs` for executable entry and composition
- Mirror library and SDK paths under `tests/crates/` and `tests/sdks/`. Keep fixtures with the suites that use them

## [02]-[MODULES]

- Put the model, its invariants and its operations in one module. Keep a private step with its caller unless it owns a separate operation
- Use `name.rs` for a module and `name/child.rs` for its child. Lift a sole child that shares its parent's subject
- Keep sparse packages flat. Add a directory when sibling modules share a distinct subject or public path
- Keep an implementation beside its contract or in its child module. DNS providers sit in `zones/` beside the `ZoneProvider` trait in `zones.rs`
- Put embedded assets beside their reader. Keep variants of one operation in its module when a parameter expresses the choice
- Give each Rust file one declaring module or target. A binary that uses its package library imports the library by crate name

[Cargo targets](https://doc.rust-lang.org/nightly/cargo/reference/cargo-targets.html) · [Rust modules](https://doc.rust-lang.org/nightly/reference/items/modules.html)

## [03]-[DECLARATIONS]

Put the preamble, imports and prerequisites before their consumers. Preserve language requirements, initialization order, field layout and the order of generated output. Keep attributes and decorators with the declaration they govern.

Use each applicable section in this order.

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

- Keep errors with their operation or under `[TYPES]` when modules share an error. Keep each dependent value with the operation that defines it
- Order operations by lifecycle. Place constructors and derived properties before their users. Alphabetize interchangeable names
- Fill section dividers to column 90 and end subsection dividers at the closing bracket. Leave a blank line on both sides
- Give subsections subject names that distinguish sibling groups. Keep generated code and literal inputs in their producer's format

## [04]-[CONFIGURATION]

- Put identity and defaults before inputs and dependencies, and outputs after their producing steps
- Keep related settings under their tool's own tables. Preserve overrides, match priority, YAML anchors and other evaluation dependencies
- Group editor settings by tool and keep workspace paths relative to the checkout
