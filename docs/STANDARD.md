# [STANDARD]

Checks, rules, and crates particular to this repository.

## [01]-[GATE]

Run `nix develop -c hk check --all --slow` from the repository root. Steps run in parallel, each after the steps its `depends` names. `hk check --all` runs the file steps alone, the pre-commit hook runs them on staged files, and `--step <name>` selects one step. `.config/hk.pkl` holds each step.

| [INDEX] | [STEP]          | [PROFILE] | [CHECK]                                                       |
| :-----: | :-------------- | :-------: | :------------------------------------------------------------ |
|  [01]   | `cargo-fmt`     |   File    | Rust formatting under `rustfmt.toml`                          |
|  [02]   | `tombi`         |   File    | TOML against tool schemas and repository configuration        |
|  [03]   | `jactionlint`   |   File    | Workflow lint, zizmor audits, and action lock                 |
|  [04]   | `pnpm`          |  `slow`   | JavaScript workspace install from the unchanged lockfile      |
|  [05]   | `tsc`           |  `slow`   | Typed fixtures and the built package they import              |
|  [06]   | `oxlint`        |   File    | JavaScript and TypeScript, including type-aware rules         |
|  [07]   | `uv`            |  `slow`   | Ruff baseline and Python environment from the lockfiles       |
|  [08]   | `ruff`          |   File    | Python sources and tests                                      |
|  [09]   | `ty`            |   File    | Python package, tests, and fixture definitions                |
|  [10]   | `pytest`        |  `slow`   | Python definitions and error reporting                        |
|  [11]   | `insta`         |  `slow`   | Workspace tests selected by nextest and snapshot verification |
|  [12]   | `xtask`         |  `slow`   | Generated files and JavaScript package version                |
|  [13]   | `clippy`        |  `slow`   | Workspace targets under the workspace lints and path bans     |
|  [14]   | `clippy-worker` |  `slow`   | Worker crate alone, with package feature unification          |
|  [15]   | `worker-stable` |  `slow`   | Stable worker Clippy and tests with and without `postgres`    |
|  [16]   | `doc`           |  `slow`   | Rustdoc over public and private workspace items               |
|  [17]   | `musl`          |  `slow`   | Workspace targets checked for Linux x64 and arm64 musl        |
|  [18]   | `dylint`        |  `slow`   | Rasm lints over workspace libraries, binaries, and tests      |
|  [19]   | `deny`          |  `slow`   | Cargo advisories, banned edges, versions, and licenses        |
|  [20]   | `shear`         |  `slow`   | Unused Cargo dependencies, including dev dependencies         |

[FLAGS]:
- Cargo locks `target` for a whole build, so each step writing it depends on the one before, and none holds a job slot while it waits
- `depends` orders steps alone, so a failed step leaves the steps after it running
- Nightly Cargo reads the workspace's artifact edges, and `worker-stable` drives stable Rust for worker checks
- `worker-stable` uses the dev shell's stable compiler and Clippy paths, clears nightly compiler flags, and uses mtime fingerprints
- Package feature unification isolates worker builds from workspace features, and `worker-stable` selects `postgres` explicitly for its second run
- Dylint requires at least one loaded lint library and selects library, binary, and test targets
- Type-aware oxlint reads the declarations built by `tsc`
- Ruff and ty are the shell's releases, which the platform pins with the lint baseline the `uv` step links at `.cache/lint`, and ty checks the lowest Python `requires-python` accepts
- Oxlint allows generated module length, runtime callback types, boxed strings, builder field names, and generated `_tag` fields
- Nextest reads the installed JavaScript package and the synced Python environment during the workspace tests
- Insta rejects changed, pending, and unreferenced snapshots. Stable worker tests disable snapshot updates

[RULES]:
- CI runs the gate on macOS arm64 and Linux x64, and Linux alone runs `musl`, whose targets are the same from either host. Its `hosted-mac` profile excludes Docker and Lima cases
- CI's gate workflow holds no check the local gate lacks
- Need words (`docker`, `lima`, `remote`, `account`, `inside`) and platform words (`macos`, `linux`) name test modules alone, so a profile's filter matches exactly the cases needing that system
- Selected cases whose prerequisite (tool, daemon, guest, machine, credential) is missing fail, and no case skips or takes `#[ignore]`
- Engine crates build on the dated nightly of `rust-toolchain.toml`, the date Rasm's lint library builds on, which moves in Rasm first
- Rasm's lint library enters `[workspace.metadata.dylint]` at one pinned commit, which moves with the nightly
- `rust-toolchain.toml` holds `rustc-dev` for the lint library's build, and `rust-docs-json` and `llvm-tools` for std's JSON inventory and coverage
- Crates a consumer's app builds (`zirbana-worker`, `zirbana`) build on newest stable Rust with no feature gate and no dependency that enables one
- Published crates publish only while their dependency graph holds no `[patch]` row, since consumers resolve registry releases, never this workspace's patches
- Rules of Rasm's lint library flagging correct code are rebuilt in Rasm and reach this repository with its pinned commit
- No site takes `expect` or a changed form to pass a rule of Rasm's lint library
- Each rule is a lint level, a `clippy.toml` row, a `deny.toml` row, a check of `cargo xtask check`, or a test
- Each lint `[workspace.lints]` names is one the newest stable clippy knows, since stable clippy lints the worker under the same table
- `cargo xtask check` compares generated files with in-memory output and reports drift
- Decoded description is an `insta` snapshot, no written file
- Nextest and hk read `.config`. Cargo Deny reads `.cargo/deny.toml`, and Tombi reads the root `pyproject.toml`
- Git's pre-commit hook runs the file steps, fixing nothing: `cargo-fmt`, `ty`, and `jactionlint` over the workspace once a file of theirs is staged, and tombi, ruff, and oxlint over the files staged
- `rustfmt.toml` and `clippy.toml` stay at the root, the one project path each tool reads with no flag or variable
- `CLIPPY_CONF_DIR` in Cargo's `[env]` reaches every process a test starts, so a consumer's app a test lints would take this repository's bans
- Cargo's `fine-grain-locking` stays off until a Cargo release stops it deadlocking concurrent builds
- `tests/fixtures/definitions/<case>` holds a definition in each of the four languages beside the one document every language prints, and no test restates a fixture as a value
- Text the engine renders is an `insta` snapshot in its suite's `snapshots` folder, which a person accepts after reading it
- Each app file of every fixture definition is a snapshot, written into one temporary project per language and passed by its checkers:
  - TypeScript: `tsc` under the settings of `tests/fixtures/tsconfig.json`
  - Python: Pyright in strict mode and `ty`, under `[tool.pyright]` and `[tool.ty]` of the root manifest
  - Rust: `rustc -D warnings`
  - C#: `dotnet build -warnaserror`
- Rasm's `single_reader` exempts a helper in another module whose signature names a type that module declares
- `single_reader` also exempts a function a `const` table names
- Second versions of a crate fail `cargo deny`, and each older release a dependency pins is one `skip` row with its reason

[GENERATED]: Outputs `cargo xtask write` writes from one source and `cargo xtask check` fails stale or orphaned, a planned one under its task

| [INDEX] | [OUTPUT]                                               | [SOURCE]                              | [GENERATOR]                    | [TASK] |
| :-----: | :----------------------------------------------------- | :------------------------------------ | :----------------------------- | :----- |
|  [01]   | `zirbana.schema.json`                                  | `JsonSchema` derive of `Document`     | `schemars`                     | Landed |
|  [02]   | `packages/javascript/zirbana/generated/**`             | Description decoded from that schema  | `codegen` TypeScript writer    | Landed |
|  [03]   | `packages/python/zirbana/python/zirbana/_generated/**` | Same description                      | `codegen` Python writer        | Landed |
|  [04]   | `_version.py` of that folder                           | Workspace version of `Cargo.toml`     | `xtask`                        | Landed |
|  [05]   | `packages/dotnet/Zirbana.Worker/Native.g.cs`           | Exported functions of `worker-c`      | `csbindgen`                    | F71b   |
|  [06]   | `packages/dotnet/Directory.Build.props`                | Workspace version of `Cargo.toml`     | `xtask`                        | F71b   |
|  [07]   | C# builders of `packages/dotnet/Zirbana`               | Same description                      | `codegen` C# writer            | F100a  |
|  [08]   | Rust builders of `packages/rust/zirbana`               | Same description                      | `codegen` Rust writer          | F100b  |
|  [09]   | Worker message types of each binding                   | `JsonSchema` derives of the messages  | `codegen`                      | W1     |
|  [10]   | `crates/clients/<vendor>/**`                           | Pinned spec, its patches, matrix rows | Redocly CLI, OpenAPI Generator | V1     |
|  [11]   | Lifecycle tables of `crates/integrations/vendors`      | `matrix.toml`                         | `xtask`                        | F111   |

Outputs each with its own command and check:

| [INDEX] | [OUTPUT]                       | [SOURCE]                | [WRITE]                  | [CHECK]                                          |
| :-----: | :----------------------------- | :---------------------- | :----------------------- | :----------------------------------------------- |
|  [01]   | `Cargo.lock`                   | Workspace manifests     | `cargo update`           | `--locked` on each Cargo step                    |
|  [02]   | `pnpm-lock.yaml`               | `package.json` files    | `pnpm install`           | `pnpm install --frozen-lockfile`                 |
|  [03]   | `uv.lock`                      | `pyproject.toml` files  | `uv lock`                | `uv sync --locked`                               |
|  [04]   | `bases_build_an_app` lockfiles | Fixture manifests       | Same command per fixture | Base build, locked or frozen                     |
|  [05]   | `tests/snapshots/*.snap`       | Engine text, app files  | `cargo insta review`     | `cargo insta test --check --unreferenced reject` |
|  [06]   | Member image pins              | Tag of each image       | `cargo xtask bump`       | None, reads no registry                          |
|  [07]   | Vendor sizes, regions, names   | Vendor API              | `vendors`' `bump` (X2)   | None, reads no vendor                            |
|  [08]   | Action pins and lock           | Actions release commits | Update pins workflow     | `jactionlint` rule `actions-lock`                |

- `.gitattributes` marks each tracked output `linguist-generated`, so `git ls-files -- ':(attr:linguist-generated)'` lists them
- Build outputs (`target`, `dist`, `*.tsbuildinfo`) stay ignored and outside the register

[REFUSED_FORMS]: Forms the lints refuse, each with the form that passes
- `.ok()`, `.is_ok()`, `.is_err()`, `Err(_)`, or `matches!(x, Ok(_))` over a parse or decode result -> a match naming the error's type, as `Err(AddrParseError { .. })`
- `map_or_else(String::new, ..)` and every empty-string default -> the absent case as its own arm
- Text, `Vec<String>`, a `format!` error, `Box<dyn Error>`, a tuple, or an empty list standing for failure in any `Result`, test helpers included -> a typed error
- `String` or `&str` path field in an error -> `PathBuf`
- Text compared to decide behavior, and error or identity text compared outside an assertion macro -> the typed value, as `OsStr` for a file name
- `matches!` of more than one variant, `if x == Enum::V`, or a catch-all arm over a workspace enum -> a `match` naming every variant
- Question of one workspace variant -> `matches!` of it alone with each field named, as `matches!(e, E::V { source: _ })`, which the lints pass
- `if matches!(..) { .. } else { .. }` of one workspace variant -> that `matches!` bound by `let` before the `if`
- `if let` of one workspace variant with an `else` -> `if let` returning from its body with no `else`, then `let .. else` naming the next variant
- `..` over a crate struct's fields in a pattern -> each field named, `field: _` for one ignored
- Private or `pub(crate)` item with one reader -> nested inside that reader, in test suites too
- Inline `mod name { .. }` outside tests -> a file per module
- Error type past `result_large_err`'s 128 bytes, clippy's default -> the large variant's fields boxed
- Error variants of the same fields -> one variant
- Binding one letter off another in scope, as `named` beside `names` -> another word
- Closure parameter reusing a function parameter's or an outer closure's name -> another word
- Inner closure borrowing an outer closure's binding -> `move`
- Inline generic bound -> a `where` clause, and `Self` in place of the type's own name
- Macro renaming a trait method's parameters -> the trait's own names
- `.into_iter().chain(..)` -> `iter::chain(a, b)`
- `.as_slice()` for a slice pattern -> a match on `&vec`
- `.map(f).unwrap_or_default()` -> `map_or_default(f)`, and no `.then_some(a).unwrap_or_else(b)`
- Item declared after a statement -> items first
- `serde_json::from_str` and `from_slice` in tests -> `serde_path_to_error::deserialize`
- Value from a generic `parse` helper first read through a method call, which infers `!` -> its type stated where it is bound
- Crate naming a crate its direction forbids, even for one type -> the value as plain data its caller maps
- `map_err(|_: E| ..)` -> the source kept in the new error, and an `expect` for it names `discarded_error_source`
- Discarded foreign error with no field -> its pattern written whole, as `|ToStrError { .. }|`, which `discarded_error_source` exempts
- Two-arm `match` mapping a parse to `Some` or `None`, which clippy's `manual_ok_err` refuses beside `.ok()` -> one `match` over a tuple holding every condition, as `(500, Ok(port))`
- Lifetime of one letter, as `'h` -> a word naming what it borrows, as `'headers`
- `Err(..)` arm of constant body over the `Result` itself, and a binding catch-all over a `Result` of a workspace error -> each variant named
- `_` at a tuple position whose type is a workspace enum -> each variant named
- Text-keyed map addressed by fixed keys, and `Value::get` or `Value["key"]` in tests -> a record decoded through `serde_path_to_error`
- Value rendered to text and then compared or used as a map key -> the typed value
- `Deserialize::deserialize` with no path, a `MapDeserializer` included -> `serde_path_to_error::deserialize`
- `.iter().zip(..)` -> `iter::zip`, and `assert!(x.is_none())` -> `assert_matches!`
- `match` over a `bool` or as an equality check -> `if`, and arms of one body merged
- `f(nonzero.get())` -> `.map(NonZero::get).map(f)`, and `Instant - Duration` -> `checked_sub`
- `let` or closure parameter shadowing an unrelated binding -> another word
- `#![feature]` the crate no longer reads -> removed, as rustc's `unused_features` fails the build
- `chunk_by`, `sorted_*`, and `join` of `itertools` need `use_alloc`, and `counts` needs `use_std`, under `default-features = false`
- `.ok()` or an `Err(..) => None` arm over jiff `Timestamp` arithmetic -> `saturating_add` or `saturating_sub` with a `Duration`
- `drop(handle.spawn(..))` -> an owner holding the `JoinHandle` and aborting it in its `Drop`
- `TestCaseError::fail(..)` in a `proptest!` body -> `prop_assert!` or `prop_assert_ne!` on the value
- Closure returning an `async` block -> an async closure, as `async move |..|`
- `match` over an `Option` with one pattern arm and a default -> `if let .. else`
- `vec.drain(..)` on a buffer a loop uses again -> `mem::take(&mut vec).into_iter()`, and `iter::repeat(x).take(n)` -> `iter::repeat_n(x, n)`
- `#[must_use]` on a function returning `impl Iterator` -> no attribute, and `get_or_insert(<constructor>)` -> `get_or_insert_with`
- Item read under one feature alone -> `#[cfg(feature = ..)]` on it, and `cfg_attr(not(feature = ..), expect(dead_code, ..))` on an enum holding such a variant
- Exported object literal of shorthand properties in generated TypeScript -> an annotated export, as `tsc --build` refuses it with TS9016

## [02]-[CODE]

Rules of this repository's crates:
- `document`, `codegen`, and `plan` read no clock, file, socket, or variable
- Those crates take what an observation read as a value
- Shapes a consumer states are each one type in `document`
- Refusals are `Refusal` of `document`, one variant per relation: `Value`, `Duplicate`, `Unresolved`, `Unhonored`, `Cycle`
- New rules reuse the relation they state, and a variant enters only for a relation no variant states
- Hashed bytes are RFC 8785 bytes from `serde_jcs`, and order reaching a plan or a hash comes from an ordered map
- Each crate holds one `thiserror` enum in its root, named for the crate (`PlanError`), and its file modules stay private under one root `pub use` list

## [03]-[LEDGER]

One crate owns each concern, `None` where no crate enters:

| [INDEX] | [CONCERN]                                                  | [OWNER]                                                        |
| :-----: | :--------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Errors                                                     | `thiserror`                                                    |
|  [02]   | Arguments and exit status                                  | `clap`, `sysexits`                                             |
|  [03]   | Wire encode and decode, with field paths                   | `serde`, `serde_json`, `serde_path_to_error`                   |
|  [04]   | Field conversions, maps refusing a repeated key            | `serde_with`                                                   |
|  [05]   | Schema of the interface description                        | `schemars`                                                     |
|  [06]   | Words of a fieldless enum                                  | `derive_more`                                                  |
|  [07]   | Static name of a variant that holds fields                 | `strum`                                                        |
|  [08]   | Checked names and identifiers                              | `nutype`                                                       |
|  [09]   | Variable names from keys                                   | `heck`                                                         |
|  [10]   | Lists of at least one item, refusals of one document       | `nonempty-collections`                                         |
|  [11]   | Results of independent steps with every failure kept       | `validated`                                                    |
|  [12]   | Rendering and splitting of an iterator's items             | `itertools`                                                    |
|  [13]   | Operation and daemon graphs, their order and cycles        | `petgraph`                                                     |
|  [14]   | Time, durations, cron, sizes                               | `jiff`, `croner`, `bytesize`                                   |
|  [15]   | Source text of each generated language                     | `genco`                                                        |
|  [16]   | Snapshots, cases per fixture folder, and cases as rows     | `insta` with `glob`, `rstest`                                  |
|  [17]   | Generated cases                                            | `proptest`                                                     |
|  [18]   | Rust source as a syntax tree, and a span's byte range      | `syn`, `proc-macro2`                                           |
|  [19]   | Workspace members as Cargo resolves them                   | `cargo_metadata`                                               |
|  [20]   | Running the built engine in tests                          | None: Cargo's artifact edge in `zirbana-testing-engine`        |
|  [21]   | File calls, and walks under ignore files                   | `fs-err`, `ignore`                                             |
|  [22]   | File locks                                                 | None: std's `File::lock` through `fs-err`                      |
|  [23]   | Temporary folders, and files replaced whole by rename      | `tempfile`, `atomic-write-file`                                |
|  [24]   | Async runtime, tasks, streams                              | `tokio`, `tokio-util`, `futures`                               |
|  [25]   | Request rates per vendor quota scope                       | `governor`                                                     |
|  [26]   | Events, levels, and verbosity of the engine                | `tracing`, `tracing-subscriber`, `clap-verbosity-flag`         |
|  [27]   | Session process on a Unix socket                           | `jsonrpsee-types` over a `tokio-util` codec                    |
|  [28]   | Processes, memory, and kernel settings of this computer    | `sysinfo`, `sysctl`                                            |
|  [29]   | Ids, groups, sessions, terminals, sockets of a host        | `rustix`                                                       |
|  [30]   | Kept passwords and keys that no `Debug` shows              | `secrecy`                                                      |
|  [31]   | Generated passwords and keys                               | `rand`                                                         |
|  [32]   | RFC 8785 bytes of a hashed body                            | `serde_jcs`                                                    |
|  [33]   | Digests of hashed bytes, hex text, digests pinned at build | `hmac-sha256`, `hex`, `hex-literal`                            |
|  [34]   | Docker Engine API, and its models with no client           | `bollard`, `bollard-stubs`                                     |
|  [35]   | Docker's `name` filters, and a container network's subnet  | `regex-syntax`, `ipnet`                                        |
|  [36]   | Image references, and pushed manifests                     | `oci-spec`                                                     |
|  [37]   | BuildKit messages, and bytes of each LLB operation         | `bollard-buildkit-proto`, `prost`                              |
|  [38]   | Unary gRPC call of BuildKit's `Control.Solve`              | `tonic`, `tonic-prost`, `tower-service`                        |
|  [39]   | HTTP over a stream the engine opened (BuildKit, probes)    | `hyper`, `hyper-util`, `http-body-util`                        |
|  [40]   | HTTPS client of each fetch, registry call, and vendor call | `reqwest` with `rustls` and `aws-lc-rs`                        |
|  [41]   | Requests, answers, and headers of an HTTP call             | `http`                                                         |
|  [42]   | URLs of each request, registry, and remote                 | `url`                                                          |
|  [43]   | Registry challenges                                        | `http-auth`                                                    |
|  [44]   | Base64 of a registry's `auth`                              | `base64`                                                       |
|  [45]   | Archives of fetched programs and uploaded files            | `flate2`, `tar`                                                |
|  [46]   | Property lists of launchd                                  | `plist`                                                        |
|  [47]   | SSH                                                        | `russh`                                                        |
|  [48]   | AWS resources, by Cloud Control where it serves            | `aws-config`, `aws-sdk-cloudcontrol`, the matrix's `aws-sdk-*` |
|  [49]   | Objects of every S3 API store, and SeaweedFS's IAM         | `aws-sdk-s3`, `aws-sdk-iam`                                    |
|  [50]   | Google Cloud resources, Compute Engine included            | Each `google-cloud-*` crate the matrix names                   |
|  [51]   | Azure tokens                                               | `azure_identity`                                               |
|  [52]   | Kubernetes objects, applied server-side                    | `kube`, `k8s-openapi`                                          |
|  [53]   | Resend calls                                               | `resend-rs` with `rustls-tls`                                  |
|  [54]   | Clients of each OpenAPI vendor, ARM included               | Generated `zirbana-<vendor>-client`, one per vendor            |
|  [55]   | Corrections of a pinned vendor spec                        | `json-patch`                                                   |
|  [56]   | Field behavior and resources of Google's protos            | `prost-reflect` over a `protoc` descriptor set                 |
|  [57]   | Objects of the bucket form sealed to operator and CI       | `age`                                                          |
|  [58]   | Git snapshot                                               | `gix`                                                          |
|  [59]   | Shell words of a command line                              | `shlex`                                                        |
|  [60]   | Order of Docker's releases, a lock holder's engine         | `semver`                                                       |
|  [61]   | Versions and ranges of a base's pins, as npm reads         | `nodejs-semver`                                                |
|  [62]   | `tsconfig.json` and .NET's `global.json`, with comments    | `jsonc-parser`                                                 |
|  [63]   | Cargo manifests and locks, `uv`'s pylock, Traefik's files  | `toml`, `cargo-util-schemas`                                   |
|  [64]   | `pnpm-lock.yaml` of a pnpm workspace                       | `serde-saphyr`                                                 |
|  [65]   | PostgreSQL sessions, worker queue, streams, migrations     | `sqlx` with `migrate`, `jiff-sqlx`                             |
|  [66]   | Identifier and literal quoting of PostgreSQL               | None: the server's `format('%I')` and `format('%L')`           |
|  [67]   | Valkey share users                                         | `redis`                                                        |
|  [68]   | Retry schedules                                            | None: a closed form in `zirbana-worker`                        |
|  [69]   | OTLP log records and spans the engine exports              | `opentelemetry-proto` over `prost`, posted by `reqwest`        |
|  [70]   | Webhooks the relay signs, and Standard Webhooks received   | `standardwebhooks`                                             |
|  [71]   | Other vendors' signatures received                         | `aws-lc-rs`'s `hmac` and `signature`                           |
|  [72]   | Provider tokens of APNs and the GitHub App                 | `jsonwebtoken` with `aws_lc_rs`                                |
|  [73]   | Web Push encryption and VAPID signatures                   | `web-push-native`                                              |
|  [74]   | MCP server over stdio                                      | `rmcp`                                                         |
|  [75]   | Mail headers and bodies the relay writes                   | `mail-builder`                                                 |
|  [76]   | SMTP submission to Stalwart                                | `mail-send`                                                    |
|  [77]   | WorkOS webhook signatures received                         | `workos`                                                       |
|  [78]   | Node-API binding of the worker                             | `napi`, `napi-derive`, `napi-build`                            |
|  [79]   | Python binding of the worker                               | `pyo3`                                                         |
|  [80]   | C# of the C interface                                      | `csbindgen`                                                    |

[RULES]:
- Each `[workspace.dependencies]` row states `default-features = false` and each feature every member reads
- Member rows add a feature their member alone reads
- Catalog rows group by responsibility, never by vendor, and member manifests open each table with a divider (`[PACKAGE]`, `[TARGETS]`, `[DEPENDENCIES]`, `[LINTS]`)
- Vendor clients come from the official Rust SDK, else a private `zirbana-<vendor>-client` generated from the pinned spec, else a typed decode
- `deny.toml` refuses a second crate for a concern a row owns: HTTP client, TLS stack, async runtime, time, JSON, error type
- `time` enters through one `wrappers` row naming each direct dependent in the resolved graph (`aws-config`, `aws-sigv4`, `aws-smithy-types`, `google-cloud-auth`, `google-cloud-wkt`, then `plist` and `azure_identity` as their graphs enter), and own code names `jiff` alone

[FINDINGS]:
- `serde` — engine records decode through `Strict` of `document`, refusing a record written as a list, and worker messages through serde's derive alone
- `serde_path_to_error` — `Path` keeps its segments private and offers `iter` alone, so a second decode stage starts a new path
- `serde_path_to_error` — a map key decoded through `deserialize_enum` records `?`, so each tag enum decodes as `#[serde(variant_identifier)]`
- `schemars` — `schemars_derive` reads serde's own attributes through `serde_derive_internals`, so renames, tags, and defaults reach the schema with no second derive
- `facet` — refused: a repeated map key passes silently, and `facet-json-schema` drops tags and `$defs`
- `typify` — refused: CloudFormation's registry schemas decode through `serde` directly
- `rstest` — `#[files]` expands its glob at compile time and tracks only files it found, so a new file runs once its test file recompiles
- `insta` — `glob!` walks its folder at run time and reports every failing case, so each fixture case runs through it in all four languages
- `libtest-mimic` — refused: the native harness under nextest leaves no listing-time decision for a custom harness to make
- `assert_cmd` — refused: Cargo sets `CARGO_BIN_EXE_<name>` for the binary's own package alone, and its `Command` holds no process group
- `fs-err` — `File::lock` blocks until the lock is free, so a second command wakes at release, and `try_lock` fails a second holder at once
- `fs-err` — `lock_shared` holds beside every other shared holder and waits on an exclusive one, which waits on each shared holder
- `tempfile` — the binary's `TempDir` is the folder `ZIRBANA_OUTDIR` names per run
- `atomic-write-file` — `commit` syncs the staged file, renames it over its target, and syncs that folder alone, so each writer syncs a folder it creates in its parent
- `atomic-write-file` — its creation `mode` passes through the umask, so a writer owing an exact mode sets it on the staged file before `commit`
- `jiff` — `Timestamp::now` reads `SystemTime`, so a wait measures on `tokio::time::Instant`
- `jsonrpsee-types` — with no feature it turns on `raw_value` of the one `serde_json`, and `jsonrpsee` holds no Unix socket transport
- `tracing-subscriber` — `tracing-appender` and its own `local-time` feature cannot enter, since each needs `time`, which vendor SDKs and `plist` alone bring
- `clap-verbosity-flag` — runs with its default `log` feature off
- `sysinfo` — `system` still pulls `objc2-core-foundation` and `objc2-io-kit` on macOS
- `secrecy` — `SecretString` serializes no `str`, so a record writes a secret through one `SerializeAs` marker
- `rand` — 32 letters and digits come from `Alphanumeric.sample_string`, and a key-encryption key is 32 random bytes as hex
- `camino` — does not enter: no file receives a path that is not UTF-8, and `plan` refuses such a home as text
- `hmac-sha256` — `sha2`'s `crypto-common` takes the `getrandom` feature `russh`'s curves turn on, which would reach the pure crates
- `bollard` — 0.21.1 sends no API version, and its next release writes a `/v1.53` prefix the engine's transport repeats
- `bollard` — every client takes a timeout over each answer's head, so the engine passes `u64::MAX`, which tokio reads as none, and a run's own deadline bounds it
- `bollard` — `buildkit_providerless` needs `time` or `chrono` and serves no build secret
- `testcontainers` — cannot enter, since it turns on `bollard`'s `time`
- `oci-spec` — its parse reads a reference with no host as Docker Hub's, `index.docker.io` as `docker.io`, and one with neither tag nor digest at `latest`
- `bollard-buildkit-proto` — its `grpc` feature turns on `tonic`'s defaults, `axum` and `tower` among them
- `tonic` — a unary call over any `tower` service reads its status from the answer's trailers, and `hyper`'s HTTP/2 connection serves it
- `reqwest` — Google's, Resend's, and the generated clients each name it, so it is the one HTTP client of Zirbana's own calls, and `hyper` stays beneath `bollard`, `tonic`, and the AWS SDKs
- `reqwest-middleware` — refused: each kind's lifecycle owns its retries, honoring `Retry-After`
- `aws-lc-rs` — `aws-lc-sys` builds both musl targets on a Mac with zig as `CC_<target>` and `zig ar` as `AR_<target>`
- `aws-lc-rs` — zig's wrapper passes `-target <arch>-linux-musl` and `-fno-sanitize=undefined`, needing no `cmake`, `bindgen`, or assembler
- `rustls-rustcrypto` — refused: its README refuses production use
- `plist` — names `time` for its dates and `quick-xml` for its XML form, so it joins the `time` wrappers
- `russh` — `russh-sftp` does not enter, since files reach a machine on an exec channel's standard input
- `aws-sdk-s3` — `PutObject` takes `if_match` and `if_none_match`, which make each state manifest write and journal entry conditional
- `aws-sdk-s3` — clients of S3-compatible stores set `request_checksum_calculation` to `when_required`, since not every such store reads the checksum headers the SDK adds by default
- `aws-sdk-s3` — its standard retries send a conditional write again after an answer is lost, so the state bucket's client turns retries off, and a second `If-None-Match` claim cannot refuse its own lock
- `aws-smithy-http-client` — the SDK's default HTTPS client reads `HTTP_PROXY` from behavior version 2025-08-07 on, so the state bucket's client is built from its `Builder` over rustls with `aws-lc-rs`, which sets no proxy
- OpenAPI Generator — its `rust` target's stock `api.mustache` drops the status and answer headers and fails a bodiless 202:
  - Zirbana's template keeps both and decodes by status code
- OpenAPI Generator — its stock form branch writes each value through `to_string()`, so Zirbana's template encodes each property by the body's `encoding` (`deepObject`, `explode`)
- OpenAPI Generator — `useChrono` defaults to true and writes a `chrono` row the bans refuse, so generation sets `useChrono=false`
- `redocly bundle` — `filter-in` with `--remove-unused-components` keeps the matrix's operations and the models they reach, where the generator's `FILTER` still writes every operation in the `rust` target
- `redocly bundle` — exhausts itself on Stripe's `openapi.spec3.sdk.json`, whose extensions hold `$ref`s, so Stripe pins `openapi.spec3.json`
- `redocly bundle` — inlines ARM's cross-file `$ref`s into one reference-closed document
- Speakeasy extensions — refused as lifecycle data, since they serve Terraform provider generation
- `prost-reflect` — holds `miette` optional with default features off, where `protox` needs it outright, so the official `protoc` writes each descriptor set and `miette` stays banned
- `oxc_resolver` — refused: it turns on `simd-json` unconditionally and resolves no `rootDir`
- `jsonc-parser` — `tsc --showConfig` cannot replace codegen's own `extends`, specifier, and `exports` resolution: it reports no configuration error and drops an empty `files`
- `age` — taken from `str4d/rage` by the Git pin of `Cargo.toml` until a release past 0.12.1, which holds RUSTSEC-2026-0387 and second versions of shared crates
- `gix` — its second `hashbrown` and `parking_lot` are `skip` rows of `deny.toml` until a release drops them
- `petgraph` — 0.8.3 names `hashbrown` 0.15 with `default-hasher`, so that `hashbrown` and `foldhash` 0.1 are `skip` rows of `deny.toml` until a release takes the 0.17 its main holds
- `shlex` — `bytes::try_join` round-trips every word but NUL through macOS `/bin/sh`, dash, and busybox ash, for the line `ZIRBANA_RERUN` hands `/bin/sh` under `sg docker`
- `sqlx` — taken from `transact-rs/sqlx` by the Git pin of `Cargo.toml`, which holds one `hashbrown` and builds on every target, until a release past 0.9.1, so `zirbana-worker` publishes after that release
- `sqlx` — the worker's `tls-rustls-aws-lc-rs` takes its roots from `webpki-roots` under CDLA-Permissive-2.0, a URL's `sslmode` deciding
- `sqlx` — `migrate!` embeds the worker's scripts, and its migrator applies them in order under an advisory lock, checking each script's checksum
- `redis` — `connection-manager` and `token-based-authentication` pull `backon`, which the bans refuse
- `format('%I')` — `postgres-protocol` adds crates no other row reads, and `pg_escape` fails the bans on a second `rand`
- `opentelemetry-proto` — its `trace` feature turns on `opentelemetry_sdk`'s, which names `rand` 0.9, so `rand`, `rand_core`, and `rand_chacha` 0.9 are `skip` rows until a release of it takes 0.10
- `opentelemetry-otlp` — refused: its exporter is a live SDK pipeline, where the engine posts records it already journaled
- `standardwebhooks` — names `base64` 0.23 beside `bollard`'s 0.22 and `time`, so it joins the `time` wrappers and one `base64` is a `skip` row
- `svix` server — refused as a member: the relay holds its retry schedule and endpoint events with no second PostgreSQL or Valkey

## [04]-[PERFORMANCE]

- `release` builds the bindings a consumer's process loads and unwinds, `dist` builds the engine binary, aborts, and fails on overflow
- Packages on npm, PyPI, and NuGet hold the engine binary, so no dependency enters for one call a ledger crate already makes
- Choices above a default rest on a measurement: `cargo build --timings`, `cargo bloat`, `cargo llvm-lines`, and `-Zprint-type-sizes`
