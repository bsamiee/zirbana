# [FILE_ORGANIZATION]

Organize packages by the capabilities callers use, files by subject and declarations by their role in that subject.

## [01]-[CATEGORIES]

Choose the narrowest field that covers a package. Use one term across languages, with separate categories for fields practitioners distinguish, like typography and graphics.

- Group libraries by language, field and package
- Group products by the platform they run on or the application they extend, and developer tools by their host
- Group packages for a host with its own interpreter or workspace by field within that host
- Keep manifests and source in packages. Category folders contain packages, narrower fields and settings their packages share
- Name each package for its subject. Let parent folders supply the field and platform

## [02]-[PACKAGES]

Give a library one complete capability an outside project can use. Keep each product's content, settings, defaults and choice of implementations in its composition.

- Libraries depend on libraries. Products compose libraries into programs, plug-ins and applications
- Put reusable behavior in the library that owns its inputs, even for a single caller
- Expose choices of size, style, format and policy as parameters. Keep variants of one operation behind one signature
- Keep a shared contract independent of its drivers. Each driver owns its configuration, dependencies and implementation
- Put build tools distributed with a library beside it. Give independent tools their own packages
- Keep packages side by side, none in the folder of another

Keep each part of a library in a folder of that library. Give it a package of its own only when people install the subject independently or it requires a host, framework or licence the library cannot carry. Use the language’s support for optional dependencies within the package.

## [03]-[ENTRIES]

Provide each target with the entry its host or language loads. Keep implementation in the modules that own each capability.

- Point a library entry at the module that defines the operation. Re-export selected names where a parent publishes them (Rust, C++ partitions)
- Program entries parse arguments, run the program once and translate the result into an exit status
- Host entries register commands, callbacks and extensions under the names the host loads
- Compile shared code in one target. Keep package access for cooperating targets and use public declarations across package boundaries

## [04]-[MODULES]

Keep a concept whole. A record, its cases, constructors, operations, conformances and private dependencies belong together.

- Put a private step beside its caller. Give a distinct algorithm, codec or resource lifetime its own module when it has an independent contract
- Keep a shared type with the concept it describes. Give it a module when callers use its operations independently
- Combine modules that differ only in a parameter, an input count or a single case
- Group overloads and specializations with their primary declaration. Give a header and its out-of-line definitions one file stem
- Keep an operation with the subject it acts on
- Keep a failure with the operations that raise it, or in the package's errors file in C++, C#, Python and TypeScript
- Group failures with the same recovery choices and retain their distinct causes
- Return a dependency's error directly when it describes the failure. Add typed context where the operation knows it

## [05]-[FOLDERS]

Keep a sparse package flat. Put the manifest, entries and package's primary concept at its root. Open a folder when related modules share a narrower subject.

- Divide each level by one distinction. Use a plural for kinds of one concept and a noun for parts of a subsystem
- Name folders by subject. Keep vendors, formats and processing stages within the domain they serve
- Nest subdomains with siblings of their own. Lift a single remaining module into its parent
- Move a file beside a folder of its stem into that folder, or name the folder for the kinds it holds. Rust alone pairs `index.rs` with `index/`
- Declare a concept shared by implementations one level above them. Put a step used by one module in that module
- Keep assets beside their reader. Inline a small value read once when its format has no independent use
- Match test and benchmark paths to the code they exercise. Keep shared harnesses with the suites that use them
- Keep alternative implementations consumers use for testing beside the implementations they replace

## [06]-[VISIBILITY]

Use [API design](API.md) to decide what clients can reach. Give implementation details the narrowest scope their readers share.

- Prefer one directly usable export per library file. Give executable files only the entries their host requires
- Collapse sibling operations by parameterizing what varies. Bind concrete choices at composition and keep the shared operation public
- Mark privacy by name only where names control access or signal it by convention
- Give a shared operation a public contract when another library needs it

## [07]-[DECLARATION_ORDER]

Language rules, dependencies and observable order take precedence over layout. Preserve initialization, field layout, isolation, overload resolution, conditional compilation and side effects. Keep member order when it determines generated output such as a record’s printed representation. Keep each attribute, decorator and documentation block attached to its declaration. Keep scoped directives around the declarations they govern.

Start with the preamble. Keep shebangs, file metadata, module documentation, file directives and defaults, imports, includes, C++ `using` declarations, namespace and linkage openings and file attributes in their required positions. Keep shell options and prerequisites of imports and includes with them. Keep every `#include` and `#import` in the top preamble, never mid-file inside body `#ifdef`/`#else`/`#elifdef` branches or after section dividers. Order C, C++, Objective-C and Metal preambles as `#pragma once`, required pre-include macros, unconditional includes (own header, C stdlib, C++ and Metal stdlib, system/SDK/third-party, package-rooted project headers, local sibling headers), one blank line, conditional include blocks (one guard per axis, `#ifdef __METAL_VERSION__` before `#else`, never split across preamble guards or wrapping `extern "C"`), one blank line, linkage (`extern "C"`), file-scoped pragmas, namespace openings and `using` declarations (inside anonymous `namespace {` when only used internally, or at file scope in the preamble when shared with `extern "C"` definitions; never after section dividers). Use `#include "..."` for `#pragma once` headers and C headers, reserving `#import <...>` for Objective-C framework headers. Files containing only a preamble need no divider.

[SECTIONS]: Use each applicable role once per file or inline module in this order. Namespace blocks in one file share its sections. The shader part of a C header (`#ifdef __METAL_VERSION__`) opens sections of its own in the same order.

| [INDEX] | [LABEL]          | [CONTENTS]                                                                  |
| :-----: | :--------------- | :-------------------------------------------------------------------------- |
|  [01]   | `[MODULES]`      | Module tree and partitions                                                  |
|  [02]   | `[VALUES]`       | Independent data, shared settings, state, lookup tables, function constants |
|  [03]   | `[TYPES]`        | Type declarations, constraints, schemas and implementations of those types  |
|  [04]   | `[OPERATIONS]`   | Functions, operators and groups of methods that act on other types          |
|  [05]   | `[FIXTURES]`     | Case inputs, builders, setup, teardown and test doubles                     |
|  [06]   | `[TESTS]`        | Suites and cases grouped by behavior                                        |
|  [07]   | `[BENCHMARKS]`   | Workloads and measurements grouped by operation                             |
|  [08]   | `[COMPOSITION]`  | Dependency assembly, registrations and application configuration            |
|  [09]   | `[ENTRY_POINTS]` | Program execution, host entry types and functions, kernels and stages       |
|  [10]   | `[EXPORTS]`      | Separate lists of public names                                              |

Classify declarations by role. A function bound with `const`, a function object and a class grouping static functions are operations. A view declared as a type belongs to types. A class containing test cases belongs to tests. Put registrations and exported function tables in `[COMPOSITION]`. `[ENTRY_POINTS]` holds what a host finds by name or attribute with no declaration to call (`main`, plug-in types, kernels). C functions a header declares stay in `[OPERATIONS]`, exported or not.

- Place prerequisites first, including base classes, decorators, eager annotations, defaults and functions with deduced return types
- Put `[TYPES]` before `[VALUES]` when the values are instances of the file's types
- Keep a constant those types need (an array extent) beside its first reader
- Open `[TYPES]` with independent `type` declarations (TypeScript, Python), under `[ALIASES]` when they form a distinct group
- Follow with constraints and contracts (interfaces, protocols or traits), then concrete types and their implementations
- Keep inferred types beside their schemas, cases with their enums and variants with their unions
- Keep methods and conformances with the type declared here. Put implementations for types declared elsewhere in `[OPERATIONS]`
- Keep a dependent value with the operations that define it and a private helper with its caller. Place shared prerequisites first
- Classify a macro by what it declares or computes. Preserve parameter and arm order. Place macros with textual scope before the modules that use them
- Within a type, order nested declarations and cases, stored state, construction and destruction, derived properties, operations and explicit cleanup
- Follow required field and access order. Keep members in their original type body or extension
- Order related operations by lifecycle or domain sequence. Lead with the public operation and follow with its private steps where lookup permits
- Keep setup, exercise and cleanup in execution order. Group cases by behavior and benchmarks by operation
- Organize sample programs and shared support libraries by their own declarations. Reserve `[TESTS]` for suites and cases their runner executes
- Classify Objective-C class extensions and `@implementation` blocks as types, and categories on SDK classes as operations
- Place Typst template `#set` and `#show` rules in `[COMPOSITION]` and document markup in `[ENTRY_POINTS]`
- Place jq constants in `[VALUES]`, filter defs in `[OPERATIONS]` and input bindings with the main filter in `[ENTRY_POINTS]`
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
- Omit dividers where the format groups its entries, as the braces of a Clang module map and the YAML keys of API notes do
- Use native structure in formats without comments. Keep generated files, patches, snapshots and literal inputs in their producer's format

## [10]-[PUBLIC_NAMES]

Keep visibility on declarations. Use a closing section for a separate export list. Preserve module directives in their required positions.

| [INDEX] | [MECHANISM]                    | [PLACEMENT]                                                                                 |
| :-----: | :----------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Python                         | End the defining module with `__all__` for names other distributions can use                |
|  [02]   | JavaScript and TypeScript      | Close ES modules with local exports. Mark type-only names. Keep host entry forms            |
|  [03]   | Rust                           | Lead with `mod` and `pub mod`. Mark items with `pub` and close with public `pub use` lists  |
|  [04]   | C++ modules                    | Group imports and re-exports after the module declaration. Mark public declarations         |
|  [05]   | C, Objective-C and C++ headers | Declare the API in headers. Keep linkage, symbol visibility and module map exports distinct |
|  [06]   | Swift, C# and Java             | Apply access modifiers to declarations. Java exports packages in its module descriptor      |
|  [07]   | Metal                          | End with kernel, stage, visible and stitchable functions, instantiations after templates    |
|  [08]   | Typst                          | Bind public names at top level, or scope private bindings and end with `[EXPORTS]`          |
|  [09]   | `jq`                           | Declare public module defs at top level and nest private helpers inside their caller        |

Preserve evaluation order for imports, re-exports and default expressions. Keep textual includes in the global module fragment of a C++ module.

Bash `export` sets the environment for child processes. Place it before the commands that need it. In jq, mq and Typst, put definitions before their callers, with the main filter or exported binding last. [SQL](SQL.md) defines objects in a schema. Order DuckDB macros, queries and writes by their dependencies.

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
- Keep CMake `find_package()` then `include()` in `# --- [DEPENDENCIES]` unless order requires otherwise; then targets and installation
- Order a Clang module map as `use` lines, the umbrella, exclusions and `export`
- Keep bindings beside their consumers
- Preserve CSS layer order, the cascade and document order in markup
- Use native formatters for layout and import sorting. Limit automatic sorting to interchangeable entries within one group
