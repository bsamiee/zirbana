# [CODE_CODEGEN]

Inventory of `crates/codegen` (16 files, 4,116 lines), `xtask` (5 files, 642 lines), and `zirbana.schema.json` (2,979 lines), read whole on 2026-11-29 with their consumers `crates/cli/src/resources.rs`, `crates/cli/src/resources/cargo.rs`, the generated modules under `packages/javascript/zirbana/src/generated` and `packages/python/zirbana/python/zirbana/_generated`, and the `Role` transforms of `crates/types/src/role.rs` and `crates/document/src`. Crate facts come from `~/.cargo/registry/src` at the versions `Cargo.lock` holds (`schemars` 1.2.3, `genco` 0.20.2, `heck` 0.5.0, `jsonc-parser` 0.34.0, `validated` 1.0.0, `toml` 1.2.3); `oxc_resolver` holds no lock row and was read upstream at v11.24.3 (`src/tsconfig.rs`, `src/tsconfig_resolver.rs`). Peer facts come from `research/peers-engine.md` sections 01 and 04, and four upstream reads: `microsoft/aspire` `src/Aspire.TypeSystem/{ICodeGenerator,AtsContext}.cs`, `mozilla/uniffi-rs` `uniffi_meta/src/lib.rs`, `pulumi/pulumi` `pkg/codegen/schema/schema.go`, and `dagger/dagger` `cmd/codegen/introspection`. A line marked inferred rests on reading, not on a run.

## [01]-[FILES]

| [INDEX] | [PATH]                                       | [LINES] | [SERVES]        | [VERDICT] |
| :-----: | :------------------------------------------- | ------: | :-------------- | :-------: |
|  [01]   | `crates/codegen/Cargo.toml`                  |      30 | 03, 05.6        |  Rebuild  |
|  [02]   | `crates/codegen/src/lib.rs`                  |     126 | 05.4, 05.6      |  Rebuild  |
|  [03]   | `crates/codegen/src/error.rs`                |     116 | 03.2            |  Rebuild  |
|  [04]   | `crates/codegen/src/schema.rs`               |     227 | 03.2            |  Delete   |
|  [05]   | `crates/codegen/src/description.rs`          |     274 | 03.2, 03.3      |  Rebuild  |
|  [06]   | `crates/codegen/src/description/read.rs`     |     701 | 03.2            |  Rebuild  |
|  [07]   | `crates/codegen/src/python.rs`               |       5 | 03.3            |   Keep    |
|  [08]   | `crates/codegen/src/python/types.rs`         |     158 | 03.3            |  Rebuild  |
|  [09]   | `crates/codegen/src/python/builders.rs`      |     477 | 03.3            |  Rebuild  |
|  [10]   | `crates/codegen/src/python/resources.rs`     |     289 | 05.4, 05.5      |  Rebuild  |
|  [11]   | `crates/codegen/src/typescript.rs`           |       5 | 03.3            |   Keep    |
|  [12]   | `crates/codegen/src/typescript/builders.rs`  |     513 | 03.3            |  Rebuild  |
|  [13]   | `crates/codegen/src/typescript/resources.rs` |     184 | 05.4, 05.5      |  Rebuild  |
|  [14]   | `crates/codegen/src/typescript/tsconfig.rs`  |     356 | 05.5            |  Rebuild  |
|  [15]   | `crates/codegen/src/csharp.rs`               |     241 | 05.4, 05.5      |  Rebuild  |
|  [16]   | `crates/codegen/src/rust.rs`                 |     270 | 05.4, 05.5      |   Keep    |
|  [17]   | `xtask/Cargo.toml`                           |      36 | ARCH 06.3       |   Keep    |
|  [18]   | `xtask/src/main.rs`                          |       9 | ARCH 06.3       |   Keep    |
|  [19]   | `xtask/src/lib.rs`                           |     244 | 03.1, ARCH 04.4 |  Rebuild  |
|  [20]   | `xtask/src/bump.rs`                          |     235 | ARCH 06.3       |  Rebuild  |
|  [21]   | `xtask/tests/generated.rs`                   |     118 | 03.1            |   Keep    |
|  [22]   | `zirbana.schema.json`                        |   2,979 | 03.2            |  Rebuild  |

What each file does:

| [INDEX] | [PATH]                                       | [DOES]                                                                              |
| :-----: | :------------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `crates/codegen/Cargo.toml`                  | Manifest                                                                            |
|  [02]   | `crates/codegen/src/lib.rs`                  | `Read` per property, `Valued`, app-file message texts, record names                 |
|  [03]   | `crates/codegen/src/error.rs`                | `CodegenError`, `ConfigError`, and 26 refusal words over 4 enums                    |
|  [04]   | `crates/codegen/src/schema.rs`               | Reads schemars' JSON Schema back into `Node` and `Shape`                            |
|  [05]   | `crates/codegen/src/description.rs`          | Description model (`Module`, `Builder`, `Kind`, `Attach`) and step queries          |
|  [06]   | `crates/codegen/src/description/read.rs`     | Binds `Node`s into builders, keys, kinds, attaches; 26 refusals                     |
|  [07]   | `crates/codegen/src/python.rs`               | Module list                                                                         |
|  [08]   | `crates/codegen/src/python/types.rs`         | Python names, annotations, docstrings                                               |
|  [09]   | `crates/codegen/src/python/builders.rs`      | Python builder modules: `TypedDict`s, overloads, bodies                             |
|  [10]   | `crates/codegen/src/python/resources.rs`     | Python app file, and package placement from `pyproject.toml`                        |
|  [11]   | `crates/codegen/src/typescript.rs`           | Module list                                                                         |
|  [12]   | `crates/codegen/src/typescript/builders.rs`  | TypeScript builder modules: types, overloads, bodies, vendor objects                |
|  [13]   | `crates/codegen/src/typescript/resources.rs` | TypeScript app file, and the one fixture reader                                     |
|  [14]   | `crates/codegen/src/typescript/tsconfig.rs`  | `tsconfig` `extends`, package `exports`, `rootDir`, tsc's include and exclude globs |
|  [15]   | `crates/codegen/src/csharp.rs`               | C# app file and namespace spelling                                                  |
|  [16]   | `crates/codegen/src/rust.rs`                 | Rust app file                                                                       |
|  [17]   | `xtask/Cargo.toml`                           | Manifest                                                                            |
|  [18]   | `xtask/src/main.rs`                          | Entry                                                                               |
|  [19]   | `xtask/src/lib.rs`                           | `write`, `check`: description, builders, fixture app files, Python version          |
|  [20]   | `xtask/src/bump.rs`                          | Rewrites image pins found as string literals, through `regctl`                      |
|  [21]   | `xtask/tests/generated.rs`                   | Four cases of `write`, `check`, and the entry                                       |
|  [22]   | `zirbana.schema.json`                        | JSON Schema 2020-12 of `Document`, with `x-zirbana` roles                           |

Reasons for each rebuild, deletion, and kept file with a reason:
- [01]: `crates/codegen/Cargo.toml` — Follows the crate: `jsonc-parser` and `toml` leave with placement, `oxc_resolver` enters
- [02]: `crates/codegen/src/lib.rs` — Each property's read form is a fact of `Property` in `catalog`, beside `secret`
- [03]: `crates/codegen/src/error.rs` — Most refusals check this repository's own Rust types and leave with the reader
- [04]: `crates/codegen/src/schema.rs` — Reverse-parses one crate's output encoding; a typed description needs no parse
- [05]: `crates/codegen/src/description.rs` — Model is the right destination; `Step` and its helpers collapse once roles are typed
- [06]: `crates/codegen/src/description/read.rs` — Rebuilds structure the Rust types already state, and validates names typed as strings
- [08]: `crates/codegen/src/python/types.rs` — `spoken` is read by the language-neutral reader; annotation match repeats every `Shape` arm
- [09]: `crates/codegen/src/python/builders.rs` — Exponential overloads, a twin of the TypeScript body walk, path lists printed into bodies
- [10]: `crates/codegen/src/python/resources.rs` — Writer sound; placement reads every unknown backend as `uv_build`
- [12]: `crates/codegen/src/typescript/builders.rs` — Hard-codes `RelationalDatabase` into the root module; exponential overloads
- [13]: `crates/codegen/src/typescript/resources.rs` — Helpers are raw source text outside `genco`; `category` serves one category
- [14]: `crates/codegen/src/typescript/tsconfig.rs` — `oxc_resolver` states the `extends` chain and `exports`; the rest stays
- [15]: `crates/codegen/src/csharp.rs` — Raw string bodies, an index that throws, arms for categories no app requests
- [16]: `crates/codegen/src/rust.rs` — Built as `genco` tokens, typed `NonZero<u16>`, hand `Debug` as DESIGN states
- [19]: `xtask/src/lib.rs` — Orphaned fixture app files go unseen; committed app files are hand-kept golden output
- [20]: `xtask/src/bump.rs` — Finds pins by a struct's and fields' spelled names
- [21]: `xtask/tests/generated.rs` — Each fails for a plausible fault
- [22]: `zirbana.schema.json` — Stays the document's validation schema; stops being the generators' input

Counts: keep 6, rebuild 15, delete 1.

## [02]-[FINDINGS]

### [02.1]-[DESCRIPTION_PIPELINE]

Rust types reach a generator by four hops: `schemars` derives JSON Schema with `x-zirbana` objects inserted by `Role::transform` (`crates/types/src/role.rs:40`), `xtask` serializes it (`xtask/src/lib.rs:128`), `schema.rs` parses it back, and `description/read.rs` rebinds it. Every hop past the first rebuilds what the Rust types already held.

- [01]: `schema.rs:54-143` — `Node::try_from` pattern-matches a 9-tuple of `$ref`, `const`, `enum`, `anyOf`/`oneOf`, `type`, `items`, `properties`, `patternProperties`, `additionalProperties`
  - Match recovers `Option`, enums, externally tagged variants, and maps from schemars' encoding of them
  - Schemars release that encodes `Option` or a tagged enum another way breaks codegen, not the engine
- [02]: `schema.rs:104-109` — Refuses any `format`, `pattern`, `minimum`, `maximum`, `minProperties`, `uniqueItems`, or `not` beside a `$ref`, so the reader decides which JSON Schema keywords a Rust type may draw
- [03]: `schema.rs:203-204` — `default` is read and discarded
  - DESIGN 03.2 promises "the defaults its type holds with no context"
  - Every builder drops them, so defaults reach a writer only as prose ("5 unless stated", `zirbana.schema.json:1731`)
- [04]: `crates/document/src/app.rs:51`, `environment.rs:82-380`, `slots.rs:15-61`
  - Builder names, modules, and positional fields are string literals (`positional: vec!["id", "source"]`, `module: "zirbana/digitalocean"`)
  - `read.rs:458-462` refuses a misspelled one at codegen time as `Fault::Absent`, where `field!` of `crates/types/src/identity.rs:252` already shows the compile-checked form
- [05]: `crates/types/src/role.rs:49-62` beside `crates/document/src/slots.rs:39` — 2 forms state one fact:
  - `builder(&[])` derives a vendor builder's module and name by splitting the serde tag on `.`
  - `Role::Builder { name: "server", module: "zirbana/digitalocean", .. }` spells the same split by hand
- [06]: `read.rs:70-254` — Of 26 refusals in `error.rs:8-73`, every one but `Unspelled` and `Collides` checks a fact of this repository's own annotated types
  - Facts checked: positional field absent, kind without builder, key without map, cycle
  - Memory `crate-rebuilds-read-whole` sends self-validation away, and a typed role makes most unstatable
- [07]: `read.rs:11` — The language-neutral reader imports `crate::python::types::spoken`, and DESIGN 03.2 encodes Python's class-field limit into the description's rules (`Unattached` at `read.rs:431`)
- [08]: `read.rs:608-661` — `strict` lists JavaScript's reserved words by hand; `PYTHON_KEYWORDS` of `types` is the other hand list (`python/types.rs:16`)
  - Neither is derived from a source of the language (inferred: no Rust crate in the lock states either list)
- [09]: `description.rs:150-209` — `step` derives `Count`, `Taken`, `kinds`, `rows`, `builders`, `words`, `tags`, `listed` from a node each time a body is written; each language calls it for each field and again for list members (`python/builders.rs:75-78`, `typescript/builders.rs:294-297`)
- [10]: `read.rs:526-593` — `group` joins a word builder and a record builder of one name into one (the `queue()`/`queue('x')` rule of DESIGN 03.3)
  - `group` joins them by matching shapes after the fact, where the Rust enum states both variants of one tag
- [11]: `read.rs:139-146`, `read.rs:316-333` — Exhaustive matches over `Role` repeated 4 times with every variant written out, each to ask for one variant
- [12]: `typescript/tsconfig.rs:325-328`, `read.rs:139-146`, `python/builders.rs:186-200` — Closure nesting reaches 4 levels (a `map` closure inside `last` inside the project closure inside `path`; inferred count by reading)

### [02.2]-[BUILDERS]

- [01]: `typescript/builders.rs:59`, `:81-84` — Root module embeds `resources::category(Category::RelationalDatabase)`
  - One category's fixture reader is compiled into the builders for `src/test.ts:5`
  - Every other category's fixture has none, and Python's builders hold no counterpart
- [02]: `typescript/builders.rs:487`, `python/builders.rs:185` — Overloads enumerate every subset of optional attached fields (`1 << optional.len()`), exponential in fields; one field (`processes`) exists today
- [03]: `python/builders.rs:50-88`, `typescript/builders.rs:277-307` — `accepting` and `accepts` build the same six-part list (`kinds`, `rows`, `builders`, `words`, `tags`, `each`) in 2 syntaxes; one language-neutral list with per-language spelling serves both
- [04]: `python/builders.rs:454`, `typescript/builders.rs:68` — Kernel-name collision and double binding checked per language, each re-deriving the bound names
- [05]: `python/builders.rs:110-113`, `typescript/builders.rs:337-340`
  - Keyed paths print as literal lists into each builder body (`[["files", "from", "node", "env", null], ...]`, `zirbana.ts:641`), which the kernel walks at run time
  - DESIGN 03.3 states no kernel interprets rows, and these are walked rows of the description
- [06]: `python/builders.rs:432`, `typescript/builders.rs:56`, `xtask/src/lib.rs:124` — 3 header texts for generated files, each a separate constant
- [07]: `python/types.rs:150`, `typescript/builders.rs:169` — Doc text escaped by hand (`replace('"', "\\\"")`, `replace("*/", "*\\/")`) where `genco`'s quoting covers literals alone; correct, and the one place hand escaping is owed
- [08]: `python/types.rs:67-135` — `typed` writes every `Shape` arm twice over a `(shape, valued)` pair to ask whether a key role is present

### [02.3]-[APP_FILES]

- [01]: `lib.rs:12-67` — `Read` and the 25-arm `read(Property)` restate a property's value form outside `catalog`, whose `secret(property)` (`crates/catalog/src/lib.rs:189`) states the sibling fact
  - `Valued` (`lib.rs:28-33`) holds 3 fields derived from its fourth
- [02]: `lib.rs:95-111` — Message texts are `format!` templates holding each language's placeholder (`"{name}"`, `"${name}"`)
  - Texts are escaped per language by `replace('`', "\\`")` (`typescript/resources.rs:82`, `:146`)
  - Escape is safe only because app names are `[a-z-]` (inferred)
- [03]: `typescript/resources.rs:16-23`, `:81-117` — `SEALED` and every reader helper are raw TypeScript strings inside `format!`, outside `genco`'s tokens and imports
- [04]: `csharp.rs:58-89`, `:145-163`, `:175-186` — Every C# body but the record heads is raw text
  - `Keywords` indexes `user[1]` (`csharp.rs:156`), which throws `IndexOutOfRangeException` on a URL with no password
  - Generated file then reports the fault as no variable
- [05]: `csharp.rs:126`, `typescript/resources.rs:65` — Arms for `Category::Identity` and `Category::ReverseProxy` write nothing; `ReverseProxy` is no category an app requests (inferred from `given` of `document`), so `Category` mixes request categories with a member role
- [06]: `csharp.rs:124` — Cache `Configuration` interpolates `bool Tls` as `True`/`False` into `ssl=`; StackExchange.Redis reads it case-insensitively (inferred, unverified for GLIDE)
- [07]: `typescript/resources.rs:168-184` — `category` repeats `written`'s record and body logic for the fixture reader with its own error text
- [08]: `python/resources.rs:61-70` — `Backend` reads every backend but hatchling and maturin as `uv_build` through `#[serde(other)]`
  - Setuptools, `pdm-backend`, `poetry-core`, and `flit_core` discover packages otherwise, so the file lands where their build does not look
  - DESIGN 05.5 row [03] states this, and the row is the fault
- [09]: `typescript/tsconfig.rs:146-201`, `:217-249`
  - `extends` chains, package specifiers, `node_modules` ancestors, `exports` subpath keys and `*` patterns, and conditions are hand-written
  - `oxc_resolver` 11.24.3 `Resolver::resolve_tsconfig` (`src/tsconfig_resolver.rs:189`) resolves the same chain, `${configDir}` (`src/tsconfig.rs:22`), and `exports`
  - Resolver works over a `FileSystem` trait a pure in-memory map can serve (inferred)
  - Resolver holds `rootDirs` and no singular `rootDir`, so `path`'s root rule stays
- [10]: `typescript/tsconfig.rs:264-291` — tsc's glob semantics (`**`, `*`, `?`, implicit `**/*`, skipping dot folders and `node_modules`) are hand-written
  - `globset` 0.4 is in the lock under `ignore` and matches globs, without tsc's skips (inferred), so the skips stay as a filter
- [11]: `typescript/tsconfig.rs`, `python/resources.rs:266-289`, `csharp.rs:33-55` — Placement of the file for 3 ecosystems sits in `codegen` beside the writers
  - Placement is pure and the `cli` performs each read, which STANDARD 02 requires
- [12]: `rust.rs` — Sound: types built as tokens, `NonZero<u16>`, one `Read` type gathering faults; the `Unset(Vec<String>)` sentence is DESIGN 05.5's own

### [02.4]-[XTASK]

- [01]: `lib.rs:167-179` — Walk for orphans covers the packages' generated folders alone
  - `tests/fixtures/resources` (`lib.rs:123`, `:156`) is outside it, so an app file of a removed fixture app is neither removed by `write` nor refused by `check`
- [02]: `lib.rs:112-116`, `:156-166` — Every fixture app gets all four languages' files committed under `tests/fixtures/resources`, compared byte for byte
  - Committed files are hand-kept golden output, which memory `crate-rebuilds-read-whole` sends to `insta` snapshots
  - STANDARD 01 `[RULES]` already names `insta` snapshots for rendered text
- [03]: `lib.rs:138` — Fixture documents are templated by `text.replace("<version>", VERSION)`
- [04]: `lib.rs:209-214` — `check` compares the version of `package.json` alone; ARCHITECTURE 04.4 states `write` writes `Directory.Build.props` and `check` refuses every other differing manifest, and neither exists
- [05]: `bump.rs:58-98` — Pins are found as any string literal under `crates/*/src` that parses as an OCI reference with tag and digest
  - Build pins are found by a struct literal named `Built` with fields spelled `repositories`, `platforms`, `manifest`, `config`
  - Renaming `catalog::Built` (`crates/catalog/src/lib.rs:111`) stops its bump with no error
- [06]: `bump.rs:20` — `PLATFORMS` restates the 2 Linux targets the engine builds for
- [07]: `bump.rs:152-159` — `regctl` as a subprocess is a tool's own interface, pinned in `.config/mise.toml`; it stays
- [08]: `tests/generated.rs` — Four cases, each failing for a plausible fault
  - Faults: a kernel removed beside generated files, a drift missed, a status or stream wrong, a broken pipe
  - Orphan case covers package files alone, matching finding [01]'s gap

### [02.5]-[DESCRIPTION_FILE]

- [01]: `zirbana.schema.json:1356-1421` — Six `Id_<kind>` definitions of one description each, named by `rename = "Id_{KIND}"` (`crates/types/src/identity.rs:262`): a coined spelling mixing cases, where JSON Schema names definitions in one case
- [02]: `zirbana.schema.json:1090`, `:2682`, `:642`, `:1352`, `:2296`, `:2857`, `:2936` — `Duration`, `Size`, `Days`, `Http`, `Redirect`, `UserName`, `WorkingDirectory` are bare `string` with their grammar in prose alone, so no generator can brand or check them
- [03]: `zirbana.schema.json:1924-1957`, `:2014-2018`, `:2519-2524` — Request words are stated 3 times: `Part`'s enum, `Place.thing`'s `uncalled`, and `Route.target`'s inline `const "identity"`; `read.rs:180-197` refuses their drift
- [04]: `zirbana.schema.json:651-988` — DigitalOcean's 16 regions and 297 sizes are copied into the description from `providers`, a vendor list that ages between releases
- [05]: `zirbana.schema.json:1509-1511`, `:2279-2282` — `required` beside `$ref` narrows a referenced shape; schemars emits it through a transform, and the reader alone gives it meaning (`Named::Narrowed`)
- [06]: `zirbana.schema.json:52-54` — `schema` holds the release by `fill`; the description states no `$id` or version of its own

### [02.6]-[NAMES]

Words no field uses, or broad words holding one kind, each a rename the rebuild owes:
- `Valued`, `Read` (`lib.rs:13`, `:28`): the field's words are a property's value type and its secrecy
- `Stand`, `Plain`, `Taken::{Uncalled, Thing, Row, Among}`, `Count`, `Made`, `said`, `naming`, `placing`, `passed`, `valued` (`description.rs:11-37`, `:137-270`): JSON Schema and IDL say variant, tag, field, parameter, overload
- `Candidate`, `Built`, `Served`, `Walk`, `Mark`, `near`, `worded`, `unworded`, `unspoken` (`read.rs:16-67`, `:595`, `:663`)
- `Unbuilt`, `Unmade`, `Named` as error enums (`error.rs:38-73`), `Named` being no error word
- `spoken`, `spelled`, `child`, `narrowed`, `dotted` (`python/types.rs:18-51`)
- `Root::{Kept, Unset, At}`, `Usage::{Files, Exclude}`, `Target::{Absent, Path, Listed, Keyed}` (`tsconfig.rs:18-68`): Node's own words are conditions, subpath patterns, and targets
- `Unwritten`, `Drift`, `Unbumped`, `Found`, `Built` (`xtask/src/lib.rs:50-81`, `bump.rs:53-98`)
- Functions named as participles or nouns: `written`, `bumped`, `generated`, `placed`, `packages`, `modules`, `unread`, `unset`, `malformed`; memory `naming-from-the-field` asks verbs for functions

## [03]-[PEER_DESIGNS]

How each peer carries one set of host types to every language's generator, against Zirbana's chain:
- [01]: Aspire, `peers-engine.md` 01.2 [01]
  - Generator input: `AtsContext`: capabilities, handle types, DTO types, enum types, exported values, diagnostics (`AtsContext.cs:49-99`)
  - Made by: Scanner reads `[AspireExport]` attributes; `ICodeGenerator.GenerateDistributedApplication(AtsContext)` per language
- [02]: UniFFI, `peers-engine.md` 01.2 [15]
  - Generator input: `uniffi_meta::Metadata`: function, object, record, enum, constructor, method, custom type (`lib.rs:575-590`)
  - Made by: Proc macros record typed metadata at compile time; `uniffi_pipeline` lowers it in passes
- [03]: Pulumi, `peers-engine.md` 01.2 [02]
  - Generator input: `schema.Package`, bound from a purpose-built `PackageSpec` of resources, types, functions, each with `language` overlays (`schema.go:1800-2447`)
  - Made by: `bind.go` binds and diagnoses the spec once; generators read the bound package
- [04]: Dagger, `peers-engine.md` 01.2 [03]
  - Generator input: GraphQL introspection: objects, fields, arguments, enums, directives (`cmd/codegen/introspection`)
  - Made by: Engine serves its schema; one introspection feeds every SDK generator
- [05]: `typeshare`, `peers-engine.md` 01.2 [16]
  - Generator input: Parsed `RustItem` model from `syn` over annotated source
  - Made by: Per-language writers over one parsed model
- [06]: Zirbana, ARCHITECTURE 04.1
  - Generator input: JSON Schema 2020-12 with `x-zirbana`, parsed back into `Node` and rebound into `Description`
  - Made by: `schemars` derive plus `Role` transforms naming fields as text

Judgment of the interface: JSON Schema with extensions is the weaker form. Every peer's generator reads a typed model of the host's own concepts (capability, resource, object, record, enum, method), and Pulumi, the one peer whose file looks like JSON Schema, binds it into a typed `Package` once and keeps validation vocabulary out of the generators. Zirbana's generators read a validation vocabulary and reconstruct variant, tag, and option from its encoding, and ARCHITECTURE 04.1 itself says data-shape schemas have no place for builders, modules, and positions. `Description` of `description.rs` is already the typed model; the fault is its source.

Designs this scope should take:
- UniFFI's recorded metadata, `peers-engine.md` 01.3 bullet 4, changes `description/read.rs` and `crates/types/src/role.rs`:
  - Roles become typed values on the Rust types (a builder's positional fields named by `field!`, its module derived from the serde tag once)
  - `xtask` reads them in process into `Description` with no JSON between, so `schema.rs` goes and most of `error.rs` becomes unstatable
- Pulumi's bind step and `language` overlays, 01.3 bullet 3, change `description.rs` and `python/types.rs`:
  - One bind produces every per-language spelling (Python field names, JavaScript reserved words, C# members) as overlay data
  - No neutral rule then imports `python::types::spoken`
- Aspire's one context with diagnostics, 01.3 bullet 1, changes `xtask/src/lib.rs`:
  - One `Description` value is handed to each generator, its refusals the diagnostics of the context
  - Today each language re-checks bound names
- Dagger's single input, 01.3 bullet 2, changes `zirbana.schema.json`'s role:
  - Schema stays what an editor and the engine validate a document against, and generators stop reading it
- SST's linking of resource values into app code, `peers-engine.md` 01.2 [05], and Aspire's reference expressions, 04.3 bullet 1, support the app-file design:
  - Design as it stands holds typed values and constructs no client, so `rust.rs` and the writers' contents keep their shape

Hand-written generators where a maintained one exists: none of the peers' generators emits Zirbana's builder form (positional plus options, attach, keyed values), and quicktype, typify, specta, and ts-rs emit types alone, so the builder writers stay hand-written over `genco`, as ARCHITECTURE 04.1 states. The hand-written parts with a maintained owner are the `tsconfig` resolution (`oxc_resolver`), the description reader (replaced by typed metadata), and the language keyword lists.

## [04]-[MISSING]

- [01]: DESIGN 03.1, 03.3 — C# and Rust builders, and C# vendor static classes; PLAN phase [10] holds them ahead
- [02]: DESIGN 03.2 — Defaults "its type holds with no context" reaching a builder: `schema.rs:203` drops `default`
- [03]: ARCHITECTURE 04.4 — `write` writing `Directory.Build.props`, and `check` refusing every manifest of another version
- [04]: ARCHITECTURE 06.5 — `cargo xtask write` writing the C# of the C interface through `csbindgen`; PLAN phase [W3] slice [03] holds it
- [05]: DESIGN 05.3, 05.5 — ClickHouse records (`ENDPOINT`, C#'s `ConnectionString` in ClickHouse.Driver's keywords): `Category` holds no analytical category; PLAN phase [10]
- [06]: DESIGN 05.4 — A fixture reader per category: TypeScript reads `RelationalDatabase` alone, Python none
- [07]: STANDARD 01 `[RULES]` — Generated text under `insta`: fixture app files and builder modules are committed bytes `check` compares

## [05]-[JUDGMENT]

App-file writers are a sound base to rebuild in place: their contents follow DESIGN 05 closely, each language's reading and secret hiding is tested by running it in that language (`tests/src/resources.rs`), and `rust.rs` needs nothing. Their rebuild is lifting raw source text into `genco` tokens, moving each property's read form into `catalog`, and taking `tsconfig` resolution from `oxc_resolver`.

Builder pipeline should be rewritten whole at its input and rebuilt at its output. `schema.rs` and `description/read.rs` (928 lines, a fifth of the scope) exist to recover from JSON Schema what the Rust types held, and to refuse names the Rust types hold as text; the peers that do this job (Aspire, UniFFI, Pulumi, Dagger) all hand generators a typed model, and Zirbana already owns one in `Description`. Rewritten, roles are typed values on the Rust types, `xtask` builds `Description` in process, and the JSON Schema remains the document's validation file. Both builder writers then keep their `genco` shape but lose the per-language re-derivation, the exponential overloads, and the one-category fixture reader. `xtask` rebuilds in place: close the fixture orphan gap, move fixture outputs to `insta`, and find pins by symbol rather than by spelled names.
