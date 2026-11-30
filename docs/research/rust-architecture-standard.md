# [RUST_ARCHITECTURE_STANDARD]

Rasm's Rust architecture as rules, each with its evidence, and Zirbana's layout held against them. Rasm read at `89c55913e` (2026-11-29), Zirbana at `02cb5cc`. Evidence forms: a Rasm path, a Rasm commit hash, a Rasm memory name (`memory:<name>`), or the owner's words with their date. A row marked inferred rests on a reading of several facts and on no stated rule. No row proposes Zirbana's crate list.

## [01]-[SOURCES]

Read whole or by every line that states a rule:

| [INDEX] | [SOURCE]                                                                                                                                                                                                             | [HOLDS]                                                                 |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `CLAUDE.md`, `AGENTS.md` (one file, identical)                                                                                                                                                                       | Code quality, folders, sections, Rust section labels                    |
|  [02]   | `README.md`                                                                                                                                                                                                          | Repository tree, workspace roots, test placement                        |
|  [03]   | `libs/ARCHITECTURE.md`, every `PLACEMENT.txt` under `libs`                                                                                                                                                           | Tiers, names, folders, placement; no Rust tree section                  |
|  [04]   | Root `Cargo.toml`, `rust-toolchain.toml`, `.cargo/config.toml`                                                                                                                                                       | Members, catalog, lints, profiles, toolchain, build settings            |
|  [05]   | `.config/rustfmt.toml`, `.config/clippy.toml`, `.config/nextest.toml`                                                                                                                                                | Layout, restricted APIs, naming thresholds, test profiles               |
|  [06]   | `tools/dylint` (74 files)                                                                                                                                                                                            | Lint library `rasm-lints`, every lint description, `items/*` read whole |
|  [07]   | 35 libraries under `libs/rust/*/*` and `products/ai/muxer`                                                                                                                                                           | Manifests, module trees, every `lib.rs` section and module line         |
|  [08]   | `tests/libs/rust`, `tests/products/ai/muxer`, `tests/support/rust`                                                                                                                                                   | Suite packages and their targets                                        |
|  [09]   | `docs/research/rust-workspace/{architecture,package-api}.md`, `plan/06-packages-and-names.md`, `plan/07-crate-entries.md`                                                                                            | Reasons behind the 2026-11-07 renames and the entry form                |
|  [10]   | Skills `code:reduce` Rust reference, `rust:testing` suites reference                                                                                                                                                 | Export form, error form, suite packages                                 |
|  [11]   | 161 commits since 2026-11-01 touching `libs/rust`, `Cargo.toml`, `tools/dylint`                                                                                                                                      | Renames, moves, splits, merges                                          |
|  [12]   | Memories `library-tiers-and-names`, `naming-from-the-field`, `schemas-few-and-derived`, `library-rebuilds-read-whole`, `phase-work-in-focused-parts`, `reverted-settings-need-new-evidence`, `no-loose-config-files` | Owner rulings                                                           |
|  [13]   | Atuin threads of Rasm and Zirbana sessions, user messages                                                                                                                                                            | Owner's words, quoted in [12]                                           |
|  [14]   | Zirbana `CLAUDE.md`, `docs/ARCHITECTURE.md` [06], `docs/STANDARD.md`, memories `naming-from-the-field`, `crate-rebuilds-read-whole`, `product-ambition`                                                              | Zirbana's own rules                                                     |

`libs/ARCHITECTURE.md` holds tree sections for TypeScript ([08]) and Swift ([09]) and none for Rust, and its rules [01] to [07] apply to "every language alike" (its opening line).

## [02]-[WORKSPACE]

- One virtual root with `resolver = "3"` and `members` as path globs, `["libs/rust/*/*", "products/ai/muxer", "tests/libs/rust/*/*", "tests/products/ai/muxer", "tests/tools/dylint", "tests/tools/dylint/stable", "tools/dylint"]` — `Cargo.toml:5-8`; globs came back after explicit rows in `38f246ce9`, which `fe5c1e595` had needed while a tests folder held no manifest
- `[workspace.package]` holds `edition = "2024"` alone, and each member states `version = "0.1.0"` — `Cargo.toml:12-13`; `8aa64d93c` set every manifest to 0.1.0, `1613f09d5` made releases independent per package
- `exclude` names folders whose crates belong to no member, each with its reason — `Cargo.toml:7`
- Libraries sit under `libs/rust/<category>/<crate>`, products under `products/<category>/<product>`, tests under `tests/` mirroring the source path, repository checkers under `tools/` — `README.md` [01]
- No `src/` folder: `[lib] path = "lib.rs"` and `[[bin]] path = "main.rs"` beside `Cargo.toml` — every Rasm manifest; `CLAUDE.md` [04] "no `src/`"; `architecture.md` notes it as Deno's `ext/*` form, kept in `99cc51d09`
- Build settings that differ by build mode use Cargo's own switch (profile rows, `[profile.dev.package.<name>] rustflags`), never a script — `CLAUDE.md` opening list; `.cargo/config.toml` `[profile.*.package]`
- `target-dir = ".artifacts/cargo"` and `build-dir = "{workspace-root}/.cache/cargo"` — `.cargo/config.toml` [BUILD]
- `fine-grain-locking` stays off, as cargo#17508 deadlocked 4 of 4 concurrent builds — `memory:reverted-settings-need-new-evidence`; `checksum-freshness` and `fingerprint = "content"` stay on, `feature-unification = "workspace"` stays
- Checker files sit in `.config/` where the tool takes a path setting: `.config/clippy.toml` through `[env] CLIPPY_CONF_DIR`, `.config/rustfmt.toml`, `.config/nextest.toml`, `.config/deny.toml` — `.cargo/config.toml` [ENV]; `59b914b62` moved them; `README.md` [02]
- No loose settings file beside a manifest the tool already reads — `memory:no-loose-config-files`; `Cargo.lock` stays at the root (tried 2026-11-29, CI run 46256729908)

## [03]-[FOLDERS_AND_CATEGORIES]

- Category folders name a field outliving their members, never a mechanism — `CLAUDE.md` [04]; `libs/ARCHITECTURE.md` [04]
- Category folders hold categories or packages, never both — `libs/ARCHITECTURE.md` [04]
- No flat folders — `CLAUDE.md` [04] "no flat folders"; Rust practice: 11 categories hold 2 to 6 crates each, `data` one
- Growing categories hold a `placeholder/` folder with `PLACEMENT.txt` alone, naming which siblings join and under which term — `libs/ARCHITECTURE.md` [04]; `memory:library-tiers-and-names`; no Rust category holds one today
- Packages of more than one concept keep code in concept folders under a root `PLACEMENT.txt` — `libs/ARCHITECTURE.md` [04]
- Folders are the package name without its `rasm-` prefix, so a rename moves the folder and its `tests/` mirror — `architecture.md` naming scheme 4; `rasm-dependency-graph` sits at `graphs/dependency-graph`
- Folders can repeat their category (`graphs/graph-layout`, `drawing/drawing`) where the field's noun carries the category word — `architecture.md` scheme 3, rerun's `crates/viewer/re_viewer` as precedent
- Categories were renamed when their word named a mechanism or a consumer: `cli/` became `terminal/`, `transport/` folded into `services/`, `services/process` moved to `runtime/` — `034f30452`
- Libraries sit in one tier (agent, host, OS, field), imports point down the tier table, and a field library names no vendor — `libs/ARCHITECTURE.md` [02]; every Rust crate is field tier
- Each declaration goes to the first owner stating its subject: one application's fact to its package, a vendor-wide fact to the vendor's platform package, behavior naming no vendor to a field library, one product's value to that product as caller data — `libs/ARCHITECTURE.md` [07]

## [04]-[CRATE_NAMES]

- Every package takes the workspace prefix, hyphenated: `rasm-<term>` — `architecture.md` scheme 1; `Cargo.toml` `[MEMBERS]`; lint `non_kebab_case_packages`
- Each name after the prefix is the field's own term for what the crate holds: a format or standard by its name (`pdf`, `ifc`, `bcf`, `dwg`, `arrow`, `typst`, `mcp`), a discipline by its term (`optimization`, `signal-processing`, `numerical-analysis`, `regression`, `form-finding`), an object by the practitioner's term (`drafting`, `mesh`, `site`) — `architecture.md` scheme 2; `99cc51d09`
- Discipline names take the noun of the field, never the verb or the agent: `optimize` became `optimization` ("Noun form of the field"), `analysis` became `numerical-analysis`, `spectra` became `signal-processing` — `architecture.md` rename table
- Names take a bare field term only when their unit holds that field whole in general form, and units holding one kind of N takes that kind's qualifier — `libs/ARCHITECTURE.md` [03]; `memory:library-tiers-and-names` (owner ruling 2026-11-28)
- Category words join a name where the bare noun is ambiguous inside the workspace or inside Rust: `dependency` became `dependency-graph` ("bare dependency reads as a Cargo dependency"), `layout` became `graph-layout` (collides with `typst-layout` and DWG layouts), `network` became `network-analysis` — `architecture.md` scheme 3
- Names state the concept a unit holds, never its mechanism, plugin format, or runtime — `libs/ARCHITECTURE.md` [03]; the owner called the `uxp` folder convention "nonsense" (`memory:library-tiers-and-names`)
- Names a host, wire format, or tool resolves stay exact — `libs/ARCHITECTURE.md` [03]
- Coined compounds are refused even when it reads well — `architecture.md` scheme 6; `CLAUDE.md` [04] "no coined names"
- One program takes one name: binary `rasm-mcp-bridge` became `rasm-mcp-proxy`, the library's own term — `architecture.md` gap 8
- Binaries take their package name, which is also the installed command (`[[bin]] name = "mcp-muxer"` in package `mcp-muxer`) — `architecture.md` scheme 5; `products/ai/muxer/Cargo.toml`
- Product packages carry no `rasm-` prefix and take the product's own name (`mcp-muxer`, its suite `mcp-muxer-tests`) — `products/ai/muxer/Cargo.toml`, `tests/products/ai/muxer/Cargo.toml`
- Crates split where a consumer can depend on one side without the other's closure, where a runtime or toolchain differs, or where an owner differs; size alone is no reason, and two crates every consumer takes together are one — `architecture.md` principles 1 to 3; `99cc51d09` merged `rasm-telemetry` into the process entry, `rasm-annotation` with `rasm-sheets`, split `rasm-bcf` out of `rasm-ifc` (24 packages off IFC consumers) and `rasm-regression` out of numerical analysis (28 packages off weather)
- Crates hold no type, format, or term that exists for one consumer — `architecture.md` principle 7; `CLAUDE.md` [04] "Libraries state capability and take policy as caller data, naming no product"
- One concept takes one object: "2 objects for 1 concept" is refused, and the struct and enum count goes down — owner, 2026-11-03, see [12]

## [05]-[MODULES_AND_FILES]

- Modules are `name.rs`, with a `name/` folder beside for children, and no `mod.rs` — lint `mod_module_files`; dylint `ORPHAN_MODULE` refuses a source file or `mod.rs` folder no module declares (`tools/dylint/items/modules.rs:44`)
- No inline `mod` outside tests — lint `inline_modules`
- File and module names state the concept they hold, mostly plural nouns of a family (`booleans`, `sections`, `dimensions`, `tolerances`, `centrality`), process nouns (`authoring`, `editing`, `extraction`, `relaxation`, `refinement`), or a format (`epw`, `xml`, `ods`) — module trees of all 36 crates (35 libraries and the muxer)
- Folders inside a crate exist where a module holds children of one concept: `pdf/authoring/`, `pdf/editing/`, `mcp/proxy/`, `mcp/app/`, `dwg/linework/` — module trees
- Item names do not repeat their module's name — lint `module_name_repetitions` ("paths state module once")
- Crate-private free items with one reader nest inside that reader, and functions forwarding their parameters unchanged are deleted — dylint `SINGLE_READER`, `FORWARDING_FUNCTION` (`items/modules.rs:45-46`)
- Crate-private traits with one implementor, one-field structs with no impl beyond `Debug`, and types repeating another's fields are refused — dylint `SINGLE_IMPL_TRAIT`, `NEEDLESS_STRUCT`, `DUPLICATE_TYPE`, `DUPLICATE_BODY`
- No tiny or oversized files: crates run from one file (`regression` 765 lines, `process` 595, `http` 201) to 17 files (`pdf` 3562 lines), and a one-file crate is a kept form — `CLAUDE.md` [04]; `architecture.md` gap 9
- Code files hold section dividers and tool directives alone, with no other comment — `CLAUDE.md` [05]; lint `missing_errors_doc` and `missing_panics_doc` allowed as "Names and types state each contract"; `missing_crate_level_docs` allowed

## [06]-[CRATE_ROOT]

- `lib.rs` opens with the crate's `#![feature(..)]` line (gated by `cfg_attr` per feature where a gate serves one feature), then imports, then the crate's shared declarations under section dividers — every `lib.rs`; `rust:coding` language-features reference
- Roots hold the crate's core: its shared models, its one error enum, and operations over them, and file modules hold the rest — 34 of 35 library roots hold `[MODELS]` or `[ERRORS]`; `mcp/lib.rs` keeps its error in `error.rs`
- `mod` lines sit under `[COMPOSITION]`, `pub use` lists under `[EXPORTS]` — `CLAUDE.md` [05] Rust rows
- File modules are private, and each public item has one path, stated once in a root `pub use` list — `plan/07-crate-entries.md` goal; `99cc51d09` ("Crate roots keep file modules private and list public items in pub use under [EXPORTS]"); `code:reduce` Rust row [11] "Split export forms -> one root `pub use` list"
- Modules stay `pub mod` only where another package imports the module itself as a namespace (`rasm_stats::descriptive`) or where its names collide with a name bound in its parent — `plan/07-crate-entries.md` table; 37 `pub mod` against 97 private `mod` lines across library roots today
- Modules holding file modules of their own take the same `[EXPORTS]` form — `plan/07-crate-entries.md` [01]
- `unreachable_pub` and `unnameable_types` hold the form: a `pub` item the root never reaches fails — `Cargo.toml:758-759`
- No re-export of a dependency's module, glob, value, macro, or a dependency type no exported signature names; each consumer imports the dependency itself — dylint `REEXPORTED_DEPENDENCY` (`items/imports.rs:43`); `CLAUDE.md` [03] "reference a package directly in every project that names its types"
- Feature-gated modules take `#[cfg(feature = "<module>")]` on the `mod` and `pub use` lines, a feature named by the module it turns on (`proxy`, `app`, `telemetry` in `rasm-mcp`; `logs`, `export`, `metrics`, `process` in `rasm-telemetry`) — `services/mcp/{lib.rs,Cargo.toml}`
- Binary `main.rs` files are a thin entry over library code, unless its only consumer is a process in another language — `architecture.md` principle 5; `products/ai/muxer` holds `main.rs` and `daemon.rs` (589 lines) over five `rasm-*` libraries

## [07]-[SECTIONS_AND_PLACEMENT]

- Sections follow `[TYPES]`, `[CONSTANTS]`, `[MODELS]`, `[ERRORS]`, `[SERVICES]`, `[OPERATIONS]`, `[COMPOSITION]`, `[EXPORTS]`, and a file omits a section it holds nothing for — `CLAUDE.md` [05]
- Traits and unit enums are `[TYPES]`, payload enums `[MODELS]`, error enums `[ERRORS]`, `impl` blocks in their type's section, a lint pass `impl` in `[COMPOSITION]` — `CLAUDE.md` [05] Rust rows
- Subsections name what their members do (`[RESAMPLING]`, `[CALENDAR]`, `[CODECS]` in `weather/lib.rs`; `[ARCHIVES]`, `[NAMES]` in `bcf/lib.rs`) — every root
- Inherent `impl` blocks stay in one block per type — lint `multiple_inherent_impl` ("members stay in their type's section")
- One `thiserror` enum per crate, named `<Field>Error` after the raising package, never `Error` — lint `error_impl_error`; `code:reduce` Rust [04] "one thiserror enum per crate"; each of the 35 libraries holds one (`console` holds `EncodingError` and `OutputError`, `mcp` adds `ToolError<E>`)
- Error variants keep typed sources, never text, erased, or empty sources — dylint `UNTYPED_ERROR`, `STRINGIFIED_ERROR`, `SOURCE_IN_ERROR_MESSAGE`, `MANUAL_ERROR_IMPL`, `REDUNDANT_ERROR_CONVERSION`
- Each crate error converts into a `sysexits::ExitCode` at the host — `Cargo.toml:66`; `telemetry/lib.rs` `From<ObservabilityError> for sysexits::ExitCode`
- Models are few and derived: one tagged union holds a set of cases, one record a request and its stored and printed forms, with no type pair beside one another (`InterfaceMap` beside `InterfaceMaps`) — `memory:schemas-few-and-derived` (owner, 2026-11-26: "an unbelievable schema explosion", four to five per library as the measure)
- Operations are pure transforms over models, effects stay at boundaries, and `[SERVICES]` holds types owning a resource or handle — `CLAUDE.md` opening list and [05]

## [08]-[TESTS]

- Suites sit under `tests/` at the source path they test: `tests/libs/rust/<category>/<crate>`, `tests/products/<category>/<product>`, `tests/tools/dylint` — `README.md` [07]; `38f246ce9` ("centralize every suite under root tests/ mirroring the source tree")
- One suite package per tested package, named `<package>-tests`, with one `[[test]]` target named by the folder (`rasm-dependency-graph-tests`, target `dependency-graph`, `path = "main.rs"`) — `tests/libs/rust/graphs/dependency-graph/Cargo.toml`; `fe5c1e595` ("one test project per package")
- Library manifests set `test = false`, `doctest = false`, `bench = false` on `[lib]`, so no library harness builds — every library manifest
- Support crates, one per language, hold shared fixtures: `rasm-testing` at `tests/support/rust` — `tests/support/rust/Cargo.toml`
- Built binaries reach their suite through an artifact dependency (`mcp-muxer = { path = "products/ai/muxer", artifact = "bin" }`) — `Cargo.toml:736`; `38f246ce9` removed `escargot`
- Real services take a package of their own outside the default filter — `rust:testing` suites reference [01] row [04]
- Test modules name the subject they test, never a crate or a mechanism — `rust:testing` suites reference [01]
- Tests are written only at the owner's request — `CLAUDE.md` opening list; 5 of 35 libraries hold a suite

## [09]-[MANIFESTS_AND_DEPENDENCIES]

- `[workspace.dependencies]` is the one catalog: every external crate one row, pinned, with a trailing comment stating what the crate does for the workspace and why a feature or default is set or dropped — `Cargo.toml:17-694`
- Rows sit in groups named by responsibility or field, never by vendor: `[ASYNC]`, `[CONCURRENCY]`, `[CACHES]` (redis), `[DATA_STORAGE]` (sqlx, clickhouse, S3), `[MESSAGING]`, `[TRANSFER]` (russh, object_store), `[OBSERVABILITY]`, `[TESTING]` — `Cargo.toml` group dividers; `CLAUDE.md` [03] "group ... dependency rows by responsibility and order each group consistently"
- Rows inside a group run in an order of responsibility, not alphabet, and `=` and comments align in columns — `Cargo.toml` (tombi realigns, `plan/06` step 9)
- Member rows close the catalog under `[MEMBERS]`, with `path` and `version` — `Cargo.toml:696-736`
- Member manifests open each table with a divider (`[PACKAGE]`, `[TARGETS]`, `[FEATURES]`, `[DEPENDENCIES]`, `[LINTS]`), state one `description` naming the capability, and close with `[lints] workspace = true` — every member manifest; `plan/06` step 7
- Member dependency rows follow catalog order, written `name = { workspace = true }`, with internal crates last — `services/mcp/Cargo.toml`; `plan/06` step 7 sorts each run by catalog position
- Crates name each dependency whose types they name, never through a transitive reexport — `CLAUDE.md` [03]
- Dependency gaps close with a package, its configuration, a newer release, or a typed decode, never a copy of its types; newest releases, prereleases included — `CLAUDE.md` [03]
- Git dependencies and `[patch]` rows state the commit and the release it waits for — `Cargo.toml` `fmi`, `umya-spreadsheet`, `[patch.crates-io] citationberg`

## [10]-[LINTS]

- Every rustc, clippy, cargo, and rustdoc group sits at deny with priority -1, and `warnings` at deny — `Cargo.toml` [LINTS]
- Named restriction lints sit in groups by concern, each with its reason: `[PARTIALITY]`, `[OUTPUT]`, `[ATTRIBUTES]`, `[RESULTS]`, `[EXPRESSIONS]`, `[PATTERNS]`, `[NUMERICS]`, `[CASTS]`, `[STRINGS]`, `[OWNERSHIP]`, `[CONCURRENCY]`, `[DECLARATIONS]`, `[VISIBILITY]`, `[MODULES]`, `[NAMING]` — `Cargo.toml:775-895`
- `[ALLOWED]` rows each state the conflict that makes the lint wrong for the workspace (`redundant_pub_crate` against `unreachable_pub`, `too_many_lines` as "data dependency decides composition") — `Cargo.toml:897-910`
- Naming lints shape every name: `module_name_repetitions`, `min_ident_chars` (single letters only for axes and channels, `.config/clippy.toml` `allowed-idents-below-min-chars`), `single_char_lifetime_names`, `shadow_unrelated`, `error_impl_error`, `renamed_function_params`, and clippy thresholds `enum-variant-name-threshold = 2`, `struct-field-name-threshold = 2` — `Cargo.toml` [NAMING]; `.config/clippy.toml` [NAMING]
- Nesting stops at 3 levels: `excessive-nesting-threshold = 4` — `.config/clippy.toml`; `CLAUDE.md` [04]
- Restricted APIs carry a replacement and reason by path: wall clock through `jiff`, environment through `#[arg(env)]`, files through `fs-err`, randomness passed in, temporary folders with an explicit parent, no `try_join` — `.config/clippy.toml` `disallowed-*`
- Dylint library `rasm-lints` (`tools/dylint`, registered as `rasm_lints`) refuses shapes clippy lacks, in ten families: concurrency, duplication, errors, expressions, interior mutability, items (modules and imports), macros, manual forms, patterns, representation — `tools/dylint/lib.rs:527-536`, `Cargo.toml` `[workspace.metadata.dylint]`
- Representation lints refuse stringly values (`STRINGLY_TYPED_VALUE`, `UNTYPED_JSON_ACCESS`, `STRINGIFIED_UUID`), sentinels (`SENTINEL_DEFAULT`, `EMPTY_STRING_DEFAULT`), flag pairs (`REDUNDANT_OPTION_FLAG`, `OPTION_FIELDS_AS_RESULT`), and per-variant constant tables (`VARIANT_CONSTANT_FUNCTIONS`, `MANUAL_VARIANT_ARRAY`) — `tools/dylint/representation/*`
- Pattern lints refuse catch-all arms and `..` over workspace types (`WILDCARD_WORKSPACE_ENUM_MATCH_ARM`, `REST_PATTERN_WORKSPACE_FIELD`) — `tools/dylint/patterns/*`
- Checkers flagging correct code, forcing a declaration, or naming a repository path or product are rebuilt or deleted, never obeyed — `CLAUDE.md` [04]; `1afc69cd6` deleted 22 ast-grep rules and clippy `arithmetic_side_effects`
- Each suppression is `#[expect(.., reason = "..")]`, and a crate needing a lint off for an FFI call takes a profile `rustflags` row naming that call — lints `allow_attributes`, `allow_attributes_without_reason`; `.cargo/config.toml` `[profile.*.package]`

## [11]-[TOOLCHAIN_AND_PROFILES]

- One dated nightly with the `clippy_utils` commit that builds on it, moved together — `rust-toolchain.toml` (`nightly-2026-11-23`); `1c415169e`
- Components: `clippy`, `rustfmt`, `rust-analyzer`, `rust-src`, `rust-docs-json`, `llvm-tools`, `rustc-dev` — `rust-toolchain.toml`; the owner asked for `rust-docs-json` on 2026-11-28 so std gets a JSON inventory
- Unstable Cargo features stated in `[unstable]`: `bindeps`, `feature-unification`, `git = "shallow-deps"`, `build-analysis`, `checksum-freshness`, `profile-rustflags`, `gc` — `.cargo/config.toml`
- Rustfmt: edition 2024, style edition 2027, `max_width = 200`, `fn_single_line`, `where_single_line`, `use_small_heuristics = "Max"`, `group_imports = "StdExternalCrate"`, `imports_granularity = "Module"`, `error_on_line_overflow`, `error_on_unformatted` — `.config/rustfmt.toml`
- Profiles: `dev` with `debug = "line-tables-only"` and dependencies without debug info, `release` with `strip = "symbols"`, `dist` inheriting `release` with `panic = "abort"` and `overflow-checks = true` — `Cargo.toml` [PROFILES]

## [12]-[OWNER_RULINGS]

Owner's words, quoted as written:

| [INDEX] | [DATE]     | [WORDS]                                                                                                                                                                                        | [SOURCE]                         |
| :-----: | :--------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------- |
|  [01]   | 2026-11-03 | "2 objects for 1 concept, not optimized performance, and fundamentally weak ... heavily reducing structs/types/enums/surface"                                                                  | Rasm thread `01a1a2e8`, #7793    |
|  [02]   | 2026-11-06 | "if we have libs/rust/services/process - its unacceptable to have the eng/ be that big"                                                                                                        | Rasm thread `01a1b015`, #2373    |
|  [03]   | 2026-11-14 | "for folders/etc the names cannot be coined, or unusual, and need to be actually leveraged/made from the docs/research/spec"                                                                   | Zirbana thread `01a1d815`, #313  |
|  [04]   | 2026-11-14 | "no coined terms/nonsense, or unusual structure - rust project arhcitecture fully understood ... ensure our scaffold architecture isnt nonsense and invented, it very likely is"               | Zirbana thread `01a1d815`, #622  |
|  [05]   | 2026-11-26 | "an unbelievable schema explosion"                                                                                                                                                             | `memory:schemas-few-and-derived` |
|  [06]   | 2026-11-28 | No unit takes a broad name while holding one kind of N; the `uxp` convention "nonsense"                                                                                                        | `memory:library-tiers-and-names` |
|  [07]   | 2026-11-28 | "EVERYTHING NEEDS TO BE IMPROVED IN NAMING, REMOVING ANY IMPLICATIONS THAT FUNCTIONALITY IS MADE FOR JUST ATELIER OR MCP OR AI"                                                                | Rasm thread `01a2257d`, #0       |
|  [08]   | 2026-11-29 | ".gitkeep was for sibling folders ... so that we odn' thave poorly named categories + packages within where a package is basically the entirety of the category, or the pairing is just wrong" | Rasm thread `01a2257d`, #983     |
|  [09]   | 2026-11-29 | "most things being category/package/<content>/ and that contents organization, file names, folder names, code functionality names"                                                             | Rasm thread `01a2257d`, #1427    |
|  [10]   | 2026-11-29 | "generally poor things like "runtime" and catch-all, poorly made categories, where a better category should be made"                                                                           | Rasm thread `01a2257d`, #1429    |

Rulings [07] to [10] were given over `libs/typescript` and state the rule for every language, as `libs/ARCHITECTURE.md` does. Ruling [10] names `runtime`, which is also a Rust category of Rasm (`libs/rust/runtime/{cli,process,telemetry}`): Rasm's Rust tree trails its newest ruling there.

## [13]-[ZIRBANA_LAYOUT]

Zirbana's layout item by item, `Agrees`, `Breaks`, or `Product form` (argued in [15]):

| [INDEX] | [ITEM]                                              | [ZIRBANA]                                                                                                                        | [VERDICT]                   | [RULE] |
| :-----: | :-------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------- | :-------------------------- | :----- |
|  [01]   | Virtual root, resolver 3                            | `Cargo.toml:3-4`                                                                                                                 | Agrees                      | [02]   |
|  [02]   | Member layout                                       | `crates/*` flat, 12 crates                                                                                                       | Breaks                      | [03]   |
|  [03]   | Version                                             | One `[workspace.package] version = "0.0.0"`                                                                                      | Product form                | [02]   |
|  [04]   | `src/` folders                                      | Every crate holds `src/`                                                                                                         | Breaks                      | [02]   |
|  [05]   | Folder drops prefix                                 | `crates/types` is `zirbana-types`                                                                                                | Agrees                      | [03]   |
|  [06]   | Package prefix                                      | `zirbana-<term>`                                                                                                                 | Agrees                      | [04]   |
|  [07]   | Binary name                                         | Package `zirbana-cli`, binary `zirbana`                                                                                          | Breaks                      | [04]   |
|  [08]   | Binary depth                                        | `cli` holds 2641 lines: commands, host, local, resources                                                                         | Breaks                      | [06]   |
|  [09]   | `mod.rs`, inline modules                            | None                                                                                                                             | Agrees                      | [05]   |
|  [10]   | Root export form                                    | `types`, `store`, `worker`, `resolver` private with `pub use`; `drivers`, `planner`, `providers` `pub mod` per module            | Breaks in three             | [06]   |
|  [11]   | Dependency re-export                                | `worker/src/lib.rs` `pub use croner::{CronError, Direction}`, `pub use jiff::Timestamp`                                          | Check                       | [06]   |
|  [12]   | Error placement                                     | `error.rs` in `cli`, `codegen`, `drivers`, `planner`, `store`, `worker`; in `lib.rs` in `document`                               | Breaks                      | [07]   |
|  [13]   | One error per crate                                 | `codegen` holds `CodegenError` and `ConfigError`; `catalog` `ClosureError`; `types` `AuthConfigError`                            | Breaks                      | [07]   |
|  [14]   | Error names                                         | `DriverError`, `PlanError`, `StoreError`, `DocumentError`, `CodegenError`, `WorkerError`                                         | Agrees                      | [07]   |
|  [15]   | Section dividers                                    | Every root                                                                                                                       | Agrees                      | [07]   |
|  [16]   | Suite placement                                     | One `tests` package for every engine crate, `live-tests` apart, `crates/worker/tests` inside its crate                           | Product form                | [08]   |
|  [17]   | Catalog groups                                      | `[DOCKER]`, `[BUILDKIT]`, `[SSH]`, `[VALKEY]`, `[POSTGRESQL]`, `[GIT]` beside responsibility groups                              | Breaks                      | [09]   |
|  [18]   | Catalog order                                       | `[MEMBERS]` first, rows alphabetical, columns unaligned                                                                          | Breaks                      | [09]   |
|  [19]   | Member manifests                                    | No dividers, rows alphabetical, `name.workspace = true`                                                                          | Breaks                      | [09]   |
|  [20]   | `default-features = false`                          | Every catalog row                                                                                                                | Product form                | [09]   |
|  [21]   | Lint table                                          | Same groups; adds `indexing_slicing`, `filetype_is_file`, three unsafe-comment lints; lacks `deprecated_attributes_without_note` | Agrees                      | [10]   |
|  [22]   | Dylint                                              | Rasm's `rasm-lints` by git commit                                                                                                | Agrees                      | [10]   |
|  [23]   | Toolchain                                           | Same nightly; lacks `rust-docs-json`, `llvm-tools`; adds release targets                                                         | Breaks in components        | [11]   |
|  [24]   | Profiles                                            | `release` adds `lto = "fat"`, `codegen-units = 1`; `dist` lacks `overflow-checks = true`                                         | Product form, `dist` breaks | [11]   |
|  [25]   | `fine-grain-locking`                                | `true` in `.cargo/config.toml` "Agents share one checkout"                                                                       | Breaks                      | [02]   |
|  [26]   | Checker file place                                  | `rustfmt.toml`, `clippy.toml` at root, no `CLIPPY_CONF_DIR`                                                                      | Product form                | [02]   |
|  [27]   | Task runner                                         | `xtask` with `cargo xtask write`, `check`, `bump`                                                                                | Product form                | [15]   |
|  [28]   | Crates named in `ARCHITECTURE.md` [06.1] and absent | `zirbana`, `worker-c`, binding crates                                                                                            | Unread here                 | [16]   |

Concepts split across crates by pipeline stage, one module name in several crates:

| [INDEX] | [CONCEPT]  | [MODULES]                                                                                                              |
| :-----: | :--------- | :--------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Docker     | `planner/src/docker{.rs,/}` (5 files), `drivers/src/docker{.rs,/}` (7 files)                                           |
|  [02]   | Supervisor | `planner/src/supervisor/{launchd,systemd}.rs`, `drivers/src/supervisor/{launchd,systemd}.rs`                           |
|  [03]   | Share      | `planner/src/share.rs`, `drivers/src/share/{postgres,seaweedfs,traefik,valkey}.rs`, `resolver/src/shares.rs`           |
|  [04]   | Machine    | `planner/src/machine.rs`, `drivers/src/machine.rs`                                                                     |
|  [05]   | PostgreSQL | `catalog/src/postgres.rs`, `drivers/src/share/postgres.rs`, `worker/src/postgres.rs`                                   |
|  [06]   | Keep       | `types/src/keep.rs`, `resolver/src/keep.rs`                                                                            |
|  [07]   | Local      | `document/src/local.rs`, `cli/src/local.rs`                                                                            |
|  [08]   | Registry   | `types/src/registry.rs`, `planner/src/docker/registry.rs`, `drivers/src/registry.rs`, `drivers/src/docker/registry.rs` |

Rasm's crate rule ([04]) accepts a boundary that keeps a closure out of a consumer, and `drivers` alone naming `bollard` and `russh` while `tests` reads `planner` (`ARCHITECTURE.md` [06.4]) is such a boundary. Rasm's folder rule ([03], `CLAUDE.md` [04] "its folders group files of one concept") and placement rule (`libs/ARCHITECTURE.md` [07], one owner per subject) refuse one concept spread over three crates. Both rules are Rasm's, so the conflict is real and decides the rebuild's split: inferred, the standard keeps a closure boundary and asks that each concept sit whole on one side of it.

## [14]-[REFUSED_NAMES_AND_SPLITS]

Each crate name of Zirbana against [04], with the clause that refuses or accepts it:

| [INDEX] | [CRATE]     | [VERDICT]              | [CLAUSE]                                                                                                                                                                                               |
| :-----: | :---------- | :--------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `types`     | Refused                | Names a language mechanism, every crate holds types; holds names, identities, keep, measures, refusals, secrets, registry credentials, several concepts in one unit                                    |
|  [02]   | `document`  | Conditional            | Zirbana's spec term for the declaration whole; bare noun shared with Rasm's `documents/` field and with each generated file; scheme 3 asks a qualifier where ambiguous inside the workspace            |
|  [03]   | `resolver`  | Refused, inferred      | Agent noun of a pipeline stage; Rasm names disciplines by the field's noun (`optimize` to `optimization`) and holds no `-er` crate                                                                     |
|  [04]   | `planner`   | Refused, inferred      | Same clause as `resolver`; `plan` is the field's word (OpenTofu `plan`)                                                                                                                                |
|  [05]   | `executor`  | Refused, inferred      | Same clause; 87 lines in one file, kept apart only for a direction (`Drivers` trait), which Rasm's closure rule accepts                                                                                |
|  [06]   | `drivers`   | Refused                | Names the mechanism (Nomad's plugin form) and holds docker, machine, supervisor, ssh, git, secrets, share, registry, fetch: many concepts under one plural                                             |
|  [07]   | `catalog`   | Conditional            | Platform engineering's word for ready parts; holds two concepts (members and `bases`), which `libs/ARCHITECTURE.md` [04] places in concept folders under a `PLACEMENT.txt`                             |
|  [08]   | `providers` | Refused                | Broad plural holding one kind (OpenTofu providers of five vendors); `BRIEF.md` [07] Identity row also uses "provider" for a user identity provider, so the bare word is ambiguous inside the workspace |
|  [09]   | `store`     | Refused                | Broad word holding the engine's own records while the product's catalog serves stores to consumers (`peers-stores.md`); scheme 3 qualifier clause                                                      |
|  [10]   | `codegen`   | Unsettled              | Abbreviation naming a mechanism; Rasm uses `codegen` for an Nx target verb (`034f30452`, `README.md` [06]), never a package                                                                            |
|  [11]   | `cli`       | Refused for this crate | Rasm's `rasm-cli` is the process-entry library every executable runs; Zirbana's `cli` is the product binary, whose package takes the installed command's name                                          |
|  [12]   | `worker`    | Accepted               | Field term of background-work SDKs (Temporal, apalis) for the whole published library                                                                                                                  |

Categories: Zirbana holds no category folder. Rasm's folder rule asks for category folders naming fields that outlive their members ([03]), each holding packages alone, with `placeholder/` slots where a category grows. Zirbana's `types::Category` already names the product's categories of consumer parts (`ARCHITECTURE.md` [06.2] "Categories are values of `Category` in `types`"), so a folder category word that repeats a `Category` value would name two things with one word: inferred conflict for the rebuild to settle.

Vendor placement: Zirbana's vendor facts sit by stage (`catalog/src/postgres.rs` for the pin and image, `drivers/src/share/postgres.rs` for the live calls, `providers/src/cloudflare.rs` for option types). Rasm's tiers place one vendor's facts in that vendor's unit and behavior naming no vendor in a field unit ([03], `libs/ARCHITECTURE.md` [02], [07]). Applied to Zirbana, resolver and planner logic naming no vendor is field-tier, and each vendor's or product's facts gather under its own unit: inferred from rules written for `libs/`.

## [15]-[PRODUCT_FORM]

Zirbana is one product: one engine binary, declaring packages in three languages, and one published worker library (`ARCHITECTURE.md` [06]). Rasm is a library collection with products beside it. Rules carry over as they are where their reason holds for any Rust workspace, and take a product form where their reason is a library collection's:

| [INDEX] | [RULE]                                                         | [CARRIES]              | [ARGUMENT]                                                                                                                                                                                                                                                              |
| :-----: | :------------------------------------------------------------- | :--------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Section dividers, Rust section mapping                         | As is                  | Both `CLAUDE.md` files state the same [05] table                                                                                                                                                                                                                        |
|  [02]   | No `src/`, `[lib] path = "lib.rs"`                             | As is                  | Rasm states it repository-wide (`CLAUDE.md` [04]) with no library reason; Zirbana's own `CLAUDE.md` [04] has no such line, so adoption is a choice the rebuild records                                                                                                  |
|  [03]   | No flat folders                                                | As is                  | Zirbana's `CLAUDE.md` [04] states "no flat folders" itself; `crates/*` breaks Zirbana's own rule                                                                                                                                                                        |
|  [04]   | Category folders naming fields                                 | Product form           | Rasm's categories group libraries many products read; Zirbana's categories group parts of one engine, so their words come from the engine's own fields (`BRIEF.md` categories, `SHAPE.md` terms), never from a mechanism                                                |
|  [05]   | Field names, no mechanism, no coined words, one-of-N qualifier | As is                  | Owner ruled the same for Zirbana ([12] rows [03], [04]; Zirbana `memory:naming-from-the-field`)                                                                                                                                                                         |
|  [06]   | Prefix on every package                                        | As is                  | `zirbana-` already; Rasm's own product (`mcp-muxer`) drops `rasm-` because it is a product beside libraries, and Zirbana's packages are all the product's own                                                                                                           |
|  [07]   | Binary named as its package and command                        | As is                  | Reason is one name per program (`architecture.md` gap 8), which holds for any binary                                                                                                                                                                                    |
|  [08]   | Thin binary over libraries                                     | As is                  | Reason is a consumer depending on logic without the entry; Zirbana's `tests` reads engine logic without the binary (`ARCHITECTURE.md` [06.2])                                                                                                                           |
|  [09]   | Private modules, one root `pub use` list                       | As is                  | Reason is public paths decoupled from file layout (`plan/07`), true of every crate another crate reads                                                                                                                                                                  |
|  [10]   | One error enum per crate in the root                           | As is                  | Zirbana's ledger already states "One error enum per crate" (`Cargo.toml` `thiserror` row)                                                                                                                                                                               |
|  [11]   | Independent package versions                                   | Product form           | Rasm releases each library alone (`1613f09d5`); Zirbana releases one engine and its packages together (`ARCHITECTURE.md` [06] "one Cargo workspace at one version")                                                                                                     |
|  [12]   | One suite package per tested package                           | Product form           | Rasm's reason is a mirror per independently released library; Zirbana's `tests` reads every engine crate as a consumer does and holds the metrics test across crates (`STANDARD.md` [01] row [23]); the worker builds on stable apart, matching `rust:testing` row [02] |
|  [13]   | `tests/` mirroring source paths                                | Product form           | Mirror exists to pair suite with package (`38f246ce9`); with one engine suite the mirror has one row, and `live-tests` matches `rust:testing` row [04]                                                                                                                  |
|  [14]   | Checker files under `.config/`                                 | Product form           | Zirbana refuses `CLIPPY_CONF_DIR` because it reaches every process a test starts, so a consumer's app a test lints takes this repository's bans (`STANDARD.md` [01] RULES)                                                                                              |
|  [15]   | `default-features = false` on every row                        | Product form           | Zirbana ships binaries and a library into a consumer's build, where each default feature is a crate the consumer compiles (`STANDARD.md` [03] RULES)                                                                                                                    |
|  [16]   | `release` with fat LTO                                         | Product form           | Bindings a consumer's process loads build under `release` (`Cargo.toml` profile comment); Rasm's `release` builds tools                                                                                                                                                 |
|  [17]   | `dist` with `overflow-checks = true`                           | As is                  | Reason is an overflow failing as a defect (`Cargo.toml` Rasm [PROFILES]), true of the engine binary                                                                                                                                                                     |
|  [18]   | Fine-grain locking off                                         | As is                  | Cargo issue 17508 deadlocks concurrent builds whatever the repository holds (`memory:reverted-settings-need-new-evidence`)                                                                                                                                              |
|  [19]   | Toolchain components                                           | As is                  | `rust-docs-json` and `llvm-tools` serve inventories and coverage in any workspace; release targets are Zirbana's addition                                                                                                                                               |
|  [20]   | Catalog grouped by responsibility                              | As is                  | `CLAUDE.md` [03] of both repositories states the same line                                                                                                                                                                                                              |
|  [21]   | Tier table, vendor placement                                   | Product form, inferred | Rasm's tiers order imports among libraries; inside one engine the same order holds as crate directions (`ARCHITECTURE.md` [06.4]), with vendor facts in vendor units and field logic naming no vendor                                                                   |
|  [22]   | `xtask` for generation                                         | Product form           | Rasm runs generation through Nx targets (`README.md` [06]); Zirbana holds no Nx (`ARCHITECTURE.md` [06]), and `cargo xtask` is the Cargo-native form                                                                                                                    |

## [16]-[UNSETTLED]

- Rasm's Rust tree is not in `libs/ARCHITECTURE.md`, so no Rust category list carries the owner's 2026-11-28 and 2026-11-29 rulings; `runtime/` and `services/` stand as Rasm categories after ruling [12] row [10] called `runtime` catch-all
- Rasm's `data/arrow` (one package in its category) and `drawing/drawing` stand beside ruling [12] row [08] against a package being the whole of its category; which instance yields is unread
- Rasm error names kept pre-rename crate words after `99cc51d09` (`SpectraError` in `signal-processing`, `TablesError` in `arrow`, `CadError` in `dwg`, `LineworkError` in `drawing`), so the instance drifts from the `error_impl_error` reason "each names raising package"
- Agent-noun crate names (`resolver`, `planner`, `executor`) meet no stated Rasm rule; the refusal rests on the `optimize` to `optimization` rename and on Rasm holding no such crate
- `codegen` as a package name meets no stated rule either way
- Whether `worker/src/lib.rs` re-exports of `croner` and `jiff` types pass `REEXPORTED_DEPENDENCY` depends on whether an exported signature names each type; no lint run was made
- Owner words on Rust layout come from TypeScript and Zirbana sessions; no Rasm thread holds the owner's words on the 2026-11-07 Rust renames, which `99cc51d09` and `architecture.md` record as agent research
- Crates `ARCHITECTURE.md` [06.1] names and `crates/` lacks (`zirbana`, `worker-c`, Node-API and PyO3 binding crates) were not judged
