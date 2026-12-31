# [FILE_ORGANIZATION]

Organize packages by the capabilities callers use, files by subject and declarations by their role in that subject.

## [01]-[CATEGORIES]

Choose the narrowest field that covers a package. Use the same term across languages. Keep distinct fields such as networking and storage separate.

- Put Rust libraries under `crates/<category>/<package>`, the executable under `cli/` and SDKs under `sdks/<language>/`
- Open a category for more than one product, present or planned
- Name a package for its subject and let parent folders supply the field (`networking/dns`). Its published name adds the product (`zirbana-dns`)
- Group SDKs by language and developer tools by the host that runs them
- Keep manifests and source in packages. Category folders contain packages, narrower fields and settings their packages share

## [02]-[PACKAGES]

Give a library one complete capability an outside project can use. Keep each product's content, settings, defaults and choice of implementations in its composition.

- Libraries depend on libraries. Programs select the implementations they need
- Put reusable behavior in the library that owns its inputs, even for a single caller
- Expose choices of capacity, format and policy as parameters. Keep variants of one operation behind one signature
- Keep a shared contract independent of its drivers. Each driver owns its configuration, dependencies and implementation
- Put build tools distributed with a library beside it. Give independent tools their own packages
- Keep packages side by side, none in the folder of another

Keep each part of a library in that library. Give it a package of its own when callers install it independently or it requires a host, framework or license the library cannot support. Use optional dependencies for implementations that callers can select within the package.

## [03]-[ENTRIES]

Provide each target with the entry its host or language loads. Keep implementation in the modules that own each capability.

- Publish operations from the module that owns the capability. Re-export selected names from private modules there
- Program entries parse arguments, run the program once and translate the result into an exit status
- Host entries register commands and callbacks under the names the host loads
- Declare each Rust target path in its package manifest. Use `lib.rs` for the public API and `main.rs` for executable composition

## [04]-[MODULES]

Keep a concept whole. Group a record with its cases, constructors, trait implementations, private dependencies and the questions other modules ask about it. Put an operation over it into the module of the operation, where the language allows that. Rust [says how](../architecture/Rust.md#03-modules).

- Put a private step beside its caller. Give a distinct algorithm, codec or resource lifetime its own module when it has an independent contract
- Keep a shared type with the concept it describes. Give it a module when callers use its operations independently
- Combine modules that differ only in a parameter, an input count or a single case
- Group overloads and specializations with their primary declaration
- Give a parent module the contract or operation its children serve. Lift children of a module that only forwards names
- Keep a failure with the operation that raises it. Group failures shared across modules in the package's errors module
- Group failures with the same recovery choices and retain their distinct causes
- Return a dependency's error directly when it describes the failure. Add typed context where the operation knows it

## [05]-[FOLDERS]

Keep a sparse package flat. Put the manifest, README, target roots and primary concept at the package root. Open a folder when related modules share a narrower subject.

- Divide each level by one distinction. Use a plural for kinds of one concept and a noun for parts of a subsystem
- Name folders by subject. Keep vendors, formats and processing stages within the domain they serve
- Nest a narrower subject once it has a sibling, and lift a sole child that shares its parent's subject
- Keep a distinct operation such as `accounts/aws/pricing.rs` under its provider
- Pair a Rust module with its children as in `zones.rs` and `zones/route53.rs`. Elsewhere, keep a folder's entry inside it
- Declare a concept shared by implementations one level above them. Put a step used by one module in that module
- Keep assets beside their reader. Inline a small value read once when its format has no independent use
- Match library and SDK paths under `tests/crates/` and `tests/sdks/`. Group benchmarks by the operations they measure
- Keep shared fixtures with the suites that use them
- Keep alternative implementations consumers use for testing beside the implementations they replace

## [06]-[VISIBILITY]

Use [API design](API.md) to decide what clients can reach. Give implementation details the narrowest scope their readers share.

- Give a capability one public entry and keep related operations there. Give executable files only the entries their host requires
- Collapse sibling operations by parameterizing what varies. Bind concrete choices at composition and keep the shared operation public
- Mark privacy by name only where names control access or signal it by convention
- Give a shared operation a public contract when another library needs it

## [07]-[DECLARATION_ORDER]

Language rules, dependencies and observable order take precedence over layout. Preserve initialization, field layout, isolation, overload resolution, conditional compilation and side effects. Keep member order when it determines generated output such as a record’s printed representation. Keep each attribute, decorator and documentation block attached to its declaration. Keep scoped directives around the declarations they govern.

Start with the preamble. Keep shebangs, file metadata, module documentation, file directives and defaults, imports, namespace openings and file attributes in their required positions. Keep shell options and prerequisites of imports with them. Files containing only a preamble need no divider.

[SECTIONS]: Use each applicable role once per file or inline module in this order. Namespace blocks in one file share its sections.

| [INDEX] | [LABEL]          | [CONTENTS]                                                                  |
| :-----: | :--------------- | :-------------------------------------------------------------------------- |
|  [01]   | `[MODULES]`      | Module declarations                                                         |
|  [02]   | `[VALUES]`       | Independent data, shared settings, state, lookup tables, function constants |
|  [03]   | `[TYPES]`        | Type declarations, constraints, schemas and implementations of those types  |
|  [04]   | `[OPERATIONS]`   | Functions, operators and groups of methods that act on other types          |
|  [05]   | `[FIXTURES]`     | Case inputs, builders, setup, teardown and test doubles                     |
|  [06]   | `[TESTS]`        | Suites and cases grouped by behavior                                        |
|  [07]   | `[BENCHMARKS]`   | Workloads and measurements grouped by operation                             |
|  [08]   | `[COMPOSITION]`  | Dependency assembly, registrations and application configuration            |
|  [09]   | `[ENTRY_POINTS]` | Program execution, host entry types and functions                           |
|  [10]   | `[EXPORTS]`      | Separate lists of public names                                              |

Classify declarations by role. Functions bound with `const`, function objects and classes that group static functions belong in `[OPERATIONS]`. Classes containing test cases belong in `[TESTS]`. Put registrations and exported function tables in `[COMPOSITION]`. Reserve `[ENTRY_POINTS]` for declarations the host finds by name or attribute, such as `main`.

- Place prerequisites first, including base classes, decorators, eager annotations, defaults and functions with deduced return types
- Put `[TYPES]` before `[VALUES]` when the values are instances of the file's types
- Keep a constant those types need (an array extent) beside its first reader
- Open `[TYPES]` with independent definitions, then constraints and contracts (interfaces, protocols or traits)
- Follow with concrete types and their implementations
- Keep inferred types beside their schemas, cases with their enums and variants with their unions
- Keep methods and trait implementations with their type. Put implementations for types declared elsewhere in `[OPERATIONS]`
- Keep a dependent value with the operations that define it and a private helper with its caller. Place shared prerequisites first
- Classify a macro by what it declares or computes. Preserve parameter and arm order. Place macros with textual scope before the modules that use them
- Within a type, order nested declarations and cases, stored state, construction and destruction, derived properties, operations and explicit cleanup
- Follow required field and access order. Keep members in their original type body or extension
- Order related operations by lifecycle or domain sequence. Lead with the public operation and follow with its private steps where lookup permits
- Keep setup, exercise and cleanup in execution order. Group cases by behavior and benchmarks by operation
- Organize sample programs and shared support libraries by their own declarations. Reserve `[TESTS]` for suites and cases their runner executes
- Match companion declarations and annotations to the groups and order of the interface they describe
- Alphabetize interchangeable names within a group. Preserve precedence, pipeline stages, positional data and observable iteration order

## [08]-[SUBSECTIONS]

Use a subsection to distinguish groups a reader would look for separately. Let a named type, method, table or job identify its own contents. Use blank lines for short runs of related declarations and steps.

- Choose one level of subdivision. Group a section's declarations or the members inside a declaration. Leave finer distinctions to names and spacing
- Group a codec by direction (`[ENCODING]`, `[DECODING]`) or by format when each format has both directions
- Use declaration kinds when they explain the groups (`[PROTOCOLS]`, `[STRUCTURES]`). Prefer subjects when different kinds implement one feature
- Use parallel nouns from the language or domain. Omit words supplied by the enclosing scope. A label that restates the next name adds no information
- Leave opening declarations, state and construction unlabeled. Group operation families by subject and label cleanup after unrelated groups
- Place shared prerequisites before the first peer group. Cover all siblings. Merge groups with the same purpose where dependencies allow
- Place dividers between complete declarations, stages or groups of entries. Keep signatures, expressions and continuations intact
- Use the same label for the same purpose across scopes. Let access modifiers state visibility

## [09]-[DIVIDERS]

Open every populated section with a full divider. Use the language's comment marker, one space, `---`, one space and a label in brackets. Fill to column 90 with a space and dashes. Subsections stop at the closing bracket. Indent both forms with their contents.

```text
// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

<encoding functions>

// --- [DECODING]

<decoding functions>
```

- Write labels in uppercase with underscores between words. Use the same term for the same role across files
- Leave one blank line above and below each divider, including between a section and its first subsection. Omit gaps at file edges
- Preserve literal whitespace. Place a divider before a block it covers in full. Put dividers inside a block that spans roles
- Place a divider for a whole document before its opening marker. Prefer a boundary that preserves both gaps. Keep spacing a native formatter requires
- Include closing delimiters in the width. CSS uses `/* --- [LABEL] … */`. XML uses `<!-- [LABEL] ─── -->` and `<!-- [GROUP] -->`
- Omit dividers where the format already names the groups, as workflow job keys do in YAML
- Use native structure in formats without comments. Keep generated files, patches, snapshots and literal inputs in their producer's format

## [10]-[PUBLIC_NAMES]

Keep visibility on declarations. Use a closing section for a separate export list. Preserve module directives in their required positions.

| [INDEX] | [MECHANISM]               | [PLACEMENT]                                                                                |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------------- |
|  [01]   | Python                    | End the defining module with `__all__` for names other distributions can use               |
|  [02]   | JavaScript and TypeScript | Close ES modules with local exports. Mark type-only names. Keep host entry forms           |
|  [03]   | Rust                      | Lead with `mod` and `pub mod`. Mark items with `pub` and close with public `pub use` lists |
|  [04]   | C#                        | Apply access modifiers to declarations                                                     |

Preserve evaluation order for imports, re-exports and default expressions.

Bash `export` sets the environment for child processes. Place it before the commands that need it. In jq and mq, put definitions before their callers and the main filter last. Order SQL definitions by the dependencies between schema objects.

## [11]-[CONFIGURATION]

Keep settings in the file their tool reads. Group related tables and items under their shared purpose. Use native names for sections. Let table names and group labels identify subdivisions. Omit labels that repeat the only group's element name.

- Put identity and defaults first, then inputs and dependencies, then work and outputs. Preserve match priority, fallbacks and overrides
- Keep repeated records in the same field order. Preserve command arguments, search paths and ordered inclusion and exclusion patterns
- Group a catalog by capability and a consumer's references by kind and condition
- Within each role, alphabetize independent groups by label and rows by package identifier, ignoring case and version
- Keep version constraints, features, platform markers and trailing explanations with their rows. Sort independent feature names together
- Keep discovery files at the root and standalone tool settings in `.config` where the reader supports it
- Group related inputs and required layouts by tool or language
- Nest sibling files under their reader in VS Code. When removing a parent, assign its remaining children to an existing reader in the same folder
- Group editor settings by tool or key prefix and order each group by the complete key. Keep overrides after their defaults
- Keep TOML keys under their table header and array entries under their key. Put a divider for a whole table before its header
- Use JSON objects and arrays as groups. Add dividers only when the reader accepts comments
- Combine settings with the same scope and precedence. Keep fragments with distinct conditions separate
- Group workflow jobs by dependency and steps by purpose. Preserve YAML anchors, block scalars and the order of dependent steps
- Group MSBuild properties, item definitions, items and targets by purpose. Keep imports, conditions and dependent updates in evaluation order
- Keep bindings beside their consumers
- Preserve CSS layer order, the cascade and document order in markup
- Use native formatters for layout and import sorting. Limit automatic sorting to interchangeable entries within one group
