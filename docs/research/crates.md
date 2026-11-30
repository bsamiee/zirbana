# [CRATES]

Facts behind section 03 of `STANDARD.md`: which crate owns each concern of the code and the specs at its newest release, which members of a crate in use the code can call and does not, and which concerns hold no ledger row. Crates were read on 2026-11-24 from their published source at the newest release on crates.io, a prerelease included, and from the crates.io API for versions, dates, licenses, features, and dependencies. The code was read at commit `085500c` with the working tree's uncommitted changes. A crate row cites `file:line` from that crate's root, and a code row cites `path:line` from the repository root. `worker-contract.md` holds `sqlx`, `redis`, `backon`, `napi`, `pyo3`, `csbindgen`, `croner`, `jiff` durations, `tokio`, and `tokio-util` for the worker, and this file repeats none of it. The file records facts and decides nothing: no row picks a crate, closes a gap, or proposes a type. Citations into `crates/types/src/app.rs`, `account.rs`, `document.rs`, `environment.rs`, and `local.rs`, and bare line numbers of those files, read the tree at `9bcbca3`, before commit `77f5231` moved them to `crates/document/src`.

## [01]-[LEDGER]

Each row of `STANDARD.md` section 03 against its crate's newest release:

| [INDEX] | [OWNER]                    | [NEWEST]      | [PUBLISHED] | [MANIFEST] |
| :-----: | :------------------------- | :------------ | :---------- | :--------- |
|  [01]   | `thiserror`                | 2.0.21        | 2026-09-23  | 2.0.21     |
|  [02]   | `serde`                    | 1.0.229       | 2026-07-18  | 1.0.229    |
|  [03]   | `serde_json`               | 1.0.154       | 2026-10-11  | 1.0.154    |
|  [04]   | `serde_path_to_error`      | 0.1.20        | 2025-09-15  | 0.1.20     |
|  [05]   | `syn`                      | 3.0.10        | 2026-11-09  | 3.0.10     |
|  [06]   | `cargo_metadata`           | 0.23.1        | 2025-11-12  | 0.23.1     |
|  [07]   | `fs-err`                   | 3.3.2         | 2026-10-04  | 3.3.2      |
|  [08]   | `ignore`                   | 0.4.35        | 2026-11-22  | 0.4.35     |
|  [09]   | `derive_more`              | 2.1.1         | 2025-12-22  | 2.1.1      |
|  [10]   | `nutype`                   | 0.8.0         | 2026-09-20  | 0.8.0      |
|  [11]   | `newtype-uuid`             | 1.4.0         | 2026-07-28  | None       |
|  [12]   | `jiff`                     | 1.0.2         | 2026-11-21  | 1.0.2      |
|  [13]   | `croner`                   | 5.0.0         | 2026-11-21  | 5.0.0      |
|  [14]   | `bytesize`                 | 2.7.0         | 2026-08-02  | 2.7.0      |
|  [15]   | `schemars`                 | 1.2.3         | 2026-10-12  | 1.2.3      |
|  [16]   | `clap`                     | 4.6.9         | 2026-11-20  | 4.6.9      |
|  [17]   | `sysexits`                 | 0.13.0        | 2026-02-28  | 0.13.0     |
|  [18]   | `heck`                     | 0.5.0         | 2024-03-12  | Lockfile   |
|  [19]   | `proptest`                 | 1.12.0        | 2026-10-10  | 1.12.0     |
|  [20]   | `serde_json_canonicalizer` | 0.4.1         | 2026-10-13  | None       |
|  [21]   | `sqlx`                     | 0.9.1         | 2026-11-18  | None       |
|  [22]   | `redis`                    | 2.0.0-rc.4    | 2026-11-23  | None       |
|  [23]   | `backon`                   | 1.6.0         | 2025-10-18  | None       |
|  [24]   | `napi`, `pyo3`             | 3.16.3/0.30.1 | 2026-11-23  | None       |
|  [25]   | `csbindgen`                | 1.9.8         | 2026-05-20  | None       |
|  [26]   | `russh`, `russh-sftp`      | 0.65.4/4.0.0  | 2026-11-21  | None       |
|  [27]   | `object_store`             | 0.14.2        | 2026-09-15  | None       |
|  [28]   | `age`                      | 0.12.1        | 2026-07-14  | None       |
|  [29]   | `gix`                      | 0.91.0        | 2026-11-22  | None       |
|  [30]   | `rmcp`                     | 3.11.0        | 2026-11-17  | None       |
|  [31]   | `kube`                     | 5.1.0         | 2026-11-12  | None       |
|  [32]   | None                       | None          | None        | None       |
|  [33]   | `genco`                    | 0.20.1        | 2026-11-21  | 0.20.1     |

Standing of each owner:
- [01]: `thiserror` — Newest, repository pushed 2026
- [02]: `serde` — Newest
- [03]: `serde_json` — Newest
- [04]: `serde_path_to_error` — Newest
- [05]: `syn` — Newest, beside `syn` 2.0.119 that 3 macro crates pin
- [06]: `cargo_metadata` — Newest
- [07]: `fs-err` — Newest
- [08]: `ignore` — Newest
- [09]: `derive_more` — Newest, main adds a `Hash` derive (2026-05-09) unreleased
- [10]: `nutype` — Newest, main pushed 2026-11-16
- [11]: `newtype-uuid` — Wraps a UUID alone, `TypedUuid<T>` (`src/lib.rs:180`), and its schema feature is schemars 0.8
- [12]: `jiff` — In use in `types`, where the ledger says "Named, phase 1"
- [13]: `croner` — In use in `worker`
- [14]: `bytesize` — In use in `types`
- [15]: `schemars` — Newest, main pushed 2026-10-12
- [16]: `clap` — Newest, no 5.x release, an `unstable-v5` feature
- [17]: `sysexits` — Newest
- [18]: `heck` — Newest, last commit 2025-08-09, already compiled for `clap_derive`
- [19]: `proptest` — In the manifest for `worker`, where the ledger says "Named, phase 4"
- [20]: `serde_json_canonicalizer` — Casts every integer to `f64` (`src/jcs.rs:110` to `:200`), section 05
- [21]: `sqlx` — `worker-contract.md` section 07
- [22]: `redis` — Stable 1.8.3 of the same day
- [23]: `backon` — `worker-contract.md` section 13
- [24]: `napi`, `pyo3` — `pyo3` 0.30.1 of 2026-10-14; its optional `jiff` feature names `jiff` ^0.2
- [25]: `csbindgen` — `versions.md` section 06 names `interoptopus_csharp` beside it
- [26]: `russh`, `russh-sftp` — `russh` holds 59 direct dependencies with defaults; peers `openssh` 0.11.6, `ssh2` 0.9.7
- [27]: `object_store` — Peer `opendal` 0.59.5 of 2026-10-18
- [28]: `age` — Requires `rand` ^0.8, where the lockfile holds 0.10.4
- [29]: `gix` — `git2` 0.21.0 stays refused in `deny.toml`
- [30]: `rmcp` — Peer `rust-mcp-sdk` 2.0.0 of 2026-08-27
- [31]: `kube` — Its `k8s-openapi` 0.29.0 requires `jiff` ^0.2 with no feature, where the lockfile holds 1.0.2
- [32]: None — `crates.io` search for `terraform`, `tf.json`, `opentofu` finds no typed Terraform JSON crate; `hcl-rs` 0.20.0 writes HCL
- [33]: `genco` — Newest, released 3 days before this reading

- Rows [14], [16], [17], and [18] are phase [05] crates, read in section 10
- Every crate a manifest names is at its newest release on 2026-11-24
- `syn` 2.0.119 compiles for `derive_more-impl`, `kinded_macros`, and `nutype_macros`, by `cargo tree -i syn@2.0.119`; `serde_derive`, `thiserror-impl`, `schemars_derive`, `clap_derive`, and `genco-macros` read `syn` 3
- `convert_case` 0.10 compiles for `derive_more-impl`, and 0.11 for `kinded_macros` under `nutype_macros`; `derive_more` main moved to 0.11 (`impl/Cargo.toml:29`), unreleased
- [25]: `csbindgen` 1.9.8 writes `[DllImport]` and no `LibraryImport`; `interoptopus_csharp` 0.16.6 writes `[LibraryImport]` and needs Rust 1.93

## [02]-[MEMBERS_IN_USE_CRATES]

Members of a crate a manifest names that replace a hand-written form in the code:
- [01]: Crate `genco`
  - Member: `js::Config::with_module_path`, with `js::Module::Path` imports
  - Crate source: `src/lang/js.rs:236`, `:504`
  - Code site: `crates/codegen/src/typescript/builders.rs:18`
  - Replacement: `"../".repeat(..)` building the kernel's relative path by hand
- [02]: Crate `genco`
  - Member: `Tokens::format_file` with a `js::Config`
  - Crate source: `src/tokens/tokens.rs:656`, `src/lang/js.rs:221`
  - Code site: `crates/codegen/src/typescript/builders.rs:45`
  - Replacement: `to_file_string`, which renders with a default `js::Config`
- [03]: Crate `thiserror`
  - Member: `#[error(fmt = path)]`, calling `path(fields.., formatter)`
  - Crate source: `thiserror-impl/src/attr.rs:147`, `src/expand.rs:402`
  - Code site: `crates/types/src/refusal.rs:45`, `xtask/src/lib.rs:36`
  - Replacement: `fmt::from_fn` closures inside the `#[error]` string
- [04]: Crate `nonempty-collections`
  - Member: `NonEmptyIterator::intersperse`
  - Crate source: `src/iter.rs:459`
  - Code site: `crates/types/src/refusal.rs:46`
  - Replacement: `split_first` with a `try_for_each` writing `\n` before each rest item
- [05]: Crate `nutype`
  - Member: `derive(JsonSchema)` under feature `schemars08`, which adds no dependency
  - Crate source: `nutype_macros/Cargo.toml:47`, `src/common/parse/derive_trait.rs:51`
  - Code site: `crates/types/src/document.rs:35`
  - Replacement: `#[schemars(with = "String")]` on a `Name` field
- [06]: Crate `nutype`
  - Member: `validate(len_char_min, len_char_max, regex)` under feature `regex`
  - Crate source: `README.md:97`, `:102`
  - Code site: `crates/types/src/identity.rs:15`
  - Replacement: The byte match of `named`, with a generated error enum in place of `Refusal`
- [07]: Crate `derive_more`
  - Member: `Into` under feature `into`
  - Crate source: `Cargo.toml` feature `into`
  - Code site: `crates/types/src/measure.rs:43`
  - Replacement: `impl From<Size> for ByteSize`
- [08]: Crate `derive_more`
  - Member: `#[from_str(error(..))]`, a custom error of `FromStr` (2.1.0)
  - Crate source: `CHANGELOG.md`, 2.1.0, PR 494
  - Code site: `crates/types/src/identity.rs:44` to `:46`
  - Replacement: `Kind::parse` errors folded into `Err(_)` of the identity match
- [09]: Crate `bytesize`
  - Member: `ByteSize::gib`
  - Crate source: `src/lib.rs:209`
  - Code site: `tests/src/local.rs:26`
  - Replacement: `ByteSize::b(8 * 1024 * 1024 * 1024)`
- [10]: Crate `schemars`
  - Member: `#[schemars(regex(pattern = ..))]`, `pattern`, `length`, `range`
  - Crate source: `schemars_derive/src/attr`
  - Code site: `crates/types/src/identity.rs:12`
  - Replacement: Nothing: the description states a name as `{"type":"string"}` alone
- [11]: Crate `schemars`
  - Member: `Schema::get`, `Schema::pointer`, `SchemaGenerator::definitions`
  - Crate source: `src/schema.rs:248`, `:310`, `src/generate.rs:405`
  - Code site: `crates/codegen/src/description.rs:116`
  - Replacement: A second decode of the description from a `serde_json::Value`
- [12]: Crate `sysexits`
  - Member: `From<io::Error> for ExitCode`, `TryFrom<ExitStatus>`
  - Crate source: `src/exit_code/convert.rs:46`, `:104`
  - Code site: In use
  - Replacement: Nothing

- [01]: Renders `"../kernel.ts"` from `js::Module::Path("kernel.ts")` once the config holds the module's own path, as the doc test at `src/lang/js.rs:205` to `:233` shows for `foo/baz.js`
- [05]: Was compiled on `nightly-2026-11-23` against `schemars` 1.2.3
  - Transparent derive gives `Name` its own `$defs/Name` entry with `{"type":"string"}` and its doc comment
  - `description.rs:41` reads every `$defs` entry as a builder shape
- `nutype` 0.8.0 refuses a `#[schemars(..)]` attribute inside `#[nutype]` (`src/common/parse/meta.rs:178`), and its own comment there says it "hand-writes JsonSchema" where the derive is transparent (`src/string/generate/traits/mod.rs:127`)
- `nutype` 0.8.0 appends `Expected valid <Type>` to every refusal it decodes (`src/common/generate/traits.rs:528`), `STANDARD.md` open question [09]
- `genco` 0.20.1 offers `block_comment` and `comment` for Java and C# alone (`src/lang/csharp/mod.rs:281`, `:312`), so a JSDoc block in TypeScript stays hand-built with `static_literal`
- `clap` returns exit code 2 for a usage error (`clap_builder-4.6.7/src/util/mod.rs:32`, `src/error/mod.rs:233`), where `sysexits::ExitCode::Usage` is 64, so `main` of `crates/cli/src/main.rs` and `execute` of `xtask/src/main.rs` map a parse error to it by hand
- `schemars` 1.2.3 integrates `jiff` 0.2 alone (`Cargo.toml:153`), and no `bytesize`, `nonempty-collections`, or `nutype` type, so `with = "String"` and `with = "Vec<String>"` with `length(min = 1)` stay at `measure.rs:15`, `:34`, `keep.rs:107`, `local.rs:47`, `:66`
- `nonempty-collections` 1.4.0 has optional `either`, `indexmap`, `itertools`, `rand`, and `serde` alone (`Cargo.toml:47` to `:67`), and no `schemars` feature
- `fs-err` 3.3.2 has a `debug` feature that adds path facts to an error, and the workspace enables none
- `serde_json` 1.0.154 has `preserve_order`, `raw_value`, `float_roundtrip`, `arbitrary_precision`, and `unbounded_depth`, and the workspace enables none
- `serde_derive` 1.0.229 gives every struct a `visit_seq` but an untagged struct variant and a struct with a `flatten` field, and no attribute turns it off
  - `serde_json` therefore reads a record from `[` as from `{` (`src/de/struct_.rs:70-96`, `serde_json src/de.rs:1820-1858`)
- Issue serde-rs/serde#1587 on that decode is open since 2019, and pull request #2639 adding an attribute is unmerged since 2023
- `serde_with` 3.25.0 has no adapter that reads a struct from a map alone
- `Object` of `types` refused every one of 213 lists put in place of the fixture documents' objects
  - Where `Object` refused, the worker's `Message` and `Outcome`, `planner::colima`'s status record, and `codegen`'s and `xtask`'s records decode one
- Plain derive with `Object` and `Word` removed accepts a list for a record and `{"<word>": null}` for a unit variant, refusing neither
- Validation by `jsonschema` or `boon` before decode loses each refusal's line and column, and `jsonschema` fails the bans on a second `getrandom`
- `garde`, `validator`, and `serde_valid` reduce each rule to text per field, and none types a subject or reads the whole document
- `miniserde`'s error holds no path, and `merde` reads external tags alone
- `musli` 0.2.1 refuses a list for a record and a null unit variant, and refuses `"ephemeral"` for a unit variant of a mixed enum
- `musli` 0.2.1 accepts an unknown field, names no field path, and holds no `rename_all` of lowercase words
- `facet` 0.50.0-rc.7 accepts `{"docker": null}` as the default, `{"login": {}}` for a unit variant, and a repeated key's last value
- `facet` 0.50.0-rc.7 compiles no `default_field_values` field, and its JSON Schema holds no extension key, `$defs`, or `minItems`
- `#[serde(untagged)]` buffers into `Content` and loses the exact field path, so a union of forms keeps a hand-written `Tagged` decoder

## [03]-[CONCERNS_WITHOUT_A_ROW]

Concerns the code or the specs hold that no ledger row names, with the crate that owns each:
- [01]: Crate `serde_with` 3.25.0
  - Concern: Duplicate keys of a map
  - Member: `MapPreventDuplicates`, `SetPreventDuplicates`, `MapFirstKeyWins`
  - Crate source: `src/lib.rs:2726`, `:2783`, `src/schemars_1.rs:917`
  - Code site: `crates/types/src/local.rs:51`, `:74`
- [02]: Crate `serde_with` 3.25.0
  - Concern: A type read from its text
  - Member: `DeserializeFromStr`, `SerializeDisplay`, `DisplayFromStr`
  - Crate source: `serde_with_macros/src/lib.rs:1070`, `:1190`
  - Code site: `try_from = "String"` at `identity.rs:33`, `keep.rs:115`, `document.rs:17`
- [03]: Crate `parse-display` 0.11.0
  - Concern: Display and parse from one format
  - Member: `Display` and `FromStr` derives from `#[display("{a}:{b}")]`
  - Crate source: `parse-display-derive/src/parser_builder.rs:292`
  - Code site: `crates/types/src/identity.rs:35`, `:40`
- [04]: Crate `strum` 0.28.0
  - Concern: Words of an enum as data
  - Member: `VariantArray`, `VariantNames`, `EnumString`, `EnumIter`, `IntoStaticStr`, `EnumCount`
  - Crate source: `strum_macros/src/lib.rs:240`, `:287`, `:505`
  - Code site: No site: `derive_more` prints and reads words
- [05]: Crate `enum-map` 3.1.0
  - Concern: A table keyed by an enum
  - Member: `EnumMap<K, V>`, `#[derive(Enum)]`, `enum_map!`
  - Crate source: `src/lib.rs`
  - Code site: No site: `STANDARD.md:39` per-member data
- [06]: Crate `bounded-integer` 0.6.2
  - Concern: Integers in a stated range
  - Member: `BoundedU16<MIN, MAX>`, features `serde1`, `schemars1`
  - Crate source: `src/types.rs:355`, `src/unsafe_api.rs:1399`
  - Code site: `NonZero<u16>` at `local.rs:30`, `:118`, `keep.rs:97`
- [07]: Crate `indexmap` 2.14.2
  - Concern: Order of a map as written
  - Member: `IndexMap`, `IndexSet`, feature `serde`
  - Crate source: `Cargo.toml` features
  - Code site: `BTreeMap` at `local.rs:51`, `:74`, sorted by key
- [08]: Crate `itertools` 0.15.0
  - Concern: Iterator adapters beyond `core`
  - Member: `duplicates`, `format`, `join`, `all_unique`
  - Crate source: `src/lib.rs:1577`, `:2803`, `:2768`, `:2582`
  - Code site: Fold into counts at `local.rs:134`
- [09]: Crate `eserde` 0.1.7
  - Concern: Joining every decode failure
  - Member: `eserde::json::from_slice` with `DeserializationErrors`
  - Crate source: `src/json.rs:143`, `src/errors.rs:7`
  - Code site: `serde_path_to_error`, first failure alone, `document.rs:49`
- [10]: Crate `heck` 0.5.0, `convert_case` 0.12.0
  - Concern: Names in another case
  - Member: `ToShoutySnakeCase`; `Casing::to_case(Case::Constant)`
  - Crate source: `heck` README, `convert_case` 0.12.0
  - Code site: No site: `SHAPE.md:407`
- [11]: Crate `http` 1.5.0
  - Concern: A URL path
  - Member: `uri::PathAndQuery: FromStr`
  - Crate source: `src/uri/path.rs:263`, `:510`
  - Code site: `HttpPath` rule at `keep.rs:145`
- [12]: Crate `nix` 0.32.0
  - Concern: A signal by name
  - Member: `Signal: FromStr`, `Signal::as_str`
  - Crate source: `src/sys/signal.rs:122`, `:209`
  - Code site: `Signal` enum at `keep.rs:164`
- [13]: Crate `camino` 1.2.6
  - Concern: UTF-8 paths
  - Member: `Utf8Path`, `Utf8PathBuf`
  - Crate source: Already compiled for `cargo_metadata`
  - Code site: `path.display()` at `xtask/src/lib.rs:32`, `:34`, `tests/src/metrics.rs:64`
- [14]: Crate `tempfile` 3.27.0
  - Concern: Temporary folders of a test
  - Member: `TempDir::new_in`, `Builder::tempdir_in`
  - Crate source: Already compiled in the lockfile
  - Code site: `remove_dir_all` then `create_dir_all` at `xtask/tests/check.rs:17`, `crates/zirbana/tests/emit.rs:16`
- [15]: Crate `xxhash-rust` 0.8.21, `sha2` 0.11.1, `blake3` 1.8.7
  - Concern: A stable hash of bytes
  - Member: `xxh3::Xxh3Default`; `Sha256`; `blake3::hash`
  - Crate source: `clippy.toml:292` names `xxhash_rust`
  - Code site: No site: `DESIGN.md:505` config hash
- [16]: Crate `process-wrap` 11.0.0
  - Concern: Process groups killed on drop
  - Member: `std::ProcessGroup`, `tokio::ProcessGroup`, `KillOnDrop`
  - Crate source: `clippy.toml:260`, `:261`
  - Code site: No site
- [17]: Crate `dunce` 1.0.5
  - Concern: Paths without a verbatim prefix
  - Member: `simplified`
  - Crate source: `clippy.toml:155` to `:157`
  - Code site: No site
- [18]: Crate `serde-saphyr` 3.0.0-rc.1, stable 2.2.0
  - Concern: YAML
  - Member: `with_deserializer_from_str`
  - Crate source: `clippy.toml:221` to `:226`
  - Code site: No site: the workflow file of `DESIGN.md:1234`
- [19]: Crate `tracing` 0.1.44, `tracing-subscriber` 0.3.23, `tracing-appender` 0.2.5, `opentelemetry` 0.33.1
  - Concern: Logs and traces
  - Member: `Instrument`, `RollingFileAppender::builder`
  - Crate source: `clippy.toml:254` to `:259`
  - Code site: No site: daemon logs `tend` rotates, `DESIGN.md:678`
- [20]: Crate `uuid` 1.29.3
  - Concern: UUIDs
  - Member: `Uuid::new_v7` with a `Timestamp` from `jiff`
  - Crate source: `clippy.toml:61` to `:64`
  - Code site: No site
- [21]: Crate `mti` 1.1.2, `type-safe-id` 0.3.4, `typeid` 1.0.3
  - Concern: Ids branded by kind as text
  - Member: TypeID strings, `<prefix>_<uuidv7 base32>`
  - Crate source: crates.io
  - Code site: `Id<const KIND: Kind>` at `identity.rs:36`

- [01]: `serde` keeps the last value of a repeated key in a map (`serde_core-1.0.229/src/de/impls.rs:1543`), so `{"env":{"A":"1","A":"2"}}` decodes without a refusal
- [01], [02]: `serde_with` 3.25.0 has `jiff_1` and `schemars_1` features (`Cargo.toml:151`, `src/schemars_1.rs`), and its `std` feature turns on `jiff`'s `tz-system` and 3 `tzdb-*` features once `jiff_1` is on (`Cargo.toml:184` to `:193`)
- [01]: `serde_with` with default features off depends on `serde_core` alone, and its `macros` feature adds `serde_with_macros` over `darling` 0.24 and `syn` 3
- [03]: Any format with fields compiles to a `regex::Regex` held in a `LazyLock` (`parse-display-derive/src/regex_utils.rs:101`)
  - Feature `std` pulls `regex` and `regex-syntax`, and its error is `parse_display::ParseError` with no subject
  - Any format naming a const parameter (`{KIND}:{name}`) fails to compile with "unknown field 'KIND'" on `nightly-2026-11-23`
- [06]: `bounded-integer`'s `schemars1` feature writes `minimum` and `maximum` (`src/types.rs:355` to `:374`)
- [08]: `itertools::duplicates` needs `Hash` (`src/lib.rs:1577`), and `Id` and `Name` derive `Ord` and no `Hash`
- [08]: `clippy.toml:279` to `:285` refuses five `itertools` members in favor of `core`, `intersperse` among them
- [09]: `eserde` 0.1.7 supports no `#[serde(untagged)]` and no `#[serde(try_from)]` (`src/lib.rs:448`, `:451`), and `types` uses both
- [10]: `heck` 0.5.0 compiles today for `clap_derive`, and `convert_case` 0.10 and 0.11 compile for macro crates, so either adds no new crate to the graph
- [11]: `http` 1.5.0 refuses bytes outside the URI path set with `InvalidUriChar` (`src/uri/path.rs:510`, `:527`)
- [12]: `nix` 0.32.0 reads `SIGTERM` with its prefix (`src/sys/signal.rs:140`), has no `serde` feature, and a document writes `TERM`
- Rows [13] to [20]: `clippy.toml` names each as the replacement of a refused call, and section 03 of `STANDARD.md` names none of them
- [21]: TypeID crates brand a UUID with a text prefix, where a document identity is a writer's name (`identity.rs:31`)

## [04]-[VALUES_AS_TEXT]

What the text crates in use accept, read from source:

| [INDEX] | [CRATE]          | [ACCEPTS]                                                                                                        |
| :-----: | :--------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | `bytesize` 2.7.0 | Bare count of bytes, or a number and a unit, with the unit matched case-insensitively                            |
|  [02]   | `bytesize` 2.7.0 | `8g` as 8 GB (SI), and `8gib` as 8 GiB                                                                           |
|  [03]   | `bytesize` 2.7.0 | Overflowing whole number with a unit saturates to `u64::MAX` with no error                                       |
|  [04]   | `bytesize` 2.7.0 | Fraction (`1.5 GB`) through `f64`, truncated by `as u64`                                                         |
|  [05]   | `bytesize` 2.7.0 | Its `Deserialize` reads an integer or a string through `deserialize_any`                                         |
|  [06]   | `jiff` 1.0.2     | `Span` serde helpers in `fmt::serde::span::friendly::compact`, and `unsigned_duration` for `std::time::Duration` |

Source of each crate:

| [INDEX] | [CRATE]          | [SOURCE]                           |
| :-----: | :--------------- | :--------------------------------- |
|  [01]   | `bytesize` 2.7.0 | `src/parse.rs:6`, `:214` to `:227` |
|  [02]   | `bytesize` 2.7.0 | `src/parse.rs:214` to `:227`       |
|  [03]   | `bytesize` 2.7.0 | `src/parse.rs:23`                  |
|  [04]   | `bytesize` 2.7.0 | `src/parse.rs:24`, `:26`           |
|  [05]   | `bytesize` 2.7.0 | `src/serde.rs:22` to `:50`         |
|  [06]   | `jiff` 1.0.2     | `src/fmt/serde.rs:381`, `:1589`    |

- [06]: `unsigned_duration` refuses `2d` as a calendar unit and accepts `PT0s`, where the worker's durations take days and refuse zero

## [05]-[CANONICAL_JSON]

RFC 8785 canonicalizers on crates.io, searched by `canonical json`, `jcs`, and `rfc 8785`:

| [INDEX] | [CRATE]                    | [NEWEST] | [PUBLISHED] | [KEY_ORDER]                             |
| :-----: | :------------------------- | :------- | :---------- | :-------------------------------------- |
|  [01]   | `serde_json_canonicalizer` | 0.4.1    | 2026-10-13  | UTF-16 code units (`src/jcs.rs:27`)     |
|  [02]   | `serde_jcs`                | 0.4.0    | 2026-11-22  | UTF-16, by `ryu-js` number form         |
|  [03]   | `json-canon`               | 0.1.3    | 2023-05-13  | UTF-16 (`src/object.rs:39`)             |
|  [04]   | `canonical_json`           | 0.7.0    | 2026-04-28  | UTF-8 `String` order (`src/ser.rs:212`) |
|  [05]   | `olpc-cjson`               | 0.1.4    | 2024-10-10  | OLPC canonical form, by its description |

Integers above 2^53 and duplicate keys of each crate:

| [INDEX] | [CRATE]                    | [INTEGERS_ABOVE_2_53]                                       | [DUPLICATE_KEYS]         |
| :-----: | :------------------------- | :---------------------------------------------------------- | :----------------------- |
|  [01]   | `serde_json_canonicalizer` | Cast to `f64` silently (`src/jcs.rs:110` to `:200`)         | Error (`src/jcs.rs:446`) |
|  [02]   | `serde_jcs`                | Data error where `f64` changes the value (`src/lib.rs:263`) | Data error (0.4.0)       |
|  [03]   | `json-canon`               | Through `ryu-js` (`src/ser.rs:510`)                         | No check in `src`        |
|  [04]   | `canonical_json`           | `1e+21` for 10^21 (`src/ser.rs:242`)                        | Not RFC 8785             |
|  [05]   | `olpc-cjson`               | Unverified                                                  | Not RFC 8785             |

- `serde_json_canonicalizer` 0.4.1 offers `to_vec`, `to_string`, `to_writer`, and `pipe` (`src/util.rs:17`, `:31`, `:47`, `:74`), depends on `ryu-js`, `serde`, and `serde_json`, and includes the RFC's own vectors under `tests/`
- `serde_jcs` 0.4.0 offers `to_string`, `to_vec`, and `to_writer` (`src/lib.rs:63`, `:86`, `:108`), depends on `ryu-js`, `serde`, `serde-transcode`, and `serde_json`, and released 0.2.0, 0.3.0, and 0.4.0 between 2026-03-25 and 2026-11-22
- `serde_jcs` 0.4.0 changelog: duplicate object keys, non-finite floats, and integers that serialize differently as `f64` return a data error
  - Integer map keys beyond the safe range print as decimal strings (`CHANGELOG.md:12` to `:27`)
- `serde_jcs` packages no `tests/`, and its repository at tag `v0.4.0` runs the RFC 8785 appendix vectors and the cyberphone vectors (`tests/rfc.rs:29` to `:40`)
  - Every GitHub check run of that commit is a success

## [06]-[SCHEMA_AND_SOURCE_TEXT]

What derives a description of the Rust types, and what writes source text of another language, beside `schemars` and `genco`:

| [INDEX] | [CRATE]                              | [NEWEST]                   | [SECOND_VERSION]                         |
| :-----: | :----------------------------------- | :------------------------- | :--------------------------------------- |
|  [01]   | `schemars`                           | 1.2.3                      | None                                     |
|  [02]   | `specta`                             | 2.0.0-rc.28, stable 1.0.5  | `jiff` ^0.2 through its optional feature |
|  [03]   | `serde-reflection`, `serde-generate` | 0.7.0, 0.35.0              | `thiserror` ^1, `heck` ^0.3              |
|  [04]   | `typeshare`                          | 1.0.5                      | None                                     |
|  [05]   | `ts-rs`                              | 12.0.1                     | `jiff` ^0.2 through its feature          |
|  [06]   | `facet`                              | 0.50.0-rc.7, stable 0.46.5 | None read                                |
|  [07]   | `typify`                             | 0.10.1                     | `schemars` 0.8                           |
|  [08]   | `oxc_codegen`, `swc_ecma_codegen`    | 0.160.0, 34.0.1            | None read                                |
|  [09]   | `askama`, `minijinja`                | 0.16.1, 3.1.0              | None                                     |

Writes of each crate:
- [01]: `schemars` — JSON Schema 2020-12 by default, `extend`, `transform`, `inline` attributes
- [02]: `specta` — `DataType` model read by `specta-typescript`, `-csharp`, `-jsonschema`, `-go`, `-kotlin`, `-rust`, each 0.0.x
- [03]: `serde-reflection`, `serde-generate` — Types traced from `serde`, then C++, C#, Dart, Go, Java, Kotlin, Lean 4, OCaml, Python, Rust, Swift, TypeScript
- [04]: `typeshare` — Type definitions through the `typeshare-cli` 1.13.4 program
- [05]: `ts-rs` — TypeScript declarations alone
- [06]: `facet` — Reflected `Shape` of each type, read by `facet-*` crates
- [07]: `typify` — Rust from JSON Schema, the reverse direction, over schemars 0.8
- [08]: `oxc_codegen`, `swc_ecma_codegen` — JavaScript and TypeScript printed from an AST, 13 and 16 direct dependencies
- [09]: `askama`, `minijinja` — Text from templates, with no notion of imports or quoting per language

- `SchemaSettings` holds `definitions_path`, `meta_schema`, `transforms`, `inline_subschemas`, `contract`, and `untagged_enum_variant_titles` (`schemars-1.2.3/src/generate.rs:30` to `:66`)
- `schemars` includes transforms `RecursiveTransform`, `ReplaceBoolSchemas`, `RemoveRefSiblings`, `SetSingleExample`, `ReplaceConstValue`, `ReplacePrefixItems`, `AddNullable`, `ReplaceUnevaluatedProperties`, and `RestrictFormats` (`src/transform.rs:262` to `:601`)
- None of rows [02] to [06] writes builder functions from a per-type annotation, by each crate's description on crates.io
- `BRIEF.md:249` refuses a general client generator
- `cargo xtask check` on the working tree of this reading fails with `$defs.Attempts: missing field properties`, since `description.rs:41` reads every `$defs` entry as a builder shape
- `specta` exports no const generic, so no `Id<{ Kind::… }>`, and `#[specta]` takes no free key
- `ts-rs` and `tsify` return text with no model, and `typeshare`'s decorators are closed to Swift and Kotlin
- `typeshare-core` 1.13.4 reads Rust's syntax tree, writes types with no builders, and pulls `convert_case` 0.8 and `itertools` 0.14
- `oxc_codegen` and `swc_ecma_codegen` copy comments from source text by span, so a built tree needs each comment's position planted
- `oxc_syntax` 0.160.0 pulls seven `oxc_*` crates and `phf`, and its keywords omit strict mode's `arguments` and `eval`
- `ruff_python_codegen` and `ruff_python_ast` 0.0.23 are internal crates with no stable API, the tree holds no comment, and neither holds a `kwlist`

## [07]-[TESTS]

Read at each crate's newest release.

### [07.1]-[CRATES]

License column is read against `deny.toml:45`. "Required deps" counts normal, non-optional dependencies with default features off. "Second version" compares each requirement with `Cargo.lock` as it stands (119 packages).

- [01]: Crate `rstest`
  - Version: 0.29.0
  - Date: 2026-11-22
  - License: MIT OR Apache-2.0, allowed
  - Default features: `async-timeout`, `crate-name`
  - Required deps: 1 (`rstest_macros`, itself 8: cfg-if, glob, proc-macro2, quote, regex, relative-path ^1.9.3, syn ^3, unicode-ident)
  - Second version: In lock. `relative-path` 1.9.3 (rstest_macros) sits beside 2.0.3 (genco) today
- [02]: Crate `proptest`
  - Version: 1.12.0
  - Date: 2026-10-10
  - License: MIT OR Apache-2.0, allowed
  - Default features: `std`, `fork`, `timeout`, `bit-set`
  - Required deps: 7 (bitflags, chacha20, core_detect, num-traits, rand ^0.10, rand_xorshift, unarray)
  - Second version: In lock. `fork` adds rusty-fork 0.3.1 (fnv, quick-error, tempfile), `bit-set` adds bit-set 0.11, none duplicated
- [03]: Crate `proptest-derive`
  - Version: 0.9.0
  - Date: 2026-10-10
  - License: MIT OR Apache-2.0, allowed
  - Default features: None
  - Required deps: 3 (proc-macro2, quote, syn ^3)
  - Second version: None
- [04]: Crate `proptest-macro` (`attr-macro`)
  - Version: 0.6.0
  - Date: 2026-10-10
  - License: MIT OR Apache-2.0, allowed
  - Default features: n/a
  - Required deps: 4 (convert_case ^0.11, proc-macro2, quote, syn ^3)
  - Second version: None (`convert_case` 0.11.0 in lock)
- [05]: Crate `insta`
  - Version: 1.49.0
  - Date: 2026-10-03
  - License: Apache-2.0, allowed
  - Default features: `colors`
  - Required deps: 3 (once_cell, similar ^2.1 `inline`, tempfile)
  - Second version: In lock. `glob` adds walkdir and globset (both in lock), `filters` regex (in lock) and strip-ansi-escapes, `redactions` pest and pest_derive, `colors` console 0.16
- [06]: Crate `snapbox`
  - Version: 1.2.2
  - Date: 2026-05-26
  - License: MIT OR Apache-2.0, allowed
  - Default features: `color-auto`, `diff`
  - Required deps: 3 (anstyle, normalize-line-endings, snapbox-macros)
  - Second version: `diff` (default) requires `similar ^3.0.0` beside `similar` 2.7.0 of insta; with `diff` off none
- [07]: Crate `assert_cmd`
  - Version: 2.2.2
  - Date: 2026-05-11
  - License: MIT OR Apache-2.0, allowed
  - Default features: None
  - Required deps: 7 (anstyle, bstr, libc, predicates `diff`, predicates-core, predicates-tree, wait-timeout)
  - Second version: None (bstr 1.14.0, libc 0.2.191, anstyle 1.0.14 in lock)
- [08]: Crate `trycmd`
  - Version: 1.2.1
  - Date: 2026-07-21
  - License: MIT OR Apache-2.0, allowed
  - Default features: `color-auto`, `filesystem`, `diff`
  - Required deps: 8 (glob, humantime, humantime-serde, rayon, serde, shlex, snapbox `cmd`, toml_edit ^0.25.7)
  - Second version: `diff` (default) brings `similar` 3 through snapbox beside 2.7.0
- [09]: Crate `assert_fs`
  - Version: 1.1.4
  - Date: 2026-05-26
  - License: MIT OR Apache-2.0, allowed
  - Default features: None
  - Required deps: 6 (anstyle, globwalk ^0.9, predicates, predicates-core, predicates-tree, tempfile ^3.27)
  - Second version: None (globwalk 0.9.1 needs ignore, walkdir, bitflags 2, all in lock)
- [10]: Crate `predicates`
  - Version: 3.1.4
  - Date: 2026-02-11
  - License: MIT OR Apache-2.0, allowed
  - Default features: `diff`, `regex`, `float-cmp`, `normalize-line-endings`, `color`
  - Required deps: 2 (anstyle, predicates-core)
  - Second version: None
- [11]: Crate `pretty_assertions`
  - Version: 1.4.1
  - Date: 2024-09-15
  - License: MIT OR Apache-2.0, allowed
  - Default features: `std`
  - Required deps: 2 (diff, yansi)
  - Second version: None
- [12]: Crate `similar-asserts`
  - Version: 2.0.0
  - Date: 2026-04-01
  - License: Apache-2.0, allowed
  - Default features: `unicode`
  - Required deps: 2 (console ^0.16, similar ^3.0.0)
  - Second version: `similar` 3 beside 2.7.0, required
- [13]: Crate `test-case`
  - Version: 3.4.1
  - Date: 2026-11-01
  - License: MIT, allowed
  - Default features: None
  - Required deps: 1 (test-case-macros: proc-macro2, quote, syn ^3, test-case-core)
  - Second version: None
- [14]: Crate `libtest-mimic`
  - Version: 0.8.2
  - Date: 2026-03-16
  - License: `MIT/Apache-2.0` (slash form)
  - Default features: None
  - Required deps: 4 (anstream, anstyle, clap ^4.0.8 with default features and `derive`, escape8259)
  - Second version: None; enables clap's default features in the graph
- [15]: Crate `datatest-stable`
  - Version: 0.3.3
  - Date: 2025-09-29
  - License: MIT OR Apache-2.0, allowed
  - Default features: None
  - Required deps: 4 (camino, fancy-regex ^0.14.0, libtest-mimic ^0.8.1, walkdir)
  - Second version: None; `fancy-regex ^0.14` while its newest is 0.20.2
- [16]: Crate `cargo-nextest`
  - Version: 0.9.152
  - Date: 2026-11-13
  - License: MIT OR Apache-2.0
  - Default features: Tool, not a dependency; installed 0.9.152
  - Required deps: `nextest-runner` 0.130.0 has 77 required deps
  - Second version: n/a
- [17]: Crate `cargo-insta`
  - Version: 1.49.0
  - Date: 2026-10-03
  - License: Apache-2.0
  - Default features: Tool; installed 1.49.0
  - Required deps: n/a
  - Second version: n/a

- Bans: `deny.toml:11` sets `multiple-versions = "deny"` without `multiple-versions-include-dev`, whose default is `false` in cargo-deny 0.21.0 and 0.22.0 (`src/bans/cfg.rs:562`, read key at `:587-588`)
  - Any second version reached only through dev-dependencies passes
  - `cargo deny check bans` printed `bans ok` with `relative-path` 1.9.3 and 2.0.3 both in `Cargo.lock`, 1.9.3 coming through `rstest` dev-dependencies
- Installed cargo-deny is 0.21.0, and its newest release is 0.22.0 of 2026-11-19
- Every test crate above enters as a dev-dependency when added, so a `similar` 2 beside 3 passes the gate

### [07.2]-[MEMBERS]

`rstest` 0.29.0 (`rstest_macros-0.29.0/src`, docs in `rstest-0.29.0/src/lib.rs:600-620`):
- In use: `#[rstest]`, `#[case::name(..)]`
- `#[values(..)]` (`parse/mod.rs:431`): one test per value, crossed with other lists
- `#[files("glob")]` with `#[exclude("regex")]`, `#[include_dot_files]`, `#[dirs]`, `#[base_dir = ".."]`, `#[ignore_missing_env_vars]`, `#[mode = path | str | bytes]` (`parse/rstest/files.rs:335-400`, `:626-634`):
  - One test per matched file, resolved at compile time from `CARGO_MANIFEST_DIR` (`files.rs:510`)
  - `..` is allowed and test names spell it `_UP` (`lib.rs:1072-1078`)
  - `#[dirs]` adds matched directories (`lib.rs:1093-1095`)
  - `mode = str` passes `include_str!` of each file (`files.rs:629`)
  - Each new file is seen only after a `build.rs` states `cargo::rerun-if-changed` (`lib.rs:1097-1107`)
  - No match is a compile error "No file found" (`files.rs:640`)
- `#[fixture]`, `#[once]` (`parse/mod.rs:260`, value never dropped, `lib.rs:442`), `#[future]`, `#[awt]` (`parse/future.rs:14`, `:21`), `#[timeout(..)]` (`render/mod.rs:348`; synchronous form needs no feature, `rstest-0.29.0/src/timeout.rs:10`; async form needs `async-timeout`), `#[context]` (`parse/context.rs:8`), `#[by_ref]` (`parse/by_ref.rs:8`), `#[test_attr(..)]` (`parse/rstest/test_attr.rs:10`)

`proptest` 1.12.0:
- Strategies, `prop_oneof!` (`sugar.rs:328`), `prop_compose!` (`:624`), `prop_assume!` (`:261`), string strategies from a regex (`string_regex`), which `std` enables through `regex-syntax`
- `ProptestConfig` (`test_runner/config.rs`): `cases` (`:231`), `failure_persistence` (`:275`; default `FileFailurePersistence::SourceParallel("proptest-regressions")`, `:263`), `fork` (`:314`, needs feature `fork`), `timeout` (`:336`, needs `timeout`), `max_shrink_iters` (`:368`), `max_shrink_time` (`:352`), `rng_algorithm`, `rng_seed` (`:429-433`), each read from `PROPTEST_*` variables (`PROPTEST_CASES`, `PROPTEST_FORK`, `PROPTEST_TIMEOUT`, `PROPTEST_RNG_SEED`, `PROPTEST_DISABLE_FAILURE_PERSISTENCE`, and others)
- `attr-macro` feature re-exports `proptest_macro::property_test` (`lib.rs:90-91`)
- `proptest-derive` 0.9.0: `#[derive(Arbitrary)]` with `#[proptest(..)]` attributes (`lib.rs:52`)
- In use: `proptest!`, `prop_assert!`, `prop_assert_eq!`, `prop_oneof!`, `prop::sample::select`, `prop_filter_map` (`crates/worker/tests/decisions.rs`); no `ProptestConfig`, so each property runs the default case count and writes failures under `proptest-regressions/`

`insta` 1.49.0:
- Features (`Cargo.toml`): `json` (in use), `yaml`, `ron`, `toml`, `csv`, `redactions`, `filters`, `glob`, `colors` (default)
- Macros (`src/macros.rs`):
  - `assert_json_snapshot!` (in use), `assert_compact_json_snapshot!` (`:237`), `assert_snapshot!` (`:463`), `assert_debug_snapshot!`, `assert_compact_debug_snapshot!`
  - `assert_binary_snapshot!`, `with_settings!` (in use, `:499`)
  - `glob!` (`:561`, feature `glob`: runs a closure per matched file inside one test, base path relative to the calling file)
  - `allow_duplicates!` (`:608`)
- `Settings` (`src/settings.rs`): `set_snapshot_path` (`:592`), `set_prepend_module_to_snapshot` (`:275`), `set_description` (`:356`), `set_info` (`:386`, needs a serde format feature), `set_snapshot_suffix` (`:309`), `set_input_file` (`:333`), `set_omit_expression` (`:417`), `set_sort_maps` (`:259`), `add_redaction` (`:445`, feature `redactions`), `add_filter` (`:527`, feature `filters`), `bind_to_scope` (`:682`)
- Variables (`src/env.rs`): `INSTA_UPDATE` = `auto`, `always`/`1`, `new`, `unseen`, `no`, `force` (`:262-267`); `INSTA_FORCE_PASS`, `INSTA_GLOB_FILTER`, `INSTA_GLOB_FAIL_FAST`, `INSTA_TEST_RUNNER` (nextest is a runner choice, `:44-51`), `INSTA_WORKSPACE_ROOT`
- `cargo insta test --unreferenced=auto|reject|delete|warn|ignore` (`cargo-insta/src/cli.rs:223-225`, enum `env.rs:80-86`) handles `.snap` files no test reads

`snapbox` 1.2.2:
- `assert_data_eq!` (`macros.rs:40`), `file!` (`data/mod.rs:325`), `str!` (`:359`), `Data::json` (`:427`, feature `json`), `Data::read_from(path, Some(DataFormat::Json))` (`:449`), `Data::is` (`:576`), `Data::unordered` (`:464`)
- Redactions: `Redactions::insert("[NAME]", value)` (`filter/redactions.rs:65`) applied by `Assert::redact_with` (`assert/mod.rs:405`); `[..]` and `...` wildcards
- `cmd` feature: `snapbox::cmd::Command` with `new`, `from_std` (`cmd.rs:45`), `cargo_bin` (`:30`), `env`, `current_dir`, `stdin`, `timeout` (`:280`), `stderr_to_stdout` (`:287`), `assert()` returning `OutputAssert` with `success`, `failure`, `code`, `stdout_eq`, `stderr_eq` (`:502-705`); `cargo_bin!` expands to `Path::new(env!("CARGO_BIN_EXE_<name>"))` (`macros.rs:154-158`)

`assert_cmd` 2.2.2:
- `Command::cargo_bin` (`cmd.rs:70`), `cargo_bin!` (`macros.rs:56-62`, same `env!` expansion), `cargo_bin_cmd!` (`macros.rs:85-92`), `pkg_name!` (`macros.rs:21`)
- `Assert` (`assert.rs`): `success` (`:161`), `failure` (`:194`), `interrupted` (`:212`), `code` (`:277`), `stdout` (`:379`), `stderr` (`:479`), each taking a value or a `predicates` predicate; `Command::timeout` (`cmd.rs:108`), `write_stdin` (`:88`)

`trycmd` 1.2.1:
- `TestCases::new().case(glob)` (`cases.rs:13`, `:22`), `pass`, `fail`, `skip`, `default_bin_path`, `default_bin_name`, `register_bin`, `insert_var`, `env`, `timeout` (`:28-135`), run when dropped or by `run` (`:175`): every case runs inside the one `#[test]` that builds `TestCases`
- Case files `.toml` and `.trycmd`/`.md` (command and expected output together)

`assert_fs` 1.1.4:
- `TempDir::new` (`fixture/dir.rs:87`, calls `tempfile::TempDir::new`, which `clippy.toml:89` refuses when called directly), `TempDir::new_in` (`:113`), `with_prefix_in` (`:168`), `into_persistent_if` (`:194`), `ChildPath::write_str`, and `predicates` assertions over paths

`datatest-stable` 0.3.3:
- `datatest_stable::harness! { { test = f, root = "..", pattern = r".." }, .. }` (`macros.rs:9-21`) generates `main` for a `harness = false` test target; each matched file is one test, discovered at run time
- "works with cargo nextest ... each test case is represented as a separate test" (`lib.rs:18-20`)

`test-case` 3.4.1 (`#[test_case(..)]`), `libtest-mimic` 0.8.2 (custom harness speaking libtest's `--list`, `--format terse|json`, `args.rs:67-123`), `pretty_assertions` 1.4.1 and `similar-asserts` 2.0.0 (`assert_eq!` printing a line diff) are the remaining rows.

### [07.3]-[NEXTEST]

Read from `nextest-runner/default-config.toml` and `nextest-runner/src/config/` at tag `cargo-nextest-0.9.152`. The repository sets 3 keys of `[profile.default]` (`.config/nextest.toml:2-4`).

- [01]: Key `nextest-version = { required, recommended }`
  - Default: unset
  - Source: `core/nextest_version.rs:319-328`
  - What it does: Refuses or warns on an older nextest
- [02]: Key `experimental = ["setup-scripts", "wrapper-scripts", "benchmarks"]`
  - Default: `[]`
  - Source: `core/nextest_version.rs:428-473`
  - What it does: Turns on scripts and `cargo nextest bench`
- [03]: Key `[test-groups.<name>] max-threads`
  - Default: none
  - Source: `elements/test_group.rs:157-160`
  - What it does: Caps how many tests of a group run at once
- [04]: Key `[scripts.setup.<id>]` `command`, `slow-timeout`, `leak-timeout`, `capture-stdout`, `capture-stderr`, `junit`
  - Default: none
  - Source: `scripts/imp.rs:680-705`
  - What it does: A command run before matching tests, which can export variables to them
- [05]: Key `[scripts.wrapper.<id>]` `command`, `target-runner`
  - Default: none
  - Source: `scripts/imp.rs:815-821`
  - What it does: Wraps each test process
- [06]: Key `[[profile.<p>.scripts]]` `filter`, `setup`, `list-wrapper`, `run-wrapper`
  - Default: none
  - Source: `scripts/imp.rs:637-657`
  - What it does: Binds scripts to tests by filterset
- [07]: Key `[[profile.<p>.overrides]]` `filter`, `platform`, `priority`, `default-filter`, `threads-required`, `run-extra-args`, `retries`, `flaky-result`, `slow-timeout`, `leak-timeout`, `test-group`, `success-output`, `failure-output`, `junit`, `bench`
  - Default: none
  - Source: `overrides/imp.rs:1040-1097`
  - What it does: Per-test settings chosen by a filterset
- [08]: Key Filterset functions
  - Default: n/a
  - Source: `nextest-filtering/src/parsing.rs`
  - What it does: `all`, `none`, `package`, `deps`, `rdeps`, `kind`, `binary`, `binary_id`, `platform`, `test`, `group`, `default`
- [09]: Key `default-filter`
  - Default: `"all()"`
  - Source: `default-config.toml:13`
  - What it does: Tests run when no filter is given
- [10]: Key `retries`
  - Default: `0`, or `{ backoff, count, delay, jitter, max-delay }`
  - Source: `default-config.toml:18`, `elements/retry_policy.rs:10-35`
  - What it does: Reruns a failed test and marks a later pass flaky
- [11]: Key `flaky-result`
  - Default: `"pass"`
  - Source: `default-config.toml:21`
  - What it does: Whether a flaky test fails the run
- [12]: Key `test-threads`, `threads-required`
  - Default: `"num-cpus"`, `1`
  - Source: `default-config.toml:25`, `:30`
  - What it does: Pool size, and slots one test takes
- [13]: Key `status-level`, `final-status-level`
  - Default: `"pass"`, `"flaky"`
  - Source: `default-config.toml:39`, `:45`
  - What it does: What is printed during and after a run
- [14]: Key `failure-output`, `success-output`
  - Default: `"immediate"`, `"never"`
  - Source: `default-config.toml:50`, `:53`
  - What it does: When captured output is printed
- [15]: Key `fail-fast`
  - Default: `true`, or `{ max-fail = n \| "all", terminate = "wait" \| "immediate" }`
  - Source: `default-config.toml:58`, `elements/max_fail.rs:11-31`, `:208-212`
  - What it does: Repository sets `false`
- [16]: Key `slow-timeout`
  - Default: `{ period = "60s", on-timeout = "fail" }`, with `terminate-after`, `grace-period` (10 s default)
  - Source: `default-config.toml:63`, `elements/slow_timeout.rs:12-30`, `:136-143`
  - What it does: Repository sets `period = "60s", terminate-after = 3`; `on-timeout = "pass"` exists for fuzz-like tests
- [17]: Key `leak-timeout`
  - Default: `"200ms"`, result `pass`
  - Source: `default-config.toml:90`, `elements/leak_timeout.rs:12-19`, `:61-67`
  - What it does: Repository sets `result = "fail"`
- [18]: Key `global-timeout`
  - Default: `"30y"`
  - Source: `default-config.toml:96`
  - What it does: Stops the whole run
- [19]: Key `archive.include`
  - Default: `[]`
  - Source: `default-config.toml:101`
  - What it does: Extra files in `cargo nextest archive`, such as `tests/fixtures`
- [20]: Key `[profile.<p>.junit]` `path`, `report-name`, `store-success-output`, `store-failure-output`, `report-skipped`, `flaky-fail-status`
  - Default: path unset
  - Source: `default-config.toml:103-142`
  - What it does: JUnit XML report
- [21]: Key `[profile.<p>] inherits`
  - Default: `default`
  - Source: `elements/inherits.rs`, `core/imp.rs:1632`
  - What it does: A profile such as `ci` layered on another
- [22]: Key `bench.slow-timeout`, `bench.global-timeout`
  - Default: `30y`
  - Source: `default-config.toml:72`, `:80`
  - What it does: Limits of `cargo nextest bench`

### [07.4]-[RUNNER]

- `datatest-stable` and `libtest-mimic` targets set `harness = false`, and nextest lists each file case as its own test (`datatest-stable-0.3.3/src/lib.rs:18-20`)
- `rstest` `#[files]` produces one test per file at compile time; `insta::glob!` runs every file in one test; `trycmd::TestCases` runs every case in one test
- `tests/fixtures/definitions/keep/` and `tests/fixtures/definitions/local/` each hold `document.json` and no `backend.ts`, both untracked, while `crates/zirbana/tests/emit.rs:28` reads every folder under `tests/fixtures` as a definition case
- Fixture documents spell the engine version `<version>` (`tests/fixtures/definitions/bare/document.json:1`), and `bare/backend.ts` holds none

### [07.5]-[SITES]

- [01]: Site `crates/zirbana/tests/emit.rs:26-43`
  - Hand-written form: One test reading every folder of `tests/fixtures` through `read_dir`, `flatten`, `unzip`, then one `assert_eq!` over all cases
  - Member: `#[rstest]` with `#[files("fixtures/definitions/*/backend.ts")] definition: PathBuf` (one test per case, needs a `build.rs` `rerun-if-changed`); or `datatest_stable::harness!` (one test per file, found at run time, `harness = false`); or `insta::glob!` (one test, every file run)
- [02]: Site `crates/zirbana/tests/emit.rs:25`, `:34`, `:35`
  - Hand-written form: `#[expect(clippy::disallowed_methods)]` around `serde_json::from_str::<Value>` and `serde_json::from_slice::<Value>` to compare JSON
  - Member: `snapbox::assert_data_eq!(output.stdout, Data::read_from(&document, Some(DataFormat::Json)))` with feature `json`, which parses inside snapbox
- [03]: Site `crates/zirbana/tests/emit.rs:18`, `:34`; `tests/src/local.rs:18`, `:101`; `tests/src/document.rs:64`
  - Hand-written form: `.replace("<version>", VERSION)` and `.replace("VERSION", VERSION)` placeholders
  - Member: snapbox `Redactions::insert("[VERSION]", VERSION)` with `Assert::redact_with`, for output compared by snapbox (rows at `local.rs` and `document.rs` decode through `types`, which snapbox does not reach)
- [04]: Site `crates/zirbana/tests/emit.rs:19`, `:33`, `:106`, `:113`
  - Hand-written form: `Command::new(env!("CARGO_BIN_EXE_zirbana"))`
  - Member: `assert_cmd::cargo_bin_cmd!("zirbana")` or `snapbox::cmd::Command::new(snapbox::cmd::cargo_bin!("zirbana"))`; both macros expand to the same `env!`
- [05]: Site `crates/zirbana/tests/emit.rs:61-66`, `:72-77`, `:102-109`, `:111-118`
  - Hand-written form: `ExitCode::try_from(output.status)` with `assert_eq!`, `String::from_utf8_lossy(&output.stderr)` with `assert!(stderr.contains(..))`
  - Member: `assert_cmd` `.assert().code(i32).stdout("").stderr(predicates::str::contains(..))`, `.success().stdout(contains("emit"))`; or snapbox `OutputAssert::code`, `stdout_eq`, `stderr_eq` with `[..]`
- [06]: Site `crates/zirbana/tests/emit.rs:46-52`
  - Hand-written form: `stderr.lines().filter_map(\|line\| line.split_once("Warning: "))` to pick the definition's own warnings
  - Member: snapbox `stderr_eq(str![[..]])` with `...` and `[..]` wildcards
- [07]: Site `crates/zirbana/tests/emit.rs:14-22`; `xtask/tests/check.rs:15-21`
  - Hand-written form: A folder per case under `CARGO_TARGET_TMPDIR`, removed first with a `NotFound` test (`emit.rs:16`, `check.rs:17`), then created
  - Member: `tempfile::TempDir::with_prefix_in(case, env!("CARGO_TARGET_TMPDIR"))` (tempfile 3.27.0 is in `Cargo.lock` through insta; `clippy.toml:94` names it) or `assert_fs::TempDir::new_in` (`dir.rs:113`); removed on drop unless kept (`tempfile` `keep`, `dir/mod.rs:418`; `assert_fs` `into_persistent_if`)
- [08]: Site `crates/codegen/tests/builders.rs:36-79`, `:75`
  - Hand-written form: Expected TypeScript as `concat!` of escaped lines inside `assert_eq!` over `Vec<(PathBuf, String)>`, which prints `Debug` with `\n` escapes on failure
  - Member: `pretty_assertions::assert_eq!` or `similar_asserts::assert_eq!` (line diff, same expected value); or `insta::assert_snapshot!(text, @"..")` / snapbox `assert_data_eq!(text, str![[..]])` (raw text inline, rewritten by `INSTA_UPDATE` or `SNAPSHOTS=overwrite`)
- [09]: Site `crates/codegen/tests/builders.rs:128-132`, `:165-169`
  - Hand-written form: `map(\|_\| ()).map_err(\|error\| match error { Variant { .. } => Ok(..), other => Err(other.to_string()) })` then `assert_eq!(refused, Err(Ok(..)))`
  - Member: `std::assert_matches!(modules(&description), Err(CodegenError::Field { builder, field, fault }) if (builder.as_str(), field.as_str(), fault) == refusal, "..")`, compiled in `probe/p3.rs`
- [10]: Site `tests/src/document.rs:63-69`
  - Hand-written form: Same mapping over `DocumentError::Shape`
  - Member: `assert_matches!(decoded(..), Err(DocumentError::Shape(source)) if source.path().to_string() == path)`
- [11]: Site `xtask/tests/check.rs:41-45`, `:52-56`
  - Hand-written form: Same mapping over `XtaskError::Stale` and `XtaskError::Version`
  - Member: `assert_matches!`
- [12]: Site `tests/src/local.rs:103-109`, `:297-304`
  - Hand-written form: Helpers `fault` and `broken` turning `DocumentError` into a path string or an `Option<NEVec<Refusal>>`
  - Member: `assert_matches!` at each call for the refused rows; the decode rows keep a helper
- [13]: Site `crates/worker/tests/decisions.rs:141`
  - Hand-written form: `assert!(matches!(..))`, which prints no value on failure
  - Member: `assert_matches!`, which prints the value (`library/core/src/macros/mod.rs:176-182`)
- [14]: Site `tests/src/document.rs:15-36`
  - Hand-written form: Rows of names on each side of the name rule
  - Member: `proptest` with a regex strategy for the rule `[a-z]([a-z0-9-]{0,61}[a-z0-9])?` (the `std` feature brings `regex-syntax`); rows at the limits stay
- [15]: Site `tests/src/local.rs:212-237`
  - Hand-written form: Rows of sizes
  - Member: A `proptest` property over `1..=u64::MAX` written as bare digits decoding to `ByteSize::b(n)`, beside the unit rows
- [16]: Site `tests/src/local.rs:185`
  - Hand-written form: `const KEEP` and `..KEEP`
  - Member: `default_field_values` (section 11.1 row 13)
- [17]: Site `crates/worker/tests/decisions.rs:36-49`, `:88-94`, `:122-133`
  - Hand-written form: `proptest!` blocks with no `ProptestConfig`
  - Member: `#![proptest_config(ProptestConfig { cases, failure_persistence, .. })]`; failures today persist to `proptest-regressions/` beside the source
- [18]: Site `tests/src/metrics.rs:111-115`
  - Hand-written form: `insta::with_settings!({ snapshot_path => "../fixtures", prepend_module_to_snapshot => false }, ..)`
  - Member: Already the member; `cargo insta test --unreferenced=reject` would refuse a stray `.snap`
- [19]: Site `crates/zirbana/tests/emit.rs:89-100`
  - Hand-written form: `Command::new("sh")` with `ulimit -f 0` to make stdout's file refuse a write
  - Member: No member above sets a file size limit
- [20]: Site `crates/zirbana/tests/emit.rs:80-87`
  - Hand-written form: Child stdout set to a pipe whose reader was dropped
  - Member: assert_cmd and snapbox capture stdout themselves; no member above hands a closed pipe
- [21]: Site `tests/src/local.rs:379-380`
  - Hand-written form: `got.len() == want.len() && want.iter().all(\|refusal\| got.contains(refusal))`
  - Member: No member above compares unordered lists of a type with `PartialEq` alone; snapbox `Data::unordered` reads text and JSON lines

## [08]-[CHILD_PROCESS]

### [08.1]-[CRATES]

| [INDEX] | [OWNER]                 | [VERSION]                                | [DATE]     | [LICENSE]                  |
| :-----: | :---------------------- | :--------------------------------------- | :--------- | :------------------------- |
|  [01]   | `std::process::Command` | Rust 1.102.0-nightly                     | 2026-11-22 | MIT OR Apache-2.0          |
|  [02]   | `duct`                  | 1.1.2                                    | 2026-09-03 | MIT, allowed               |
|  [03]   | `xshell`                | 0.3.0-pre.2 (stable 0.2.7 of 2024-11-16) | 2024-12-23 | MIT OR Apache-2.0, allowed |
|  [04]   | `subprocess`            | 1.2.3                                    | 2026-11-02 | MIT OR Apache-2.0, allowed |
|  [05]   | `cmd_lib`               | 2.0.1                                    | 2026-09-14 | MIT OR Apache-2.0, allowed |
|  [06]   | `tokio::process`        | `tokio` 1.54.1                           | 2026-10-21 | MIT, allowed               |
|  [07]   | `process-wrap`          | 11.0.0                                   | 2026-11-24 | Apache-2.0 OR MIT, allowed |

Second version of each owner:

| [INDEX] | [OWNER]                 | [SECOND_VERSION]                                               |
| :-----: | :---------------------- | :------------------------------------------------------------- |
|  [01]   | `std::process::Command` | None                                                           |
|  [02]   | `duct`                  | None (windows-sys ^0.61 and libc match the lock)               |
|  [03]   | `xshell`                | None                                                           |
|  [04]   | `subprocess`            | None                                                           |
|  [05]   | `cmd_lib`               | `bitflags` 1 through faccess (`bitflags ^1.2.1`) beside 2.13.2 |
|  [06]   | `tokio::process`        | Not in the lock yet; `deny.toml:32` limits who names tokio     |
|  [07]   | `process-wrap`          | Named by `clippy.toml:260-261`                                 |

Required deps of each owner:
- [01]: `std::process::Command` — None
- [02]: `duct` — 4 (libc, os_pipe 1.2.3, shared_child 1.1.2, shared_thread 0.2.0); default `timeout`
- [03]: `xshell` — 1 (xshell-macros =0.3.0-pre.2, no dependencies)
- [04]: `subprocess` — 2 (libc, windows-sys ^0.61)
- [05]: `cmd_lib` — 5 (cmd_lib_macros on syn ^2, env_logger ^0.11.8, faccess ^0.2.4, log, os_pipe)
- [06]: `tokio::process` — 1 (pin-project-lite); feature `process` adds bytes, libc, mio, signal-hook-registry, windows-sys
- [07]: `process-wrap` — 0 required; optional futures, indexmap, nix ^0.32, tokio, tracing, windows ^0.62; default `creation-flags`, `job-object`, `kill-on-drop`, `process-group`, `process-session`

### [08.2]-[BEYOND_STD]

- [01]: Owner std
  - Pipeline: No
  - Stderr into stdout: No
  - Unchecked status: Status returned always
  - Error names command: No; `Output::exit_ok` under `exit_status_error` returns `ExitStatusError` without the command
  - Read trims: No
  - Other: `io::pipe` stable since 1.87
- [02]: Owner duct
  - Pipeline: `pipe` (`lib.rs:401`)
  - Stderr into stdout: `stderr_to_stdout` (`:694`), `stdout_stderr_swap` (`:717`)
  - Unchecked status: Checked by default, `unchecked` (`:877`)
  - Error names command: "command {} exited with code {}" (`:1709`), returned as `io::Error::other` text (`:1033`)
  - Read trims: `read` strips every trailing `\n` and `\r` (`:285-292`)
  - Other: `start` handle shared across threads, `kill`, `wait_timeout`, `wait_deadline` (`:999-1012`), `before_spawn` (`:913`), `stdin_bytes`, `*_path`, `*_null`, `full_env`
- [03]: Owner xshell
  - Pipeline: No
  - Stderr into stdout: No
  - Unchecked status: Checked, `ignore_status` (`lib.rs:832`)
  - Error names command: Opaque `Error` holding the command, its stdout, and stderr (`error.rs:22-47`)
  - Read trims: `read` strips the final newline only of one-line output (`:975`)
  - Other: `cmd!` interpolation, a `Shell` with its own directory and variables (`:386-480`), `timeout`, `deadline` (`:843-860`), `secret` (`:868`), file helpers
- [04]: Owner subprocess
  - Pipeline: `Pipeline` and `pipe` (`pipeline.rs:128`)
  - Stderr into stdout: `Redirection::Merge` (`exec.rs:55-61`)
  - Unchecked status: Unchecked by default, `checked` (`exec.rs:253`)
  - Error names command: `check` returns "command failed: {status}" as `io::Error::other` (`exec.rs:640-648`)
  - Read trims: No; `Capture::stdout_str` (`:624`)
  - Other: `Exec::shell`, `communicate` with timeouts, `join_timeout`, `detached`, `to_cmdline_lossy` (`:542`)
- [05]: Owner cmd_lib
  - Pipeline: Shell syntax in `run_cmd!`, `run_fun!`
  - Stderr into stdout: `2>&1` in the macro text
  - Unchecked status: `ignore` builtin, global `set_pipefail` (`lib.rs:353`)
  - Error names command: "Running [{cmd}] exited with error; .. at {file}:{line}" (`child.rs:350`), text
  - Read trims: `run_fun!` strips one trailing `\n` (`child.rs:193`)
  - Other: Installs `env_logger` when no logger is set (`logger.rs:6`); `set_debug` is global
- [06]: Owner tokio::process
  - Pipeline: No
  - Stderr into stdout: No
  - Unchecked status: Status returned always
  - Error names command: No
  - Read trims: No
  - Other: Async `output`, `status`, `spawn`, `kill_on_drop`, `as_std_mut`; `process_group` refused by `clippy.toml:260`
- [07]: Owner process-wrap
  - Pipeline: No
  - Stderr into stdout: No
  - Unchecked status: Status returned always
  - Error names command: No
  - Read trims: No
  - Other: Kills the process group, session, or job object on drop

### [08.3]-[SITES]

- [01]: Site `crates/zirbana/src/commands/emit.rs:17`
  - Runs: `node --disable-warning=.. --input-type=module --eval <PRINT> backend.ts`, stderr inherited, stdout captured whole; status tested at `:18`
- [02]: Site `crates/zirbana/tests/emit.rs:19`
  - Runs: The built engine, in the `emit` helper
- [03]: Site `crates/zirbana/tests/emit.rs:33`
  - Runs: The built engine per fixture folder
- [04]: Site `crates/zirbana/tests/emit.rs:92`
  - Runs: `sh -c 'trap "" XFSZ; ulimit -f 0; exec "$0" emit > document.json'`
- [05]: Site `crates/zirbana/tests/emit.rs:106`, `:113`
  - Runs: The built engine with usage arguments and `--help`
- [06]: Site `tests/src/metrics.rs:75-77`
  - Runs: `cargo metadata --no-deps` through `cargo_metadata::MetadataCommand::exec`, whose `cargo_command` builds a std `Command` (`cargo_metadata-0.23.1/src/lib.rs:1179`)

`Command` in `crates/zirbana/src/main.rs:22` and `xtask/src/lib.rs:18` is the clap command enum, not a process.

## [09]-[ARGUMENTS_AND_EXIT]

| [INDEX] | [CRATE]    | [NEWEST] | [PUBLISHED] | [DIRECT_DEPS] |
| :-----: | :--------- | :------- | :---------- | :-----------: |
|  [01]   | `clap`     | 4.6.9    | 2026-11-20  |       1       |
|  [02]   | `sysexits` | 0.13.0   | 2026-02-28  |       0       |
|  [03]   | `argh`     | 0.1.19   | 2026-03-16  |       2       |
|  [04]   | `bpaf`     | 0.9.29   | 2026-11-12  |       0       |
|  [05]   | `lexopt`   | 0.3.2    | 2026-02-28  |       0       |
|  [06]   | `exitcode` | 1.1.2    | 2017-06-18  |       0       |

Fact of each crate:

| [INDEX] | [CRATE]    | [FACT]                                                                                                    |
| :-----: | :--------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | `clap`     | `Error::exit_code` gives 2 for usage and 0 for help (`clap_builder-4.6.7/src/error/mod.rs:233`)           |
|  [02]   | `sysexits` | `ExitCode: Termination` and `Error`, `exit`, `is_success`, `Result<T>` (`src/exit_code.rs:237` to `:279`) |
|  [03]   | `argh`     | Derive parser of Fuchsia                                                                                  |
|  [04]   | `bpaf`     | Combinator and derive parser                                                                              |
|  [05]   | `lexopt`   | Lexer with no help or usage text                                                                          |
|  [06]   | `exitcode` | `sysexits.h` values as `i32` constants                                                                    |

- `clap` 4.6.9 features beside those enabled: `color`, `suggestions`, `env`, `string`, `unicode`, `wrap_help`, `cargo`, `unstable-ext`, `unstable-markdown`, `unstable-styles`, `unstable-v5`
- `clap_builder` in `Cargo.lock` is 4.6.7, which `clap` 4.6.9 requires

## [10]-[PHASE_05]

Read at each crate's newest release, its source extracted from `static.crates.io` and cited as `<crate>-<version>/<path>:<line>`. Maintenance counts commits on the default branch since 2026-08-26, where 100 means 100 or more. Every second version comes from a scratch package that holds the repository's `[workspace.dependencies]` rows and resolves to its `Cargo.lock` exactly, each candidate added alone and then together, checked by `cargo deny` 0.21.0 against a copy of `deny.toml`. A deps cell reads rows with default features off, then rows with the features phase 05 needs, then lockfile entries added.

### [10.1]-[DOCKER_ENGINE_API]

- [01]: Crate `bollard`
  - Version and date: 0.21.1, 2026-08-16
  - License: Apache-2.0, allowed
  - Default: `http`, `pipe`
  - Deps: 21 / 24 with `pipe`, +67
  - Second version: None alone; `base64` 0.22.1 beside `plist`'s 0.23.1
  - Maintenance: 63 commits; `master` states 0.22.0
  - Members: Listed below
  - Replacement: An HTTP client and JSON models of the Engine API
- [02]: Crate `bollard-stubs`
  - Version and date: 1.53.1-rc.29.3.1, pinned `=` by bollard; newest 1.53.2-rc.29.3.1, 2026-11-15
  - License: Apache-2.0
  - Default: None
  - Deps: 3 / 3 (`serde`, `serde_json`, `serde_repr`), 6 optional with `chrono` and `time`
  - Second version: None
  - Maintenance: Same repository
  - Members: `src/lib.rs:16` `BASE_PATH = "/v1.53"`
  - Replacement: Hand-written request and response types
- [03]: Crate `docker-api`
  - Version and date: 0.14.0, 2023-06-05
  - License: MIT
  - Default: `chrono`
  - Deps: 16, +121
  - Second version: `socket2` 0.5, `thiserror` 1, `windows-sys` 0.52; `hyper` 0.14, `http` 0.2
  - Maintenance: 0 commits, last push 2024-05-24
  - Members: Not read
  - Replacement: Same as `bollard`
- [04]: Crate `shiplift`
  - Version and date: 0.7.0, 2021-02-21
  - License: MIT
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: 0 commits, last push 2023-10-02
  - Members: Not read
  - Replacement: Same as `bollard`
- [05]: Crate `rs-docker`
  - Version and date: 0.0.60, 2021-06-23
  - License: Apache-2.0
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: GitLab, not read
  - Members: Not read
  - Replacement: Same as `bollard`
- [06]: Crate `testcontainers`
  - Version and date: 0.28.0, 2026-08-06
  - License: MIT OR Apache-2.0
  - Default: `ring`
  - Deps: 23, +192 with defaults off
  - Second version: `base64`, `getrandom` 0.2, `hashbrown` 0.12, `indexmap` 1, `itertools`, `jiff` 0.2, `schemars` 0.9, `windows-sys` 0.52, and `time`
  - Maintenance: 16 commits
  - Members: Requires `bollard` 0.21.0, `astral-tokio-tar` 0.6.1, `etcetera` 0.11.0; no reaper (`rg -i 'ryuk\|reaper' src` finds nothing)
  - Replacement: A test library, one per language

Members of `bollard` 0.21.1:

API version and connection:
- `API_DEFAULT_VERSION` is 1.53 (`bollard-0.21.1/src/docker.rs:102`), and `bollard-stubs` serves `/v1.53` (`bollard-stubs-1.53.1-rc.29.3.1/src/lib.rs:16`); `master` still states 1.53 (`src/docker.rs:101` at `master`)
- Docker Engine 29.10.0 is stable since 2026-11-16 with API 1.57 (`api/swagger.yaml:24` at `master`, release `docker-v29.10.0`), and its `defaultMinAPIVersion` is 1.40 (`daemon/config/config.go:69` at `docker-v29.10.0`)
- `negotiate_version` lowers the client's version to the server's and never raises it (`src/docker.rs:1537`)
- `connect_with_unix(path, timeout, version)` (`src/docker.rs:1042`) and `connect_with_socket`, which refuses a path that does not exist with `SocketNotFoundError` (`src/docker.rs:784`, `:795`)
- `connect_with_defaults` reads `DOCKER_HOST` with `env::var` (`src/docker.rs:852`), and `connect_with_unix_defaults` the same (`src/docker.rs:922`); `DEFAULT_SOCKET` is `unix:///var/run/docker.sock` (`src/docker.rs:62`)
- No member finds Colima's socket or a Docker context: `rg -i 'colima|docker context|contexts/meta|DOCKER_CONTEXT' src` finds one comment of the BuildKit container driver (`src/grpc/driver/docker_container.rs:132`)
- `connect_with_custom_transport` with trait `CustomTransport::request(BollardRequest)` (`src/docker.rs:704`, `:130`)
- Feature `pipe` alone enables the Unix socket: `pipe = ["hyper-util", "hyperlocal", "hyper-named-pipe"]` (`Cargo.toml:74`), with `hyperlocal` on Unix alone (`Cargo.toml:468`)
- Non-optional rows: `base64`, `bollard-stubs`, `bytes`, `futures-core`, `futures-util`, `hex`, `http`, `http-body-util`, `hyper`, `log`, `pin-project-lite`, `serde`, `serde_derive`, `serde_json`, `serde_urlencoded`, `thiserror`, `tokio` 1.47 with `time`, `net`, `io-util`, `tokio-util` with `codec`, `url` (`Cargo.toml:272` to `:435`); `url` alone adds 25 `icu_*`, `idna`, `zerovec`, and `yoke` entries to the lockfile
- Features `chrono` and `time` are optional (`Cargo.toml:64`, `:117`), and neither is on with defaults off
- Full feature list: `aws-lc-rs`, `buildkit`, `buildkit_providerless`, `chrono`, `http`, `json_data_content`, `pipe`, `ssh`, `ssl`, `ssl_providerless`, `time`, `webpki`, `websocket`, and nine `test_*` features (`Cargo.toml:41`)
- `ssh` with `pipe` adds 4 lockfile entries and no second version; `buildkit_providerless` with `pipe` adds 134 and brings `getrandom` 0.2 and `windows-sys` 0.52

Containers (`src/container.rs`), with models of `bollard-stubs-1.53.1-rc.29.3.1/src/models.rs`:
- `list_containers(Option<ListContainersOptions>)` (`:245`), `create_container(Option<CreateContainerOptions>, ContainerCreateBody)` (`:296`), `start_container` (`:336`), `stop_container` (`:381`), `remove_container` (`:426`), `wait_container`, a stream (`:473`), `inspect_container` (`:777`), `logs`, a stream of `LogOutput` (`:928`), `stats`, a stream (`:1014`), `kill_container` (`:1059`), `update_container` (`:1106`), `prune_containers` (`:1270`), `upload_to_container` with a tar body (`:1412`), `download_from_container`, a stream (`:1460`)
- `ContainerCreateBody` (`models.rs:1211`): `labels: Option<HashMap<String, String>>` (`:1316`), `healthcheck` (`:1275`), `stop_signal` (`:1321`), `stop_timeout` (`:1326`), `host_config` (`:1335`), `networking_config` (`:1339`)
- `HostConfig` (`models.rs:3402`): `auto_remove` (`:3583`), `restart_policy` (`:3578`), `log_config` (`:3565`), `memory` (`:3411`), `nano_cpus` (`:3511`), `init` (`:3521`), `mounts` (`:3598`), `port_bindings` (`:3574`), `readonly_rootfs` (`:3688`)
- Health: `HealthConfig` with `test`, `interval`, `timeout`, `retries`, `start_period`, `start_interval` (`models.rs:3332` to `:3361`); `ContainerState::health` (`:1682`); `Health` with `status`, `failing_streak`, `log` (`:3258` to `:3272`)
- Every label and filter map is a `HashMap`, so key order comes from the canonicalizer and never from the model

Filters, events, logs, and counters (`bollard-stubs-1.53.1-rc.29.3.1/src/query_parameters.rs`):
- `ListContainersOptionsBuilder::all` (`:829`) and `::filters(&HashMap<_, Vec<_>>)` (`:868`); `ListContainersOptions::filters: Option<HashMap<String, Vec<String>>>` (`:902`); every list, prune, and events option holds the same filter type
- `Docker::events(Option<EventsOptions>)` returns a stream of `EventMessage` (`bollard-0.21.1/src/system.rs:128`); `EventsOptions` holds `since`, `until`, `filters` (`:4981`); `EventMessage` holds `typ`, `action`, `actor`, `scope`, `time_nano` (`models.rs:2897` to `:2925`)
- `LogsOptions` holds `follow`, `stdout`, `stderr`, `since`, `until`, `timestamps`, `tail` (`:1001`)
- `StatsOptions { stream, one_shot }` (`:1392`); `ContainerStatsResponse::networks` (`models.rs:1799`) maps an interface to `ContainerNetworkStats` with `rx_bytes` and `tx_bytes` (`models.rs:1546`, `:1566`)

Networks and volumes:
- `create_network(NetworkCreateRequest)` (`bollard-0.21.1/src/network.rs:44`), `remove_network` (`:80`), `inspect_network` (`:121`), `list_networks` (`:169`), `connect_network` (`:219`), `prune_networks` (`:312`); `NetworkCreateRequest` holds `driver`, `internal`, `attachable`, `enable_ipv6`, `labels` (`models.rs:5024` to `:5087`)
- `list_volumes` (`src/volume.rs:44`), `create_volume(impl Into<VolumeCreateRequest>)` (`:92`), `remove_volume` (`:170`), `prune_volumes` (`:218`); `VolumeCreateRequest` holds `driver`, `driver_opts`, `labels` (`models.rs:9619` to `:9638`)

Images and system:
- `build_image(options, credentials, tar: Option<BodyType>)` (`src/image.rs:655`) calls `tar.unwrap()` on both of its paths (`src/image.rs:691`, `:730`), so a build with no body panics
- `body_stream`, `body_try_stream`, and `body_full` wrap a byte stream or bytes as that body (`src/docker.rs:1762`, `:1767`, `:1774`)
- `create_image` pulls, as a stream (`src/image.rs:120`); `inspect_image` (`:177`), `tag_image` (`:440`), `list_images` (`:66`)
- `version` (`src/system.rs:33`), `info` (`:61`), `ping` (`:85`); `create_exec` (`src/exec.rs:172`) and `start_exec` (`:225`)

`master` since 0.21.1 (63 commits): `base64` 0.23 (`Cargo.toml:66` at `master`), `rustls-platform-verifier` in place of `rustls-native-certs` (pull request 860, 2026-11-17), `buildid` on `BuildImageOptions` (pull request 852, 2026-11-15), `export_image` options (pull request 870, 2026-11-23), and `bollard-llb` behind `buildkit_providerless`. No date for 0.22.0 was found.

### [10.2]-[HASH_OF_A_DOCKER_OBJECT]

- [01]: Crate `serde_json_canonicalizer`
  - Version and date: 0.4.1, 2026-10-13
  - License: MIT, allowed
  - Default: None
  - Deps: 3 / 3, +2
  - Second version: None
  - Maintenance: 3 commits, last "Return error for duplicate object key"
  - Members: `to_vec` (`src/util.rs:17`), `to_string` (`:31`), `to_writer` (`:47`), `pipe` (`:74`); rows `ryu-js`, `serde`, `serde_json`
  - Replacement: Key sorting and number printing of RFC 8785

### [10.3]-[SUPERVISOR_FILES_AND_CONTROL]

- [01]: Crate `plist`
  - Version and date: 1.10.4, 2026-11-16
  - License: MIT, allowed
  - Default: `serde`
  - Deps: 4 / 5, +12
  - Second version: None by version; adds `time` 0.3.55, which `deny.toml:36` refuses outright
  - Maintenance: 18 commits
  - Members: `to_writer_xml` (`src/ser.rs:792`), `to_writer_xml_with_options` (`:797`), `from_reader` (`src/de.rs:423`), `from_reader_xml` (`:436`), `Value` (`src/value.rs:20`), `Dictionary` over `IndexMap` (`src/dictionary.rs:17`), `XmlWriteOptions::indent_string`, `root_element` (`src/stream/mod.rs:109`, `:150`)
  - Replacement: An XML writer and reader for property lists
- [02]: Crate `service-manager`
  - Version and date: 0.11.0, 2026-02-18
  - License: MIT OR Apache-2.0
  - Default: `encoding`
  - Deps: 6 / 6, +40
  - Second version: `rustix` 0.38, `linux-raw-sys` 0.4, `thiserror` 1, `windows-sys` 0.59, `getrandom` 0.2, and `time` through `plist`
  - Maintenance: 3 commits, all 2026-11-20
  - Members: `launchctl load` and `unload` (`src/launchd.rs:144`, `:193`), `launchctl print` for status (`src/launchd.rs:236`), `systemctl enable`, `start`, `stop` (`src/systemd.rs:160`, `:187`, `:192`)
  - Replacement: Plist and unit writing with local `launchctl` and `systemctl` calls
- [03]: Crate `launchctl`
  - Version and date: 0.3.2, 2024-11-30
  - License: MIT
  - Default: None
  - Deps: 1 (`bon`), +9
  - Second version: None
  - Maintenance: 0 commits
  - Members: `bootstrap` and `bootout` by domain target (`src/lib.rs:71`, `:54`), `print` for status (`:109`), `/bin/launchctl` (`:86`)
  - Replacement: `launchctl` argument building
- [04]: Crate `launchd`
  - Version and date: 0.3.0, 2023-08-08
  - License: MIT
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: Not read
  - Members: Not read
  - Replacement: Plist records
- [05]: Crate `zbus_systemd`
  - Version and date: 0.26201.0, 2026-10-21
  - License: MIT/Apache-2.0
  - Default: None; 14 interface features and `zbus-async-tokio`, `zbus-async-zruntime`
  - Deps: 2 / 2, +34 with `systemd1` and `zbus-async-tokio`
  - Second version: None
  - Maintenance: 7 commits
  - Members: `ManagerProxy` `start_unit` (`src/systemd1/generated.rs:47`), `stop_unit` (`:73`), `restart_unit` (`:89`), `reset_failed_unit` (`:197`), `list_units_by_patterns` (`:368`), `reload` (`:451`), `enable_unit_files` (`:523`), `disable_unit_files` (`:532`); unit properties `active_state` (`:1869`), `sub_state` (`:1877`), `n_restarts` (`:2441`), `exec_main_status` (`:2518`)
  - Replacement: `systemctl` runs and parsing of `systemctl show`
- [06]: Crate `zbus`
  - Version and date: 6.5.0, 2026-11-20
  - License: MIT
  - Default: `default-rt`, `proxy`, `service`, `object-manager`, `tracing`
  - Deps: 6 rows required
  - Second version: None through `zbus_systemd`
  - Maintenance: 100 commits
  - Members: `connection::Builder::system` (`src/connection/builder.rs:148`), `unix_stream` (`:253`), `socket` (`:272`), `address` (`:233`); feature `unixexec`, a transport that runs a program (`src/address/transport/unixexec.rs:17`)
  - Replacement: A D-Bus client
- [07]: Crate `systemd`
  - Version and date: 0.11.1, 2026-10-28
  - License: LGPL-2.1-or-later WITH GCC-exception-2.0, not in the allow list
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: 89 commits
  - Members: Not read
  - Replacement: Bindings to `libsystemd`
- [08]: Crate `libsystemd`
  - Version and date: 0.7.2, 2025-04-30
  - License: MIT/Apache-2.0
  - Default: None
  - Deps: 10, +28
  - Second version: `cpufeatures` 0.2 beside 0.3.1; `nix` 0.29 beside any newer `nix`
  - Maintenance: 0 commits
  - Members: Not read past its manifest
  - Replacement: Journal and notify protocol
- [09]: Crate `sd-notify`
  - Version and date: 0.5.0, 2026-03-09
  - License: MIT OR Apache-2.0
  - Default: None; `fdstore`
  - Deps: 1 (`libc`), +1
  - Second version: None
  - Maintenance: 0 commits
  - Members: `notify(&[NotifyState])` (`src/lib.rs:178`), `booted` (`:140`), `listen_fds` (`:317`)
  - Replacement: `sd_notify` datagrams
- [10]: Crate `file-rotate`
  - Version and date: 0.9.0, 2026-11-23
  - License: MIT
  - Default: None
  - Deps: 2 (`flate2`, `jiff`)
  - Second version: Not resolved
  - Maintenance: Not read
  - Members: `FileRotate` (`src/lib.rs:377`) is a `Write` (`:626`) that the writing process holds
  - Replacement: Rotation inside the writer

- No crate on crates.io writes both a launchd property list and a systemd unit and drives both by `bootstrap`, `bootout`, `daemon-reload`, and status, beside `service-manager`
  - Launchd side of `service-manager` runs the legacy `load` and reads status from `launchctl print`
  - Searched: crates.io for "launchd", "property list", and "plist" by downloads, and the manifests of the rows above
- `plist` is the one crate of those searches that serializes property lists; `embed_plist`, `smappservice-rs`, and `raunch` embed, register, or activate sockets
- `plist` requires `time` 0.3.47 with `parsing` and `formatting` (`plist-1.10.4/Cargo.toml.orig:21`) for its `Date` (`src/date.rs:5`), and no feature removes it
- `plist`'s `Dictionary` keeps insertion order, so the bytes it writes follow the order of the value
- `zbus_systemd` reaches systemd over D-Bus on the host it runs on; reaching a machine's systemd from a laptop needs a stream to the machine's bus (`Builder::unix_stream`, `socket`) or `unixexec`
- `systemd` and `libsystemd` link or speak to the local `libsystemd` and journal, and neither runs on a Mac
- Each of launchd, systemd, and the Docker daemon writes a daemon's output to a file it holds, and `file-rotate` rotates only through its own writer

### [10.4]-[SESSION_PROCESS]

- [01]: Crate `jsonrpsee`
  - Version and date: 0.26.2, 2026-11-18
  - License: MIT, allowed
  - Default: None
  - Deps: 0 / 6 with `server`, `macros`, +82; `server-core` alone +37
  - Second version: `server`: `rand` 0.8.8 and 0.9.5, `rand_core` 0.6 and 0.9, `rand_chacha` 0.3 and 0.9, `getrandom` 0.2 and 0.3, `r-efi` 5.3, `cpufeatures` 0.2, beside `rand` 0.10.4 of the lockfile; `server-core`: `rand` 0.9, `getrandom` 0.3, `r-efi` 5.3
  - Maintenance: 10 commits; `master` keeps `rand = "0.9"` (`Cargo.toml:64`) and `soketto` 0.8.1 of 2024-12-02, which pulls `rand` 0.8
  - Members: Listed below
  - Replacement: JSON-RPC 2.0 types, dispatch, and an HTTP and WebSocket server and client
- [02]: Crate `jsonrpc-core`, `jsonrpc-ipc-server`
  - Version and date: 18.0.0, 2021-07-20
  - License: MIT
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: 0 commits; README: "no longer actively developed" (`README.md:3`)
  - Members: Not read
  - Replacement: An IPC JSON-RPC server
- [03]: Crate `tarpc`
  - Version and date: 0.38.0, 2026-08-12
  - License: MIT
  - Default: None
  - Deps: 14, +47 with `serde-transport`, `serde-transport-json`, `unix`, `tokio1`
  - Second version: None
  - Maintenance: 0 commits
  - Members: `serde_transport::unix` (`src/serde_transport.rs:284`), `connect` (`:345`); its own message envelope, not JSON-RPC 2.0; requires `opentelemetry` 0.32 and `tracing-opentelemetry` 0.33
  - Replacement: An RPC framework over Unix sockets
- [04]: Crate `yerpc`
  - Version and date: 0.7.1, 2026-10-27
  - License: Apache-2.0/MIT
  - Default: None
  - Deps: 10, +35
  - Second version: `darling` 0.20 and 0.23, `event-listener` 2 and 5, and a third `convert_case`, 0.5
  - Maintenance: 12 commits
  - Members: `RpcSession::new` (`src/requests.rs:37`), `process_incoming(&str)` (`:61`), `RpcClient::new` (`:135`), TypeScript types through `typescript-type-def` (`src/typescript.rs:17`); `async-trait` required
  - Replacement: JSON-RPC 2.0 dispatch over any transport the caller supplies
- [05]: Crate `tower-lsp`; `tower-lsp-server`; `lsp-server`; `async-lsp`
  - Version and date: 0.20.0, 2023-08-11; 0.24.0-rc.1, 2026-09-11; 0.10.0, 2026-07-16; 0.2.4, 2026-04-24
  - License: MIT OR Apache-2.0
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: 0; 10; not read; 0 commits
  - Members: Not read
  - Replacement: JSON-RPC with LSP `Content-Length` framing
- [06]: Crate `jsonrpc-v2`
  - Version and date: 0.14.0-beta.0, 2025-01-13
  - License: MIT
  - Default: Not read
  - Deps: Not resolved
  - Second version: Not resolved
  - Maintenance: 0 commits
  - Members: Not read
  - Replacement: JSON-RPC 2.0 server
- [07]: Crate `interprocess`
  - Version and date: 2.4.9, 2026-11-18
  - License: 0BSD OR Apache-2.0
  - Default: None; `async`, `tokio`
  - Deps: 5 (3 Windows-only), +12 with `tokio`
  - Second version: None
  - Maintenance: 36 commits
  - Members: Local socket listener over tokio (`src/os/unix/local_socket/dispatch_tokio.rs:11`)
  - Replacement: A listener per platform
- [08]: Crate `async-jsonrpc`, `reqwest-unix`
  - Version and date: No crate of either name
  - Members: crates.io answers 404; search finds `async-jsonrpc-client` 0.3.0 of 2021-02-24 and `http_unix_client` 0.1.0

Members of `jsonrpsee` 0.26.2:
- No Unix or IPC transport exists at 0.26.2:
  - `rg -i 'unix|ipc|UnixListener|UnixStream'` over `jsonrpsee-server-0.26.2/src`, `jsonrpsee-core-0.26.2/src`, and `jsonrpsee-client-transport-0.26.2/src` finds nothing
  - Facade's features are `server`, `server-core`, `macros`, and client and wasm features alone (`jsonrpsee-0.26.2/Cargo.toml`)
  - Issue 907 "Support IPC transport" is open since 2022-10-19
- Server of `jsonrpsee` serves any `AsyncRead + AsyncWrite` stream as HTTP/1, HTTP/2, or a WebSocket upgrade:
  - `serve(io, service)` and `serve_with_graceful_shutdown(io, service, stopped)` (`jsonrpsee-server-0.26.2/src/utils.rs:137`, `:165`), re-exported at the crate root (`src/lib.rs:58`)
  - `tokio::net::UnixStream` therefore passes where a `TcpStream` does
- Service for those calls comes from `Server::builder()` (`src/server.rs:79`), `.to_service_builder()` (`:852`), and `TowerServiceBuilder::build(methods, stop_handle)` (`:612`), with `stop_channel()` (`src/future.rs:41`)
- `Builder::build(addrs)` binds TCP alone (`:880`), and `build_from_tcp` takes a std TCP listener (`:914`)
- Any connection that sends no request within 30 seconds is closed (`src/utils.rs:45`, `:134`), and `ServerConfigBuilder` sets `first_request_timeout` to that default (`src/server.rs:381`)
- Each built service takes the next `ConnectionId` (`src/server.rs:617`), `ConnectionId(pub usize)` (`jsonrpsee-core-0.26.2/src/server/rpc_module.rs:76`)
- Dispatch with no transport: `RpcModule::new(ctx)` (`rpc_module.rs:539`), `register_method(name, Fn(Params, &Context, &Extensions))` (`:575`), `register_async_method` (`:615`), `register_subscription` (`:780`), `merge` (`:253`), and `raw_json_request(&str, buf_size)` returning the response and a subscription receiver (`:351`)
- `#[rpc(server, client)]` is `jsonrpsee-proc-macros-0.26.2/src/lib.rs:412`, and the server trait it renders has `#[async_trait]` (`src/render_server.rs:47`, `:53`), which `clippy.toml:54` refuses by path
- Client over a given stream: `WsTransportClientBuilder::build_with_stream(uri, stream)` (`jsonrpsee-client-transport-0.26.2/src/ws/mod.rs:326`), then `ClientBuilder::build_with_tokio(sender, receiver)` (`jsonrpsee-core-0.26.2/src/client/async_client/mod.rs:306`); a transport of one's own implements `TransportSenderT` (`src/client/mod.rs:171`) and `TransportReceiverT` (`:208`)
- `jsonrpsee-core`'s `server` feature turns on `rand`, `parking_lot`, `tower`, `http`, `pin-project`, and tokio's `rt`, `sync`, `macros`, `time` (`jsonrpsee-core-0.26.2/Cargo.toml`, feature `server`), and `async-trait` is a required row
- Rust 1.87 is the stated minimum (crates.io `rust_version`)
- `jsonrpsee-types` 0.26.2 alone has four rows, `http`, `serde`, `serde_json`, `thiserror`, adds 3 lockfile entries (`jsonrpsee-types`, `http`, `bytes`), and brings no second version; it holds `Request` (`jsonrpsee-types-0.26.2/src/request.rs:42`), `Notification` (`:120`), `Response` (`src/response.rs:42`), `ResponsePayload` (`:160`), `ErrorObject` (`src/error.rs:44`), `Id` (`src/params.rs:343`), and `Params` (`:89`)

### [10.5]-[RUNTIME_TASKS_STREAMS]

`worker-contract.md` section 14 records `tokio` 1.54.1 and `tokio-util` 0.7.20 with the worker's members; rows here add what phase 05 calls.

- [01]: Crate `tokio`
  - Version and date: 1.54.1, 2026-10-21
  - License: MIT, allowed
  - Default: None
  - Deps: 1 / `mio`, `socket2`, `signal-hook-registry`, `tokio-macros`, `libc`, `bytes`; +16 with the rows below
  - Second version: None
  - Maintenance: 100 commits, one repository with `tokio-util` and `tokio-stream`
  - Members: `UnixListener::bind` (`src/net/unix/listener.rs:76`), `accept` (`:209`), `UnixStream::connect` (`src/net/unix/stream.rs:81`), `peer_cred` (`:981`) with `UCred::uid`, `gid`, `pid` (`src/net/unix/ucred.rs:16`, `:21`, `:31`); `process::Command::kill_on_drop` (`src/process/mod.rs:664`), `process_group` (`:790`), `spawn` (`:863`), `output` (`:1065`), `Child::wait` (`:1379`), `start_kill` (`:1247`); `signal::unix::signal` (`src/signal/unix.rs:398`), `SignalKind::terminate`, `interrupt`, `hangup`, `child` (`:197`, `:154`, `:130`, `:122`)
  - Replacement: Hand-written readiness loops, process reaping, and signal handlers
- [02]: Crate `tokio-util`
  - Version and date: 0.7.20, 2026-10-09
  - License: MIT
  - Default: None
  - Deps: 5 / + `libc` with `codec`, `futures-util` with `rt`
  - Second version: None
  - Maintenance: Same repository
  - Members: `LinesCodec::new_with_max_length` (`src/codec/lines_codec.rs:68`), `FramedRead::new` (`src/codec/framed_read.rs:41`), `Framed::new` (`src/codec/framed.rs:73`), `AnyDelimiterCodec` (`src/codec/any_delimiter_codec.rs:41`), `ReaderStream::new` (`src/io/reader_stream.rs:68`), `StreamReader::new` (`src/io/stream_reader.rs:179`), `CancellationToken` (`src/sync/cancellation_token.rs:159`), `TaskTracker` (`src/task/task_tracker.rs:293`), `JoinMap::spawn` and `join_next` behind feature `join-map` (`src/task/join_map.rs:264`, `:455`)
  - Replacement: Line framing, stream-to-reader adapters, cancellation, and keyed task sets
- [03]: Crate `futures`
  - Version and date: 0.3.34, 2026-08-11
  - License: MIT OR Apache-2.0
  - Default: `std`, `async-await`, `executor`
  - Deps: 6 / 6, +9; `futures-util` alone 3
  - Second version: None
  - Maintenance: 10 commits
  - Members: `StreamExt::buffer_unordered(n: usize)` (`futures-util-0.3.34/src/stream/stream/mod.rs:1414`), `buffered` (`:1369`), `for_each_concurrent(limit)` (`:1146`), `TryStreamExt::try_buffer_unordered` (`src/stream/try_stream/mod.rs:1037`), `try_join_all` (`src/future/try_join_all.rs:117`), `future::select` (`src/future/select.rs:83`), `stream::select` (`src/stream/select.rs:47`), `select_all` (`src/stream/select_all.rs:130`)
  - Replacement: Bounded fan-out and joins
- [04]: Crate `tokio-stream`
  - Version and date: 0.1.19, 2026-07-22
  - License: MIT
  - Default: `time`
  - Deps: 3 / 3
  - Second version: None
  - Maintenance: Same repository
  - Members: `UnixListenerStream` (`src/wrappers/unix_listener.rs:32`), `SignalStream` (`src/wrappers/signal_unix.rs:28`), `IntervalStream` (`src/wrappers/interval.rs:33`), `LinesStream` (`src/wrappers/lines.rs:33`), `ReceiverStream` (`src/wrappers/mpsc_bounded.rs:34`)
  - Replacement: Stream adapters over tokio types
- [05]: Crate `async-stream`
  - Version and date: 0.3.6, 2024-10-01
  - License: MIT
  - Default: None
  - Deps: 3 / 3, +4
  - Second version: None
  - Maintenance: 3 commits
  - Members: `stream!` (`src/lib.rs:191`), `try_stream!` (`:227`)
  - Replacement: A hand-written `Stream` implementation

- `buffer_unordered(0)` never polls a future, since it fills while `in_progress_queue.len() < max` (`futures-util-0.3.34/src/stream/stream/buffer_unordered.rs:67`), and `for_each_concurrent` reads 0 as no limit (`src/stream/stream/for_each_concurrent.rs:46`); a `NonZero` bound reaches either through `.get()`
- `JoinMap` needs feature `join-map`, which adds `hashbrown`, and no `tokio_unstable` (`tokio-util-0.7.20/src/task/mod.rs:21`)
- `tokio-util`'s `codec` feature turns on `libc` (`Cargo.toml:53`)
- `bollard`'s streams are `impl Stream` and its members return `futures` types, so `futures-util` enters with `bollard` whatever the ledger names
- `std::process::Command` waits by blocking a thread; `tokio::process::Command` reaps children on the runtime and offers `kill_on_drop`, and both offer `process_group`

### [10.6]-[ARCHIVES]

- [01]: Crate `tar`
  - Version and date: 0.4.46, 2026-05-18
  - License: MIT OR Apache-2.0
  - Default: `xattr`
  - Deps: 2 (`filetime`, `libc` on Unix), +2
  - Second version: None
  - Maintenance: 0 commits, repository `composefs/tar-rs`
  - Members: `Builder::new` (`src/builder.rs:35`), `mode` (`:51`), `append` (`:169`), `append_data` (`:213`), `into_inner` (`:126`); `Header::new_gnu` (`src/header.rs:154`), `set_size` (`:342`), `set_path` (`:389`), `set_mode` (`:516`), `set_mtime` (`:566`), `set_cksum` (`:746`)
  - Replacement: A tar writer
- [02]: Crate `async-tar`
  - Version and date: 0.6.2, 2026-11-23
  - License: MIT/Apache-2.0
  - Default: `xattr`, `runtime-async-std`
  - Deps: 4, +8 with `runtime-tokio` alone
  - Second version: None
  - Maintenance: 31 commits
  - Members: `Builder::new` (`src/builder.rs:51`), `append_data` (`:195`), `finish` (`:423`), `into_inner` (`:93`); under `runtime-tokio` a builder not finished panics on drop (`:36`)
  - Replacement: An async tar writer
- [03]: Crate `astral-tokio-tar`
  - Version and date: 0.7.1, 2026-11-03
  - License: MIT OR Apache-2.0
  - Default: `xattr`
  - Deps: 8, +9
  - Second version: None
  - Maintenance: Repository archived; README: "deprecated and unmaintained", pointing to `astral-codec`, which crates.io does not hold
  - Members: Not read further
  - Replacement: An async tar reader and writer
- [04]: Crate `tokio-tar`
  - Version and date: 0.3.1, 2023-07-14
  - License: MIT/Apache-2.0
  - Default: `xattr`
  - Deps: 6
  - Second version: Not resolved
  - Maintenance: Repository archived
  - Members: Not read
  - Replacement: Same

- Build context of one generated Dockerfile is a one-entry archive measured in kilobytes, which `tar`'s `Builder` over a `Vec<u8>` writes and `body_full` wraps
- Any streamed archive goes through `body_try_stream`

### [10.7]-[PROCESSES_AND_SIGNALS]

- [01]: Crate `rustix`
  - Version and date: 1.1.6, 2026-10-27
  - License: Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT
  - Default: `std`
  - Deps: In the lockfile already, through `tempfile`; `process` adds 0 entries
  - Second version: None
  - Maintenance: 29 commits
  - Members: `kill_process` (`src/process/kill.rs:16`), `kill_process_group` (`:35`), `test_kill_process` (`:65`), `setsid` (`src/process/id.rs:234`), `setpgid` (`:175`), `getpgid` (`:156`), `getuid` (`:33`), `getpid` (`:113`)
  - Replacement: `libc` calls with `errno`
- [02]: Crate `nix`
  - Version and date: 0.32.0, 2026-11-14; 0.31.4, 2026-11-17 on the older line
  - License: MIT
  - Default: None
  - Deps: 3, +2 (`nix`, `cfg_aliases`) with `signal`, `process`
  - Second version: None alone; `libsystemd` brings `nix` 0.29 beside it
  - Maintenance: 18 commits
  - Members: `kill` (`src/sys/signal.rs:1090`), `killpg` (`:1111`), `setsid` (`src/unistd.rs:344`), `setpgid` (`:328`), `getpgid` (`:336`), `getuid` (`:1770`)
  - Replacement: Same
- [03]: Crate `sysinfo`
  - Version and date: 0.40.4, 2026-11-16
  - License: MIT
  - Default: `component`, `disk`, `gpu`, `network`, `system`, `user`
  - Deps: 1, +17 with `system` alone
  - Second version: None
  - Maintenance: 100 commits
  - Members: `System::new` (`src/common/system.rs:47`), `refresh_processes` (`:316`), `process(Pid)` (`:505`), `Process::kill_with` (`:1678`); Rust 1.95 minimum
  - Replacement: Process tables read by hand

### [10.8]-[PER_USER_FOLDERS]

- [01]: Crate `dirs`
  - Version and date: 7.0.0, 2026-09-05
  - License: MIT OR Apache-2.0
  - Default: None
  - Deps: 1 (`dirs-sys` 0.5), +5
  - Second version: None
  - Maintenance: Codeberg, not read
  - Members: `home_dir` (`src/lib.rs:74`), `cache_dir` (`:86`), `config_dir` (`:98`), `data_local_dir` (`:134`), `runtime_dir`, `$XDG_RUNTIME_DIR` on Linux and none on macOS (`:173`), `state_dir`, none on macOS (`:189`)
  - Replacement: Environment and platform lookups
- [02]: Crate `etcetera`
  - Version and date: 0.11.0, 2025-10-28
  - License: MIT OR Apache-2.0
  - Default: None
  - Deps: 2 (`cfg-if`, `windows-sys` on Windows), +1
  - Second version: None
  - Maintenance: 1 commit
  - Members: `choose_base_strategy` (`src/base_strategy.rs:47`), the `Apple` strategy on macOS and `Xdg` elsewhere (`:24`), `Xdg::runtime_dir` from `XDG_RUNTIME_DIR` (`src/base_strategy/xdg.rs:210`), `Apple::runtime_dir` none (`src/base_strategy/apple.rs:75`), `home_dir`, which calls `std::env::home_dir` (`src/lib.rs:112`)
  - Replacement: Same

- Neither crate names `~/Library/LaunchAgents`, `~/.config/systemd/user`, or Colima's folder, so each is a path joined under a home folder
- Each Unix socket path holds at most 104 bytes on macOS and 108 on Linux (`libc-0.2.191/src/unix/bsd/mod.rs:150`, `src/unix/linux_like/mod.rs:211`)
- `clippy.toml:67` refuses `std::env::var` in this repository's code

### [10.9]-[LOGS]

No governing document names the engine's own log output beyond MCP's stderr rule (`ARCHITECTURE.md:240`), while `clippy.toml:33` to `:35` and `:71` to `:77` already refuse `tracing` and `tracing_subscriber` members.

- [01]: Crate `tracing`
  - Version and date: 0.1.44, 2025-12-18
  - License: MIT
  - Default: `std`, `attributes`
  - Deps: 2, +8 with the row below
  - Second version: None
  - Maintenance: 10 commits
  - Members: Not read past the manifest
  - Replacement: Structured events and spans
- [02]: Crate `tracing-subscriber`
  - Version and date: 0.3.23, 2026-03-13
  - License: MIT
  - Default: `smallvec`, `fmt`, `ansi`, `tracing-log`, `std`
  - Deps: 1 / `fmt`, `env-filter`
  - Second version: None; features `chrono` and `time` bring crates `deny.toml` refuses
  - Maintenance: Same
  - Members: `fmt()` (`src/fmt/mod.rs:324`)
  - Replacement: Printing and filtering events

- `jsonrpsee` and `bollard` with `hyper` already bring `tracing` 0.1.44 and `tracing-core` 0.1.36 into the lockfile

### [10.10]-[CONCERNS]

Docker driver:
- `bollard` 0.21.1 covers containers, health, events, logs, stats, networks, volumes, images, and exec with `default-features = false` and `pipe`
  - Graph holds 67 lockfile entries and no second version alone
- Its models follow Engine API 1.53, the daemon of 29.10.0 serves 1.57 and accepts 1.40 and above, and `negotiate_version` moves only down
- `build_image` panics with no body, and its body is an archive
- `testcontainers` 0.28.0 turns on `bollard`'s `buildkit_providerless` and `time` (`testcontainers/Cargo.toml:20`), which `deny.toml` refuses, and `testcontainers-modules` 0.15.0 brings a second `bollard`

HTTPS fetch, from a scratch binary over `hyper` 1.13.0, `hyper-util` 0.1.21, `hyper-rustls` 0.27.10 at `http1`, `native-tokio`, and `aws-lc-rs`, and `tokio` 1.54.1, built with `cargo build --release --target <musl target>` and `rust-lld` as linker on this Mac:
- `aws-lc-sys` 0.47.0, under `aws-lc-rs` 1.19.0, needs a C compiler for the target:
  - With none, both musl targets fail on `failed to find tool "aarch64-linux-musl-gcc"` and `"x86_64-linux-musl-gcc"`
  - Apple clang fails on `'stdlib.h' file not found`, since a Mac holds no musl headers
- Zig 0.17.1 as `CC_<target>` builds both, through a wrapper per target that drops Rust's `--target=` for `-target <arch>-linux-musl`, which zig parses
  - Wrapper passes `-fno-sanitize=undefined`, since zig turns on UBSan for files aws-lc builds at `-O0` and `rust-lld` then fails on `__ubsan_handle_type_mismatch_v1`
  - `AR_<target>` is `zig ar`
- Both binaries fetched over HTTPS in `gcr.io/distroless/static-debian13:nonroot`, the amd64 one under emulation, at 3.7 MB and 5.0 MB stripped, and `cargo deny check` passed the graph
- `rustls-graviola` 0.4.0 over `graviola` 0.4.5 builds both targets with no C compiler and passes `cargo deny`, and its amd64 binary panics on a CPU without `adx`, `aes`, `avx`, `avx2`, `bmi1`, and `pclmulqdq` (`graviola-0.4.5/src/low/x86_64/cpu.rs:229`)
- `url` 2.5.9, locked through `bollard`, joins a relative `Location` onto the request's URL, where `hyper`'s client takes an absolute URI alone
- `hyper-timeout` 0.5.2 adds one lockfile row over crates already locked and sets connect, read, and write timeouts apart
- `tower-http`'s `follow-redirect` adds `tower`, `tower-layer`, and `tower-http`

Colima:
- Colima's newest release is v0.10.3 of 2026-06-04, the release `DESIGN.md` cites
- Its Docker socket is `<base>/<profile>/docker.sock` (`environment/container/docker/context.go:12` at v0.10.3), where `<base>` is `$COLIMA_HOME`, else `~/.colima`, else `$XDG_CONFIG_HOME/colima` when `~/.colima` is absent (`config/files.go:53`, `:64`, `:69`), and a profile's folder is `<base>/<ShortName>` (`config/profile.go:56`)
- `colima status --json` prints `docker_socket` as `unix://` plus that path (`app/app.go:356`, `:391`)
- No Rust crate drives Colima or Lima, as `engine-and-sdk.md` row [10] records, and `bollard` reads no Docker context

Labels and hash:
- `serde_json_canonicalizer` 0.4.1 writes RFC 8785 bytes with `to_vec`, and its newest change refuses a duplicate object key
- Labels, filters, and driver options are `HashMap<String, String>` and `HashMap<String, Vec<String>>` in `bollard-stubs`
- Docker's `label` filter takes `label=key` or `label="key=value"` for containers and images (`api/swagger.yaml:8181`, `:9602` at `docker-v29.10.0`), adds `label!=` for prunes (`:9556`), and takes `label=<key>:<value>` for volumes (`:11291`)

Lifetimes:
- `HostConfig::auto_remove` removes an ephemeral container on stop
- `stats` with `stream: false, one_shot: true` returns `rx_bytes` and `tx_bytes` per interface, the network counters a `tend` sweep compares for renewal
- `update_container` changes restart policy and resources in place

Supervisor:
- `plist` 1.10.4 writes and reads XML property lists through `serde`, and brings `time`, which `deny.toml` refuses
- `service-manager` and `launchctl` each run `launchctl` and `systemctl` as programs on the local host; `launchctl` uses `bootstrap` and `bootout`, and `service-manager` uses `load` and `unload`
- `zbus_systemd` with `systemd1` types systemd's manager and unit interfaces over D-Bus with no second version
- No crate writes systemd unit files apart from `service-manager`
  - Searched crates.io for "systemd unit", "launchd", and "property list", and the manifests of rows [02], [03], [05], [07], and [08] of section 03
  - `freedesktop_entry_parser` 2.0.1 of 2025-10-17 parses unit files and writes none
- `zbus` 6.5.0 with `zbus_systemd` passes the bans in 11 crates, and a non-root `StartUnit` on the system bus answers `Access denied`
- `zbus_systemd` writes no unit file, and `rust-ini` and `serde_ini` hold no systemd `%` or `$` escaping and no repeated key
- `xmlwriter` 0.1.0 has no reader, and `xmltree` 0.12.0 restates `quick-xml`
- `logrotate` 1.0.1 pulls `anyhow` and `chrono`, both refused by the bans
- `file_diff` 1.0.0 reads an I/O error as unequal, and `same-file` compares inodes, never the bytes of both copies
- `atomic-write-file` 0.3.1 pulls `nix` 0.31 beside `rustix`, and `uv` and Cargo each write a file by `NamedTempFile::persist`
- `systemctl list-units --all --output=json '<pattern>'` prints `unit`, `load`, `active`, `sub`, and `description` per unit at 255 and 262
- `systemctl show --output=json` still prints `key=value` lines, so `show` is read as text

Session:
- `jsonrpsee` 0.26.2 offers dispatch (`RpcModule`), a server over any stream as HTTP or WebSocket, and a WebSocket client over any stream
  - No transport frames JSON-RPC directly on a socket
- `tokio-util`'s `LinesCodec` over a `UnixStream` frames one JSON text per line, and `RpcModule::raw_json_request` answers one such text
- `tokio`'s `UnixListener`, `peer_cred`, `process_group`, and `signal` cover bind, peer identity, a child outside its caller's group, and shutdown
- `rustix` is in the lockfile already and offers `setsid`, `kill_process_group`, and `test_kill_process`

`tend`:
- `tend` runs as a one-shot command, so its Docker calls are `list_*` with a `label` filter, `inspect_container`, `stats`, and `remove_*`
- `StandardOutPath` of launchd and `StandardOutput=append:` of systemd hold the file a daemon writes, and `file-rotate` 0.9.0 rotates only a file its own writer holds

### [10.11]-[RESOLUTION]

One scratch resolution of `bollard` with `pipe`, `plist`, `tokio` with `rt`, `rt-multi-thread`, `net`, `process`, `signal`, `fs`, `time`, `sync`, `macros`, `io-util`, `tokio-util` with `codec`, `io`, `rt`, `futures-util`, `tokio-stream` with `net`, `tar`, `rustix` with `process`, `serde_json_canonicalizer`, `etcetera`, and `jsonrpsee` with `server` and `macros`, beside every row of `[workspace.dependencies]`:
- Lockfile entries added: 87 without `jsonrpsee`, 138 with it, and 118 with `server-core` in place of `server`
- `cargo deny check bans` (0.21.0) reports `banned` for `time` 0.3.55 through `plist`, `duplicate` for `base64` (0.22.1 through `bollard`, 0.23.1 through `plist`), and with `jsonrpsee` `duplicate` for `rand`, `rand_core`, `rand_chacha`, `getrandom`, `r-efi`, and `cpufeatures`
- It reports `banned` for `tokio` with the scratch crate listed as a wrapper, naming `bollard`, `hyper`, `hyper-util`, `hyperlocal`, `hyper-named-pipe`, `h2`, `tokio-util`, `tokio-stream`, `jsonrpsee`, `jsonrpsee-core`, and `jsonrpsee-server` as direct parents not marked as wrappers
- `cargo-deny` states that `wrappers` "allows specific crates to have a direct dependency on the banned crate but denies all transitive dependencies on it"
  - Source: `docs/src/checks/bans/cfg.md:96` at 0.22.0
- `cargo deny check licenses` over that set reports no license outside the allow list

## [11]-[NIGHTLY]

Compiler features come from `compiler/rustc_feature/src/{unstable,accepted,removed}.rs` at rust-lang/rust commit `137d1d49458b73b7b85d2c1599d8730886d65e47`, the commit of `rustc +nightly-2026-11-23 -vV` (`1.102.0-nightly (137d1d494 2026-11-22)`), and library features from the `rust-src` component of that toolchain, written `library/`. Tracking issue states come from `gh api repos/rust-lang/rust/issues/<n>`. A row marked compiled was compiled with `rustc +nightly-2026-11-23 --edition 2024` in a scratch folder, outside the repository's lints. Lines of `crates/worker` are those of a working tree another agent was editing.

### [11.1]-[REPLACING_CODE]

- [01]: Feature `try_blocks`
  - Gate source: `unstable.rs:768`
  - Issue: 154391
  - State: Open, "Tracking Issue for homogeneous `try_blocks`"
  - Site: `crates/zirbana/src/commands/emit.rs:22`
  - Hand-written form: `write_all(&stdout).and_then(\|()\| io::stdout().flush())`
  - Replacement: `(try { io::stdout().write_all(&stdout)?; io::stdout().flush()? }).or_else(..)`, type inferred
  - Checked: Compiled
- [02]: Feature `try_blocks`
  - Gate source: same
  - Issue: 154391
  - State: same
  - Site: `crates/types/src/document.rs:49`
  - Hand-written form: `.and_then(\|decoded\| json.end().map(\|()\| decoded))`
  - Replacement: `try { let document = Document::deserialize(..)?; json.end()?; document }` then `.map_err(..)`
  - Checked: Not run
- [03]: Feature `try_blocks`
  - Gate source: same
  - Issue: 154391
  - State: same
  - Site: `xtask/src/lib.rs:64`
  - Hand-written form: `path.parent().map_or(Ok(()), fs_err::create_dir_all).and_then(\|()\| fs_err::write(path, text))`
  - Replacement: `try { path.parent().map_or(Ok(()), fs_err::create_dir_all)?; fs_err::write(path, text)? }`
  - Checked: Not run
- [04]: Feature `try_blocks`
  - Gate source: same
  - Issue: 154391
  - State: same
  - Site: `crates/worker/src/decisions.rs:81-84`
  - Hand-written form: `.ok_or(CronError::TimeSearchLimitExceeded).and_then(\|()\| match direction { .. })`
  - Replacement: `try { (..).contains(..).ok_or(..)?; match direction { .. }? }`
  - Checked: Not run
- [05]: Feature `iterator_try_collect`
  - Gate source: `library/core/src/iter/traits/iterator.rs:2189`
  - Issue: 94047
  - State: Open, no FCP label
  - Site: `crates/codegen/src/description.rs:128`, `:137`
  - Hand-written form: `.collect::<Result<Vec<_>, _>>()?`
  - Replacement: `.try_collect::<Vec<_>>()?`
  - Checked: Compiled
- [06]: Feature `iterator_try_collect`
  - Gate source: same
  - Issue: 94047
  - State: same
  - Site: `xtask/src/lib.rs:77`
  - Hand-written form: `.collect::<io::Result<Vec<_>>>()?`
  - Replacement: `.try_collect::<Vec<_>>()?`
  - Checked: Compiled
- [07]: Feature `iterator_try_collect`
  - Gate source: same
  - Issue: 94047
  - State: same
  - Site: `crates/codegen/src/typescript/builders.rs:47`, `tests/src/metrics.rs:91`
  - Hand-written form: `.collect()` into the `Result<Vec<_>, _>` and `Result<BTreeMap<_, _>, _>` return types
  - Replacement: `.try_collect()`
  - Checked: Not run
- [08]: Feature `iterator_try_collect`
  - Gate source: same
  - Issue: 94047
  - State: same
  - Site: `crates/zirbana/tests/emit.rs:28`, `:37`
  - Hand-written form: `.collect::<io::Result<Vec<_>>>()?`
  - Replacement: `.try_collect::<Vec<_>>()?`
  - Checked: Not run
- [09]: Feature `deref_patterns`
  - Gate source: `unstable.rs:493`
  - Issue: 87121
  - State: Open, `S-tracking-design-concerns`
  - Site: `crates/zirbana/src/commands/emit.rs:19`
  - Hand-written form: `Output { status: _, stdout, stderr: _ } if stdout.is_empty()`
  - Replacement: `Output { status: _, stdout: [], stderr: _ }`, `Vec` being `DerefPure` (`library/alloc/src/vec/mod.rs:4106`)
  - Checked: Compiled
- [10]: Feature `exit_status_error`
  - Gate source: `library/std/src/process.rs:1519`
  - Issue: 84908
  - State: Open, no FCP label
  - Site: `crates/zirbana/src/commands/emit.rs:17-18`
  - Hand-written form: `match ..output()? { Output { status, .. } if !status.success() => Err(EngineError::Failed { status }) }`
  - Replacement: `Output::exit_ok(self) -> Result<Output, ExitStatusError>` (`process.rs:1520`), the error printing `process exited unsuccessfully: {status}` (`process.rs:2162-2164`) with `code()` and `into_status()` (`:2117`, `:2149`)
  - Checked: Compiled
- [11]: Feature `yeet_expr`
  - Gate source: `unstable.rs:804`
  - Issue: 96373
  - State: Open, "experimental", no labels
  - Site: `crates/types/src/keep.rs:135`
  - Hand-written form: `=> return Err(Refusal::Value { rule: Rule::Http, found: value })` inside a `match`
  - Replacement: `=> do yeet Refusal::Value { rule: Rule::Http, found: value }`
  - Checked: Compiled
- [12]: Feature `anonymous_lifetime_in_impl_trait`
  - Gate source: `unstable.rs:234`
  - Issue: None
  - State: No tracking issue (`None` in `unstable.rs`)
  - Site: `crates/types/src/local.rs:134`
  - Hand-written form: `fn repeated<'local, const KIND: Kind>(ids: impl Iterator<Item = &'local Id<KIND>>)`
  - Replacement: `fn repeated<const KIND: Kind>(ids: impl Iterator<Item = &Id<KIND>>)`; without the gate rustc refuses with E0658 "anonymous lifetimes in `impl Trait` are unstable"
  - Checked: Compiled, and refused without the gate
- [13]: Feature `default_field_values`
  - Gate source: `unstable.rs:489`
  - Issue: 132162
  - State: Open, no FCP label
  - Site: `crates/types/src/keep.rs:20-31` with `tests/src/local.rs:185`, `:173-179`, `:246`, `:291`
  - Hand-written form: `const KEEP: Keep = Keep { start: None, .. }` and `..KEEP` in each row
  - Replacement: `pub start: Option<Start> = None` per field of `Keep`, rows writing `Keep { attempts: Some(..), .. }`; `tests/src/lib.rs` and `crates/types/src/lib.rs` each enable the gate
  - Checked: Compiled (shape only)
- [14]: Feature `default_field_values`
  - Gate source: same
  - Issue: 132162
  - State: same
  - Site: `crates/types/src/local.rs:41-56`, `:62-88` with `tests/src/local.rs:27-47`, `:61-93`, `:280-292`
  - Hand-written form: Literals of `Container` and `Daemon` stating `binary: None, scope: None, env: BTreeMap::new(), cwd: None, user: None, limits: None, after: Vec::new(), logs: None`
  - Replacement: Defaults `= None`, `= BTreeMap::new()`, `= Vec::new()` on those fields, literals stating the fields a row decides and `..`
  - Checked: Not run
- [15]: Feature `iter_intersperse`
  - Gate source: `library/core/src/iter/mod.rs:417`, `Iterator::intersperse` at `iterator.rs:711`
  - Issue: 79524
  - State: Open, `disposition-merge`, `finished-final-comment-period`, `S-tracking-design-concerns`
  - Site: `crates/types/src/refusal.rs:45-48`
  - Hand-written form: `split_first`, write the first, then `try_for_each(\|refusal\| write!(formatter, "\n{refusal}"))`
  - Replacement: `_0.iter().map(\|refusal\| refusal as &dyn fmt::Display).intersperse(&"\n").try_for_each(\|item\| write!(formatter, "{item}"))`
  - Checked: Compiled
- [16]: Feature `stmt_expr_attributes`
  - Gate source: `unstable.rs:750`
  - Issue: 15701
  - State: Open, `S-tracking-design-concerns`
  - Site: `crates/zirbana/tests/emit.rs:25`, covering `:34` and `:35`
  - Hand-written form: `#[expect(clippy::disallowed_methods)]` on the whole test function
  - Replacement: The `expect` on the `let document` statement (lint attributes on statements are stable) and on the `serde_json::from_slice` expression at `:35` (needs the gate)
  - Checked: Not run

- Row 01 type inference: a `try` block whose every `?` has one error type infers its own type on this nightly; `probe/p2.rs` compiled `(try { ..?; ..? }).or_else(|source| ..)` with no annotation
- Row 09 ordering: arm `:18` (`!status.success()`) stays first, since a failed definition can print nothing
- Row 10 type change: `EngineError::Failed { status: ExitStatus }` (`crates/zirbana/src/main.rs:44`) holds `ExitStatusError` as its `source` after the change, and its message at `main.rs:43` prints `{status}` today
- Row 12 lint: `single_use_lifetimes` is denied in `Cargo.toml:103`, and `'local` is used once
- Row 13 serde: `#[derive(Deserialize)]` reads no field default; a field default changes only Rust literals and `#[derive(Default)]`
- Row 15 is the only join in the code; `crates/codegen/src/typescript/builders.rs:33` joins through genco's own `join`, and `xtask/src/lib.rs:36` writes a prefix per path, not a separator

### [11.2]-[ENABLED]

| [INDEX] | [FEATURE]              | [ENABLED_AT]                                                                                         |
| :-----: | :--------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `adt_const_params`     | `crates/types/src/lib.rs:2`, read at `identity.rs:3`, `:23`, `:36`                                   |
|  [02]   | `error_reporter`       | `crates/zirbana/src/main.rs:3`, `xtask/src/main.rs:3`                                                |
|  [03]   | `default_field_values` | `crates/worker/src/lib.rs:2`, `crates/worker/tests/decisions.rs:2`, read at `decisions.rs:17`, `:19` |

Gate source, issue, and state of each feature:

| [INDEX] | [FEATURE]              | [GATE_SOURCE]                  | [ISSUE] | [STATE]                    |
| :-----: | :--------------------- | :----------------------------- | :------ | :------------------------- |
|  [01]   | `adt_const_params`     | `unstable.rs:370`              | 95174   | Open, `F-adt_const_params` |
|  [02]   | `error_reporter`       | `library/std/src/error.rs:220` | 90172   | Open, no FCP label         |
|  [03]   | `default_field_values` | `unstable.rs:489`              | 132162  | Open                       |

### [11.3]-[NO_SITE]

Each row was checked against every `.rs` file of `crates/types`, `crates/codegen`, `crates/zirbana`, `crates/worker`, `xtask`, and `tests/src` with `rg` for the form the feature replaces.

- [01]: Feature `try_blocks_heterogeneous`
  - Gate source: `unstable.rs:770`
  - Issue: 149488
  - State: Open, "Experimental Tracking Issue"
  - Why no site: No chain of `?` over 2 error types outside a function body
- [02]: Feature `iter_array_chunks`
  - Gate source: `library/core/src/iter/mod.rs:385`
  - Issue: 100450
  - State: Open
  - Why no site: No fixed-size grouping
- [03]: Feature `array_try_map`
  - Gate source: `library/core/src/array/drain.rs:16`, `array/mod.rs:642`
  - Issue: 79711
  - State: Open
  - Why no site: No array mapped through a fallible step
- [04]: Feature `exhaustive_patterns`
  - Gate source: `unstable.rs:519`
  - Issue: 51085
  - State: Open, `S-tracking-needs-summary`
  - Why no site: No match over `Result<_, !>` or another uninhabited type
- [05]: Feature `box_patterns`
  - Gate source: `removed.rs:70`
  - Issue: 29641
  - State: Removed in 1.100, "superseded by `deref_patterns`"
  - Why no site: No `Box` in the code
- [06]: Feature `string_deref_patterns`
  - Gate source: `removed.rs:294`
  - Issue: 87121
  - State: Removed in 1.94, "superseded by `deref_patterns`"
  - Why no site: Feature gone; `identity.rs:16` matches `as_bytes()` of a `&str`, which no deref pattern reaches
- [07]: Feature `try_trait_v2`
  - Gate source: `library/core/src/result.rs:2169`
  - Issue: 84277
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No type of the crate implements `Try`
- [08]: Feature `type_alias_impl_trait`
  - Gate source: `unstable.rs:772`
  - Issue: 63063
  - State: Open, `S-tracking-blocked`
  - Why no site: No foreign error kept unnameable, no alias of an opaque type
- [09]: Feature `impl_trait_in_assoc_type`
  - Gate source: `unstable.rs:601`
  - Issue: 63063
  - State: Open, `S-tracking-blocked`
  - Why no site: No trait impl with an associated future or iterator
- [10]: Feature `return_type_notation`
  - Gate source: `unstable.rs:723`
  - Issue: 109417
  - State: Open, `S-tracking-impl-incomplete`
  - Why no site: No `async fn` in a trait
- [11]: Feature `associated_type_defaults`
  - Gate source: `unstable.rs:396`
  - Issue: 29661
  - State: Open, `S-tracking-needs-summary`
  - Why no site: No trait declared
- [12]: Feature `generic_const_exprs`
  - Gate source: `unstable.rs:582` (incomplete)
  - Issue: 76560
  - State: Open, `S-tracking-impl-incomplete`
  - Why no site: No const parameter used in an expression
- [13]: Feature `unsized_const_params`
  - Gate source: `unstable.rs:786` (incomplete)
  - Issue: 128028
  - State: Open
  - Why no site: `Kind` is a sized enum (`identity.rs:23-29`)
- [14]: Feature `const_trait_impl`
  - Gate source: `unstable.rs:465`
  - Issue: 143874
  - State: Open, `S-tracking-needs-design-proposal`
  - Why no site: Const sites call `NonZero::new(..).unwrap()` alone, stable (`tests/src/local.rs:174`, `:176`, `decisions.rs:17`)
- [15]: Feature `const_cmp`
  - Gate source: `library/core/src/mem/alignment.rs:331`
  - Issue: 143800
  - State: Open, `S-tracking-unimplemented`
  - Why no site: No comparison in a const context
- [16]: Feature `derive_coerce_pointee`
  - Gate source: `library/core/src/marker.rs:1339`
  - Issue: 123430
  - State: Open, `S-tracking-blocked`
  - Why no site: No smart pointer type
- [17]: Feature `macro_metavar_expr`
  - Gate source: `unstable.rs:636`
  - Issue: 83527
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No `macro_rules!`
- [18]: Feature `macro_metavar_expr_concat`
  - Gate source: `unstable.rs:638`
  - Issue: 124225
  - State: Open, `S-tracking-unimplemented`
  - Why no site: No `macro_rules!`
- [19]: Feature `macro_derive`
  - Gate source: `unstable.rs:632`
  - Issue: 143549
  - State: Open, `S-tracking-needs-to-bake`
  - Why no site: No `macro_rules!`
- [20]: Feature `macro_attr`
  - Gate source: `unstable.rs:630`
  - Issue: 143547
  - State: Open, `S-tracking-needs-to-bake`
  - Why no site: No `macro_rules!`
- [21]: Feature `super_let`
  - Gate source: `unstable.rs:754`
  - Issue: 139076
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No temporary that must outlive its block
- [22]: Feature `trait_alias`
  - Gate source: `unstable.rs:760`
  - Issue: 41517
  - State: Open, `S-tracking-needs-summary`
  - Why no site: No bound repeated across signatures
- [23]: Feature `type_changing_struct_update`
  - Gate source: `unstable.rs:775`
  - Issue: 86555
  - State: Open, `S-tracking-needs-summary`
  - Why no site: No struct update across type parameters
- [24]: Feature `unboxed_closures`, `fn_traits`
  - Gate source: `unstable.rs:334`, `library/core/src/ops/function.rs:78`
  - Issue: 29625
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No `Fn*` implemented by hand
- [25]: Feature `async_fn_traits`
  - Gate source: `library/core/src/ops/async_function.rs:13`
  - Issue: None
  - State: Internal, `issue = "none"`
  - Why no site: No async code
- [26]: Feature `async_iterator`
  - Gate source: `library/std/src/lib.rs:520`
  - Issue: 79024
  - State: Open
  - Why no site: No async code
- [27]: Feature `gen_blocks`
  - Gate source: `unstable.rs:579`
  - Issue: 117078
  - State: Open
  - Why no site: No hand-written `Iterator` impl; `local.rs:133-160` and `decisions.rs:73-76` are adapter chains
- [28]: Feature `pattern_types`
  - Gate source: `library/std/src/lib.rs:645`
  - Issue: 123646
  - State: Open, `S-tracking-perma-unstable`
  - Why no site: Ranges held by `NonZero` and `nutype`
- [29]: Feature `inherent_associated_types`
  - Gate source: `unstable.rs:609` (incomplete)
  - Issue: 8995
  - State: Open, `S-tracking-impl-incomplete`
  - Why no site: No associated type
- [30]: Feature `non_lifetime_binders`
  - Gate source: `unstable.rs:692` (incomplete)
  - Issue: 108185
  - State: Open, `S-tracking-impl-incomplete`
  - Why no site: No higher-ranked type bound
- [31]: Feature `negative_impls`
  - Gate source: `unstable.rs:682`
  - Issue: 68318
  - State: Open, `S-tracking-impl-incomplete`
  - Why no site: No trait opted out
- [32]: Feature `auto_traits`
  - Gate source: `unstable.rs:303`
  - Issue: 13231
  - State: Open, `S-tracking-perma-unstable`
  - Why no site: No marker trait
- [33]: Feature `specialization`, `min_specialization`
  - Gate source: `unstable.rs:743` (incomplete), `:650`
  - Issue: 31844
  - State: Open, `S-tracking-design-concerns`, `S-tracking-needs-deep-research`
  - Why no site: No overlapping impls
- [34]: Feature `custom_inner_attributes`
  - Gate source: `unstable.rs:482`
  - Issue: 54726
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No tool inner attribute
- [35]: Feature `test` (`#[bench]`)
  - Gate source: `library/test/src/lib.rs:17`
  - Issue: 50297
  - State: Open, `S-tracking-design-concerns`
  - Why no site: No benchmark; `STANDARD.md` section 04 measures with `cargo build --timings`, `cargo bloat`, `cargo llvm-lines`
- [36]: Feature `custom_test_frameworks`
  - Gate source: `unstable.rs:484`
  - Issue: 50297
  - State: Open, `S-tracking-design-concerns`
  - Why no site: Tests run under libtest and nextest
- [37]: Feature `process_exitcode_internals`
  - Gate source: `library/std/src/process.rs:2297`
  - Issue: None
  - State: Perma-unstable, "exposed only for libstd"
  - Why no site: `ExitCode::to_i32` is `#[doc(hidden)]`; sysexits owns the status
- [38]: Feature `exitcode_exit_method`
  - Gate source: `library/std/src/process.rs:2282`
  - Issue: 97100
  - State: Open
  - Why no site: No `process::exit` (clippy `exit` denied, `Cargo.toml:124`)
- [39]: Feature `error_generic_member_access`
  - Gate source: `library/core/src/error.rs:258`
  - Issue: 99301
  - State: Open
  - Why no site: No error provides a member by type
- [40]: Feature `error_iter` (`Error::sources`)
  - Gate source: `library/core/src/error.rs:421`
  - Issue: 58520
  - State: Open
  - Why no site: Chains are walked by `Report` (`main.rs:65`, `xtask/src/main.rs:18`), no hand loop over `source()`
- [41]: Feature `file_buffered`
  - Gate source: `library/std/src/fs.rs:619`
  - Issue: 130804
  - State: Open
  - Why no site: Refused by `clippy.toml:162-163` in favor of `fs_err`
- [42]: Feature `once_cell_try`
  - Gate source: `library/std/src/sync/once_lock.rs:425`
  - Issue: 109737
  - State: Open, `proposed-final-comment-period`, `disposition-merge`
  - Why no site: No `OnceLock` or `OnceCell`
- [43]: Feature `slice_partition_dedup`
  - Gate source: `library/core/src/slice/mod.rs:3711`
  - Issue: 54279
  - State: Open
  - Why no site: No dedup
- [44]: Feature `btree_cursors`
  - Gate source: `library/alloc/src/collections/btree/map.rs:2904`
  - Issue: 107540
  - State: Open
  - Why no site: No ordered-map walk from a key
- [45]: Feature `iter_next_chunk`, `iter_map_windows`, `try_find`, `iterator_try_reduce`, `iter_collect_into`, `exact_size_is_empty`
  - Gate source: `iterator.rs:112`, `:3083`, `:2802`, `:2262`; `exact_size.rs:147`
  - Issue: 98326, 87155, 63178, 87053, 94780, 35428
  - State: Open
  - Why no site: No site; `local.rs:135-142` counts with `fold` into a `BTreeMap`, which no member above names
- [46]: Feature `never_patterns`, `guard_patterns`, `explicit_tail_calls`, `ergonomic_clones`
  - Gate source: `unstable.rs:684`, `:593`, `:523`, `:515` (all incomplete)
  - Issue: 118155, 129967, 112788, 132290
  - State: Open
  - Why no site: No site

### [11.4]-[STABLE]

`nightly-2026-11-23` is release 1.102.0-nightly, so 1.101 is the release before it.

- [01]: Feature `let_chains`
  - Stable in: 1.88
  - Source: `accepted.rs:286`, issue 53667 closed 2025-04-22
  - Use or site: No site needing one
- [02]: Feature `if_let_guard`
  - Stable in: 1.95
  - Source: `accepted.rs:255`, issue 51114 closed 2026-02-27
  - Use or site: `crates/types/src/keep.rs:132-136` can be `Some(digits) if digits.bytes().all(..) && let Ok(port) = digits.parse() => Some(port)`, compiled in `probe/probe.rs`; today the tuple parses before it tests the digits
- [03]: Feature `never_type`
  - Stable in: 1.100
  - Source: `accepted.rs:339`, issue 35121 closed 2026-08-24
  - Use or site: `clippy.toml:288` already refuses `Infallible` for `!`; no site
- [04]: Feature `min_exhaustive_patterns`
  - Stable in: 1.82
  - Source: `accepted.rs:320`
  - Use or site: No site
- [05]: Feature `assert_matches`
  - Stable in: 1.96
  - Source: `library/core/src/macros/mod.rs:170-172`, re-exported `library/std/src/lib.rs:783-784`
  - Use or site: Not in the prelude: `use std::assert_matches;` or the path `std::assert_matches!`. Accepts a guard and a message (`mod.rs:173-197`). Sites in section 07.5
- [06]: Feature `debug_closure_helpers` (`fmt::from_fn`)
  - Stable in: 1.101
  - Source: `library/core/src/fmt/builders.rs:212`
  - Use or site: In use, no gate: `crates/types/src/refusal.rs:45`, `xtask/src/lib.rs:36`
- [07]: Feature `bool_to_result` (`bool::ok_or`, `ok_or_else`)
  - Stable in: 1.98
  - Source: `library/core/src/bool.rs:98`, `:101`, `:128`
  - Use or site: In use at `xtask/src/lib.rs:70`, `xtask/tests/check.rs:17`, `crates/worker/src/decisions.rs:83`. Sites still writing `.then_some(()).ok_or..`: `crates/zirbana/src/commands/emit.rs:22`, `crates/types/src/keep.rs:146-148`, `crates/zirbana/tests/emit.rs:16`
- [08]: Feature `result_option_map_or_default`
  - Stable in: 1.98
  - Source: `library/core/src/option.rs:1300`, `result.rs:925`
  - Use or site: In use at `tests/src/local.rs:379`
- [09]: Feature `str_from_utf16_endian`
  - Stable in: 1.98
  - Source: `library/alloc/src/string.rs:804`
  - Use or site: No site
- [10]: Feature `os_str_display`
  - Stable in: 1.87
  - Source: `library/std/src/ffi/mod.rs:203`
  - Use or site: No site
- [11]: Feature `path_add_extension`
  - Stable in: 1.91
  - Source: `library/std/src/path.rs:1728`
  - Use or site: No site; `builders.rs:45` sets `.ts` on a module path holding no extension, where `with_extension` is the same
- [12]: Feature `lazy_get`
  - Stable in: 1.94
  - Source: `library/std/src/sync/lazy_lock.rs:176`
  - Use or site: No site
- [13]: Feature `strict_overflow_ops`
  - Stable in: 1.91
  - Source: `library/core/src/num/uint_macros.rs:1067`
  - Use or site: No site
- [14]: Feature `btree_extract_if`
  - Stable in: 1.91
  - Source: `library/alloc/src/collections/btree/map.rs:1637`
  - Use or site: No site; `description.rs:123` takes named entries out with `remove_entry`, then reads the rest
- [15]: Feature `hash_extract_if`
  - Stable in: 1.88
  - Source: `library/std/src/collections/hash/map.rs:814`
  - Use or site: No site
- [16]: Feature `get_many_mut` (`get_disjoint_mut`)
  - Stable in: 1.86
  - Source: `library/alloc/src/slice.rs:25`
  - Use or site: No site
- [17]: Feature `array_windows`
  - Stable in: 1.94
  - Source: `library/core` `stable(feature = "array_windows", since = "1.94.0")`
  - Use or site: No site
- [18]: Feature `unwrap_infallible` (`into_ok`)
  - Stable in: 1.101
  - Source: `library/core/src/result.rs:1353`
  - Use or site: No site
- [19]: Feature `cfg_select`
  - Stable in: 1.95
  - Source: `library/core` `stable(feature = "cfg_select", since = "1.95.0")`
  - Use or site: No site; `clippy.toml:53` names it in place of `cfg_if`
- [20]: Feature `anonymous_pipe` (`io::pipe`)
  - Stable in: 1.87
  - Source: `library/std` `stable(feature = "anonymous_pipe", since = "1.87.0")`
  - Use or site: In use at `crates/zirbana/tests/emit.rs:82`
- [21]: Feature `nonzero_ops`
  - Stable in: 1.102 (this nightly)
  - Source: `library/core/src/nonzero.rs:1356` `since = "CURRENT_RUSTC_VERSION"`, issue 84186 closed 2026-11-22
  - Use or site: Stable on this nightly, not in 1.101; no site

## [12]-[METADATA]

Every crate this file names, at its newest release: license against the `allow` list of `deny.toml`, default features, the count of direct normal dependencies with default features off (a macro crate counted), and a second version of a crate `Cargo.lock` holds:

| [INDEX] | [CRATE]                    | [NEWEST]                  | [PUBLISHED] | [LICENSE]                                               |
| :-----: | :------------------------- | :------------------------ | :---------- | :------------------------------------------------------ |
|  [01]   | `thiserror`                | 2.0.21                    | 2026-09-23  | MIT OR Apache-2.0                                       |
|  [02]   | `serde`                    | 1.0.229                   | 2026-07-18  | MIT OR Apache-2.0                                       |
|  [03]   | `serde_json`               | 1.0.154                   | 2026-10-11  | MIT OR Apache-2.0                                       |
|  [04]   | `serde_path_to_error`      | 0.1.20                    | 2025-09-15  | MIT OR Apache-2.0                                       |
|  [05]   | `syn`                      | 3.0.10                    | 2026-11-09  | MIT OR Apache-2.0                                       |
|  [06]   | `cargo_metadata`           | 0.23.1                    | 2025-11-12  | MIT                                                     |
|  [07]   | `fs-err`                   | 3.3.2                     | 2026-10-04  | MIT OR Apache-2.0                                       |
|  [08]   | `ignore`                   | 0.4.35                    | 2026-11-22  | Unlicense OR MIT                                        |
|  [09]   | `derive_more`              | 2.1.1                     | 2025-12-22  | MIT                                                     |
|  [10]   | `nutype`                   | 0.8.0                     | 2026-09-20  | MIT                                                     |
|  [11]   | `newtype-uuid`             | 1.4.0                     | 2026-07-28  | MIT OR Apache-2.0                                       |
|  [12]   | `jiff`                     | 1.0.2                     | 2026-11-21  | Unlicense OR MIT                                        |
|  [13]   | `croner`                   | 5.0.0                     | 2026-11-21  | MIT                                                     |
|  [14]   | `bytesize`                 | 2.7.0                     | 2026-08-02  | Apache-2.0                                              |
|  [15]   | `schemars`                 | 1.2.3                     | 2026-10-12  | MIT                                                     |
|  [16]   | `clap`                     | 4.6.9                     | 2026-11-20  | MIT OR Apache-2.0                                       |
|  [17]   | `sysexits`                 | 0.13.0                    | 2026-02-28  | Apache-2.0 OR MIT                                       |
|  [18]   | `heck`                     | 0.5.0                     | 2024-03-12  | MIT OR Apache-2.0                                       |
|  [19]   | `genco`                    | 0.20.1                    | 2026-11-21  | MIT OR Apache-2.0                                       |
|  [20]   | `nonempty-collections`     | 1.4.0                     | 2026-07-28  | MIT                                                     |
|  [21]   | `validated`                | 1.0.0                     | 2025-06-30  | MIT                                                     |
|  [22]   | `serde_json_canonicalizer` | 0.4.1                     | 2026-10-13  | MIT                                                     |
|  [23]   | `serde_jcs`                | 0.4.0                     | 2026-11-22  | MIT OR Apache-2.0                                       |
|  [24]   | `json-canon`               | 0.1.3                     | 2023-05-13  | Apache-2.0                                              |
|  [25]   | `canonical_json`           | 0.7.0                     | 2026-04-28  | MIT                                                     |
|  [26]   | `olpc-cjson`               | 0.1.4                     | 2024-10-10  | MIT OR Apache-2.0                                       |
|  [27]   | `bounded-integer`          | 0.6.2                     | 2026-07-17  | ISC                                                     |
|  [28]   | `strum`                    | 0.28.0                    | 2026-02-22  | MIT                                                     |
|  [29]   | `enum-map`                 | 3.1.0                     | 2026-07-21  | MIT OR Apache-2.0                                       |
|  [30]   | `serde_with`               | 3.25.0                    | 2026-11-19  | MIT OR Apache-2.0                                       |
|  [31]   | `indexmap`                 | 2.14.2                    | 2026-09-05  | Apache-2.0 OR MIT                                       |
|  [32]   | `itertools`                | 0.15.0                    | 2026-06-16  | MIT OR Apache-2.0                                       |
|  [33]   | `parse-display`            | 0.11.0                    | 2026-05-04  | MIT OR Apache-2.0                                       |
|  [34]   | `eserde`                   | 0.1.7                     | 2025-06-24  | Apache-2.0 OR MIT                                       |
|  [35]   | `convert_case`             | 0.12.0                    | 2026-08-27  | MIT                                                     |
|  [36]   | `http`                     | 1.5.0                     | 2026-07-29  | MIT OR Apache-2.0                                       |
|  [37]   | `nix`                      | 0.32.0                    | 2026-11-17  | MIT                                                     |
|  [38]   | `camino`                   | 1.2.6                     | 2026-09-15  | MIT OR Apache-2.0                                       |
|  [39]   | `tempfile`                 | 3.27.0                    | 2026-03-11  | MIT OR Apache-2.0                                       |
|  [40]   | `dunce`                    | 1.0.5                     | 2024-08-04  | CC0-1.0 OR MIT-0 OR Apache-2.0                          |
|  [41]   | `process-wrap`             | 11.0.0                    | 2026-11-24  | Apache-2.0 OR MIT                                       |
|  [42]   | `serde-saphyr`             | 3.0.0-rc.1, stable 2.2.0  | 2026-11-18  | MIT OR Apache-2.0                                       |
|  [43]   | `xxhash-rust`              | 0.8.21                    | 2026-11-15  | BSL-1.0                                                 |
|  [44]   | `sha2`                     | 0.11.1                    | 2026-10-12  | MIT OR Apache-2.0                                       |
|  [45]   | `blake3`                   | 1.8.7                     | 2026-08-20  | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception |
|  [46]   | `uuid`                     | 1.29.3                    | 2026-11-17  | Apache-2.0 OR MIT                                       |
|  [47]   | `mti`                      | 1.1.2                     | 2026-10-19  | MIT OR Apache-2.0                                       |
|  [48]   | `type-safe-id`             | 0.3.4                     | 2026-11-05  | MIT OR Apache-2.0                                       |
|  [49]   | `opentelemetry`            | 0.33.1                    | 2026-10-09  | Apache-2.0                                              |
|  [50]   | `specta`                   | 2.0.0-rc.28, stable 1.0.5 | 2026-11-05  | MIT                                                     |
|  [51]   | `serde-reflection`         | 0.7.0                     | 2026-11-17  | MIT OR Apache-2.0                                       |
|  [52]   | `serde-generate`           | 0.35.0                    | 2026-11-17  | MIT OR Apache-2.0                                       |
|  [53]   | `ts-rs`                    | 12.0.1                    | 2026-01-31  | MIT                                                     |
|  [54]   | `typify`                   | 0.10.1                    | 2026-11-16  | Apache-2.0                                              |
|  [55]   | `argh`                     | 0.1.19                    | 2026-03-16  | BSD-3-Clause                                            |
|  [56]   | `bpaf`                     | 0.9.29                    | 2026-11-12  | MIT OR Apache-2.0                                       |
|  [57]   | `russh`                    | 0.65.4                    | 2026-11-21  | Apache-2.0                                              |
|  [58]   | `async-ssh2-tokio`         | 0.14.0                    | 2026-11-20  | Not an SPDX expression on crates.io                     |
|  [59]   | `object_store`             | 0.14.2                    | 2026-09-15  | MIT/Apache-2.0                                          |
|  [60]   | `age`                      | 0.12.1                    | 2026-07-14  | MIT OR Apache-2.0                                       |
|  [61]   | `gix`                      | 0.91.0                    | 2026-11-22  | MIT OR Apache-2.0                                       |
|  [62]   | `rmcp`                     | 3.11.0                    | 2026-11-17  | Apache-2.0                                              |
|  [63]   | `kube`                     | 5.1.0                     | 2026-11-12  | Apache-2.0                                              |
|  [64]   | `hcl-rs`                   | 0.20.0                    | 2026-10-29  | MIT OR Apache-2.0                                       |

Allowed, default features, and deps of each crate:

| [INDEX] | [CRATE]                    | [ALLOWED] | [DEFAULT_FEATURES]                                                                 | [DEPS] |
| :-----: | :------------------------- | :-------: | :--------------------------------------------------------------------------------- | :----: |
|  [01]   | `thiserror`                |    Yes    | `std`                                                                              |   1    |
|  [02]   | `serde`                    |    Yes    | `std`                                                                              |   1    |
|  [03]   | `serde_json`               |    Yes    | `std`                                                                              |   5    |
|  [04]   | `serde_path_to_error`      |    Yes    | None                                                                               |   3    |
|  [05]   | `syn`                      |    Yes    | `derive`, `parsing`, `printing`, `clone-impls`, `proc-macro`                       |   2    |
|  [06]   | `cargo_metadata`           |    Yes    | None                                                                               |   6    |
|  [07]   | `fs-err`                   |    Yes    | None                                                                               |   0    |
|  [08]   | `ignore`                   |    Yes    | None                                                                               |   8    |
|  [09]   | `derive_more`              |    Yes    | `std`                                                                              |   1    |
|  [10]   | `nutype`                   |    Yes    | `std`                                                                              |   1    |
|  [11]   | `newtype-uuid`             |    Yes    | `uuid/default`, `std`                                                              |   1    |
|  [12]   | `jiff`                     |    Yes    | `std`, `tz-system`, `tz-fat`, 3 `tzdb-*`, `perf-inline`                            |   4    |
|  [13]   | `croner`                   |    Yes    | `std`, `chrono`                                                                    |   0    |
|  [14]   | `bytesize`                 |    Yes    | `std`                                                                              |   0    |
|  [15]   | `schemars`                 |    Yes    | `derive`, `std`                                                                    |   4    |
|  [16]   | `clap`                     |    Yes    | `std`, `color`, `help`, `usage`, `error-context`, `suggestions`                    |   1    |
|  [17]   | `sysexits`                 |    Yes    | `std`                                                                              |   0    |
|  [18]   | `heck`                     |    Yes    | None                                                                               |   0    |
|  [19]   | `genco`                    |    Yes    | `std`, `alloc`                                                                     |   3    |
|  [20]   | `nonempty-collections`     |    Yes    | None                                                                               |   0    |
|  [21]   | `validated`                |    Yes    | None                                                                               |   1    |
|  [22]   | `serde_json_canonicalizer` |    Yes    | None                                                                               |   3    |
|  [23]   | `serde_jcs`                |    Yes    | None                                                                               |   4    |
|  [24]   | `json-canon`               |    Yes    | None                                                                               |   3    |
|  [25]   | `canonical_json`           |    Yes    | None                                                                               |   5    |
|  [26]   | `olpc-cjson`               |    Yes    | None                                                                               |   3    |
|  [27]   | `bounded-integer`          |    Yes    | None                                                                               |   0    |
|  [28]   | `strum`                    |    Yes    | `std`                                                                              |   0    |
|  [29]   | `enum-map`                 |    Yes    | `derive`                                                                           |   0    |
|  [30]   | `serde_with`               |    Yes    | `std`, `macros`                                                                    |   1    |
|  [31]   | `indexmap`                 |    Yes    | `std`                                                                              |   2    |
|  [32]   | `itertools`                |    Yes    | `use_std`                                                                          |   1    |
|  [33]   | `parse-display`            |    Yes    | `std`                                                                              |   1    |
|  [34]   | `eserde`                   |    Yes    | `derive`                                                                           |   4    |
|  [35]   | `convert_case`             |    Yes    | None                                                                               |   1    |
|  [36]   | `http`                     |    Yes    | `std`                                                                              |   2    |
|  [37]   | `nix`                      |    Yes    | Section 10                                                                         |   —    |
|  [38]   | `camino`                   |    Yes    | None                                                                               |   0    |
|  [39]   | `tempfile`                 |    Yes    | `getrandom`                                                                        |   4    |
|  [40]   | `dunce`                    |    Yes    | None                                                                               |   0    |
|  [41]   | `process-wrap`             |    Yes    | `creation-flags`, `job-object`, `kill-on-drop`, `process-group`, `process-session` |   0    |
|  [42]   | `serde-saphyr`             |    Yes    | `serialize`, `deserialize`, `comments`                                             |   1    |
|  [43]   | `xxhash-rust`              |    Yes    | None                                                                               |   0    |
|  [44]   | `sha2`                     |    Yes    | `alloc`, `oid`                                                                     |   3    |
|  [45]   | `blake3`                   |    Yes    | `std`                                                                              |   4    |
|  [46]   | `uuid`                     |    Yes    | `std`                                                                              |   0    |
|  [47]   | `mti`                      |    Yes    | None                                                                               |   2    |
|  [48]   | `type-safe-id`             |    Yes    | None                                                                               |   4    |
|  [49]   | `opentelemetry`            |    Yes    | `trace`, `metrics`, `logs`, `internal-logs`, `futures`                             |   1    |
|  [50]   | `specta`                   |    Yes    | `std`                                                                              |   0    |
|  [51]   | `serde-reflection`         |    Yes    | `json`                                                                             |   5    |
|  [52]   | `serde-generate`           |    Yes    | Eleven language features                                                           |   5    |
|  [53]   | `ts-rs`                    |    Yes    | `serde-compat`                                                                     |   2    |
|  [54]   | `typify`                   |    Yes    | `macro`                                                                            |   1    |
|  [55]   | `argh`                     |    Yes    | `help`, `serde`                                                                    |   2    |
|  [56]   | `bpaf`                     |    Yes    | None                                                                               |   0    |
|  [57]   | `russh`                    |    Yes    | `flate2`, `aws-lc-rs`, `rsa`                                                       |   59   |
|  [58]   | `async-ssh2-tokio`         |    No     | `aws-lc-rs`                                                                        |   5    |
|  [59]   | `object_store`             |    Yes    | `fs`                                                                               |   15   |
|  [60]   | `age`                      |    Yes    | None                                                                               |   24   |
|  [61]   | `gix`                      |    Yes    | Ten features, `max-performance` and `comfort` among them                           |   35   |
|  [62]   | `rmcp`                     |    Yes    | `base64`, `macros`, `server`                                                       |   16   |
|  [63]   | `kube`                     |    Yes    | `client`, `rustls-tls`, `ring`                                                     |   2    |
|  [64]   | `hcl-rs`                   |    Yes    | None                                                                               |   6    |

Second version of each crate:

| [INDEX] | [CRATE]                    | [SECOND_VERSION]                                                          |
| :-----: | :------------------------- | :------------------------------------------------------------------------ |
|  [01]   | `thiserror`                | No                                                                        |
|  [02]   | `serde`                    | No                                                                        |
|  [03]   | `serde_json`               | No                                                                        |
|  [04]   | `serde_path_to_error`      | No                                                                        |
|  [05]   | `syn`                      | No                                                                        |
|  [06]   | `cargo_metadata`           | No                                                                        |
|  [07]   | `fs-err`                   | No                                                                        |
|  [08]   | `ignore`                   | No                                                                        |
|  [09]   | `derive_more`              | No                                                                        |
|  [10]   | `nutype`                   | No                                                                        |
|  [11]   | `newtype-uuid`             | `schemars` ^0.8.17 under `schemars08`                                     |
|  [12]   | `jiff`                     | No                                                                        |
|  [13]   | `croner`                   | No                                                                        |
|  [14]   | `bytesize`                 | No                                                                        |
|  [15]   | `schemars`                 | `jiff` ^0.2 under `jiff02`                                                |
|  [16]   | `clap`                     | No                                                                        |
|  [17]   | `sysexits`                 | No                                                                        |
|  [18]   | `heck`                     | No                                                                        |
|  [19]   | `genco`                    | No                                                                        |
|  [20]   | `nonempty-collections`     | No                                                                        |
|  [21]   | `validated`                | No                                                                        |
|  [22]   | `serde_json_canonicalizer` | No                                                                        |
|  [23]   | `serde_jcs`                | No                                                                        |
|  [24]   | `json-canon`               | No                                                                        |
|  [25]   | `canonical_json`           | No                                                                        |
|  [26]   | `olpc-cjson`               | No                                                                        |
|  [27]   | `bounded-integer`          | No                                                                        |
|  [28]   | `strum`                    | No, `strum_macros` reads `syn` 2                                          |
|  [29]   | `enum-map`                 | No                                                                        |
|  [30]   | `serde_with`               | `jiff` ^0.2 under `jiff_0_2`, `schemars` 0.8 and 0.9 under their features |
|  [31]   | `indexmap`                 | No                                                                        |
|  [32]   | `itertools`                | No                                                                        |
|  [33]   | `parse-display`            | No                                                                        |
|  [34]   | `eserde`                   | No                                                                        |
|  [35]   | `convert_case`             | Third version beside 0.10 and 0.11                                        |
|  [36]   | `http`                     | No                                                                        |
|  [37]   | `nix`                      | Section 10                                                                |
|  [38]   | `camino`                   | No, in `Cargo.lock`                                                       |
|  [39]   | `tempfile`                 | No, in `Cargo.lock`                                                       |
|  [40]   | `dunce`                    | No                                                                        |
|  [41]   | `process-wrap`             | No                                                                        |
|  [42]   | `serde-saphyr`             | No                                                                        |
|  [43]   | `xxhash-rust`              | No                                                                        |
|  [44]   | `sha2`                     | No                                                                        |
|  [45]   | `blake3`                   | No                                                                        |
|  [46]   | `uuid`                     | No                                                                        |
|  [47]   | `mti`                      | No                                                                        |
|  [48]   | `type-safe-id`             | `rand` ^0.9                                                               |
|  [49]   | `opentelemetry`            | `opentelemetry_sdk` names `rand` ^0.9 under a feature                     |
|  [50]   | `specta`                   | `jiff` ^0.2 under its feature                                             |
|  [51]   | `serde-reflection`         | `thiserror` ^1                                                            |
|  [52]   | `serde-generate`           | `heck` ^0.3                                                               |
|  [53]   | `ts-rs`                    | `jiff` ^0.2 under its feature                                             |
|  [54]   | `typify`                   | `schemars` 0.8                                                            |
|  [55]   | `argh`                     | No                                                                        |
|  [56]   | `bpaf`                     | No                                                                        |
|  [57]   | `russh`                    | No                                                                        |
|  [58]   | `async-ssh2-tokio`         | No                                                                        |
|  [59]   | `object_store`             | No                                                                        |
|  [60]   | `age`                      | `rand` ^0.8                                                               |
|  [61]   | `gix`                      | No                                                                        |
|  [62]   | `rmcp`                     | No                                                                        |
|  [63]   | `kube`                     | Through `k8s-openapi` 0.29.0, `jiff` ^0.2 with no feature                 |
|  [64]   | `hcl-rs`                   | No                                                                        |

- Second-version column compares each direct dependency requirement of the newest release with every version `Cargo.lock` holds
  - Column counts no transitive dependency
- `MIT/Apache-2.0` of `object_store` is the older slash form of `MIT OR Apache-2.0`

## [13]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                 | [STATES]                                                              |
| :-----: | :------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | `STANDARD.md:61`                       | `newtype-uuid` owns checked identifiers, phase 3                      |
|  [02]   | `STANDARD.md:62`                       | `jiff`, `croner`, `bytesize`: "Named, phase 1"                        |
|  [03]   | `STANDARD.md:66`                       | `proptest`: "Named, phase 4"                                          |
|  [04]   | `STANDARD.md:183`                      | One `Name` serves every kind, ids branded by kind wait for phase [03] |
|  [05]   | `STANDARD.md:27`                       | Second version of one crate fails `cargo deny`                        |
|  [06]   | `STANDARD.md:88`                       | Concern with no row is raised before code is written                  |
|  [07]   | `deny.toml:13`                         | `syn` 2 is for derive macros of `serde`, `thiserror`, and `nutype`    |
|  [08]   | `STANDARD.md:27`                       | Second version of one crate fails `cargo deny`                        |
|  [09]   | `STANDARD.md:50`                       | One external crate owns each concern, a row per concern               |
|  [10]   | `STANDARD.md:69`                       | `plist` owns property lists of launchd                                |
|  [11]   | `STANDARD.md:70`                       | `jsonrpsee` owns the session process on a Unix socket                 |
|  [12]   | `STANDARD.md:15`                       | `deny.toml` states which crate may name which dependency              |
|  [13]   | `ARCHITECTURE.md:525`                  | `bollard` speaks Docker Engine API 1.52                               |
|  [14]   | `ARCHITECTURE.md:114`, `DESIGN.md:802` | Build request holds the Dockerfile alone                              |

Fact of each line:
- [01]: `STANDARD.md:61` — It wraps a `uuid::Uuid` (`src/lib.rs:180`), and a document identity is `<kind>:<name>` text (`identity.rs:31`)
- [02]: `STANDARD.md:62` — Each is in a manifest: `crates/types/Cargo.toml:9`, `:11`, `crates/worker/Cargo.toml:13`
- [03]: `STANDARD.md:66` — `Cargo.toml` names it, and `crates/worker/Cargo.toml:18` reads it
- [04]: `STANDARD.md:183` — `Id<const KIND: Kind>` brands container and daemon ids (`identity.rs:36`)
- [05]: `STANDARD.md:27` — `kube` 5.1.0 brings `jiff` 0.2 through `k8s-openapi` 0.29.0, and `age` 0.12.1 brings `rand` 0.8
- [06]: `STANDARD.md:88` — `clippy.toml` names `camino`, `tempfile`, `dunce`, `process-wrap`, `serde-saphyr`, `tracing`, `opentelemetry`, `uuid`, and `xxhash-rust` as replacements, none with a row
- [07]: `deny.toml:13` — `serde_derive` and `thiserror-impl` read `syn` 3; `syn` 2 is for `derive_more-impl`, `kinded_macros`, `nutype_macros`
- [08]: `STANDARD.md:27` — `multiple-versions-include-dev` is unset and defaults to `false`, so `relative-path` 1.9.3 beside 2.0.3 passes through `rstest` (section 07.1)
- [09]: `STANDARD.md:50` — `nonempty-collections` and `validated` are in `Cargo.toml` and in use, with no row
- [10]: `STANDARD.md:69` — `plist` 1.10.4 requires `time` (`Cargo.toml.orig:21`), which `deny.toml:36` refuses, and brings `base64` 0.23 beside `bollard`'s 0.22
- [11]: `STANDARD.md:70` — 0.26.2 has no Unix or IPC transport (issue 907 open), its `server` feature brings `rand` 0.8 and 0.9, and `#[rpc]` renders `#[async_trait]`
- [12]: `STANDARD.md:15` — `tokio` row's `wrappers` refuses every third-party crate that names `tokio`: `bollard`, `hyper`, `tokio-util`, `jsonrpsee` (section 10.11)
- [13]: `ARCHITECTURE.md:525` — `bollard` 0.21.1 speaks 1.53 (`src/docker.rs:102`), and Engine 29.10.0 of 2026-11-16 serves 1.57
- [14]: `ARCHITECTURE.md:114`, `DESIGN.md:802` — `build_image` unwraps its body (`src/image.rs:691`, `:730`), so the Dockerfile goes as a one-entry tar archive

## [14]-[UNVERIFIED]

- Unverified: transitive dependency counts, since each count here is direct; `cargo tree -e normal --no-default-features` in a scratch crate per row settles them
- Unverified: whether the writers of rows [02] to [06] of section 06 can emit a function per annotated type
  - Read from their crates.io descriptions alone
- Unverified: whether cargo-deny 0.21.0 or 0.22.0 reads `libtest-mimic`'s license `MIT/Apache-2.0` as `MIT OR Apache-2.0`; settled by adding the crate and running `cargo deny check licenses`
- Unverified: whether `[resolver] feature-unification = "workspace"` (`.cargo/config.toml:10-11`) carries a dev-dependency's features (clap's default features from `libtest-mimic`) into `cargo build --profile dist -p zirbana`; settled by `cargo tree -e features -p zirbana --profile dist` after adding it
- Unverified: whether `clippy::unwrap_used` (denied, `Cargo.toml:132`) reports the `.unwrap()` that `rstest` `#[files]` writes into its expansion (`files.rs:627`); settled by one `#[files]` test under `cargo clippy --all-targets`
- Unverified: whether the replacements of section 11.1 pass the repository's clippy and dylint levels, settled by applying each and running `mise run gate`
  - Each compiled only under plain `rustc` in a probe file, and rows 02-04, 07-08, 14, 16 were not compiled
- Unverified: whether `snapbox::cmd::Command::from_std` keeps a stdout the caller set before `output` (`crates/zirbana/tests/emit.rs:84`); settled by reading `snapbox-1.2.2/src/cmd.rs:320-340`
- Unverified: whether a newer `datatest-stable` prerelease moves to `fancy-regex` 0.20; crates.io lists 0.3.3 as its newest, read through `https://crates.io/api/v1/crates/datatest-stable`
- Unverified: whether `clippy`'s `disallowed-macros` fires on the `#[async_trait]` that `#[rpc(server)]` renders, settled by one `#[rpc]` trait in a crate under this repository's `clippy.toml`
- Unverified: whether a WebSocket upgrade served by `serve_with_graceful_shutdown` over a `UnixStream` stays open past the 30-second first-request timeout once upgraded, settled by a live test
- Unverified: how Node, Python, and .NET clients of a declaring package's kernel open a WebSocket over a Unix socket
  - Settled by each runtime's documentation
- Unverified: `zbus` `unixexec` running `ssh <host> systemd-stdio-bridge` as the route to a machine's systemd, settled by one live test
- Unverified: a release date for `bollard` 0.22.0, from <https://github.com/fussybeaver/bollard/releases>
- Unverified: why crates.io gives `nix` a `max_stable_version` of 0.31.4 while 0.32.0 is newer and not yanked, from <https://crates.io/api/v1/crates/nix/versions>
- Unverified: commits of `dirs` in the last 90 days, from <https://codeberg.org/dirs/dirs-rs>, and of `rs-docker`, from <https://gitlab.com/kblobr/rust-docker>
- Unverified: the dependency graphs of `shiplift`, `rs-docker`, `launchd`, `jsonrpc-core`, `tower-lsp`, `lsp-server`, `async-lsp`, and `jsonrpc-v2`, which were not resolved
- Unverified: licenses across the graphs of `zbus_systemd`, `service-manager`, `libsystemd`, `tarpc`, and `yerpc`, settled by `cargo deny check licenses` over each
