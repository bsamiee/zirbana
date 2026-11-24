# Foundation audit: phases [00] to [03]

This report covers the description, generators, decode, refusal, emit, and gate of commit `b9c39e9`, read on 2026-11-24. It holds facts from source and from trials. A rebuilder lands it. It changes no file of the repository. Every trial ran in a private export of `HEAD` under `scratchpad/agents/behind-foundation/`. Five research agents read the outside sources, and their notes sit there as `peers/`, `emitters/`, `decode/`, `runtime/`, and `gate/notes.md`. Each of those notes cites every line it read. This report repeats only the line a finding rests on.

Marks: 3 `fault`, 2 `reduction`, 2 `depth`, 1 `structure` that is also `owner`, 1 `owner`, and 17 `refused`. They are ranked by what they remove.

## 1. Findings

### 1.1 Derived externally tagged enums in place of the hand-written `Tagged` forms of the account (`reduction`)

- **Bears on:** `crates/document/src/account.rs:40-230` covers `Capacity`, `Repository`, `Zone`, `Secrets`, `Bucket`, their five `*Tag` enums, `fn tag`, and five `impl Tagged`. Also `environment.rs:53`, `:94` and `account.rs:24-37` (`ExternallyTagged<…>` field conversions).
- **What stands:** each slot holding a vendor's form decodes through a hand-written visitor. That visitor reads the key as text, converts it to a `*Tag` enum, and matches each arm into `next_value_seed(Object(PhantomData))`. This is the decoder serde already derives for an externally tagged enum. The memory record `rust-serde-decode-paths.md` states that this form keeps the path: "a probe later showed the plain enum keeps it".
- **Replacement, as tried:**

```rust
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Bucket {
    /// A bucket of Backblaze B2.
    #[serde(rename = "backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": ["bucket"] } }))]
    Backblaze(#[serde_as(deserialize_as = "Object<backblaze::B2>")] backblaze::B2),
    /// A bucket of Cloudflare R2.
    #[serde(rename = "cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } }))]
    Cloudflare(#[serde_as(deserialize_as = "Object<cloudflare::R2>")] cloudflare::R2),
}
```

The same change applies to the other four enums. Every `#[serde_as(deserialize_as = "…ExternallyTagged<X>…")]` on their fields is deleted, and `#[schemars(rename)]` becomes `#[serde(rename)]`, which schemars reads.

- **Trial:** the diff is `scratchpad/agents/behind-foundation/tagged-trial/account.diff`. `cargo test -p zirbana-tests --lib` printed `1856 passed; 10 failed`.
  - `cargo xtask check` exited 0, so `zirbana.schema.json` and every generated builder stayed byte for byte.
  - Every refused row of the vendor and environment suites passed as before: unknown tags, a second key, a list in place of a form's record, and each field below a form at its path. The only exceptions are the eight rows that pass a form with fields as a bare word: `refused_capacity…::case_03`, `refused_repository…::case_01`, `refused_secret_store…::case_02`, `refused_zone…::case_04`, the four `refused_store_and_backup…` cases, and `environments::refused_machine_is_named_by_its_path::case_11`.
  - Those eight rows now refuse one segment deeper, at the form. The decoder returned `path: [account, store, Enum { variant: "backblaze.b2" }]` with `invalid type: unit variant, expected newtype variant`, where each test wants `[account, store]` and the slot's `EXPECTED` sentence. The tenth failure is the metrics snapshot.
- **What it removes:**
  - `account.rs` loses 132 lines and gains 25.
  - The census for `zirbana-document` changes from `lines 1390 → 1281`, `enums 29 → 24`, `variants 62 → 55`, `functions 36 → 30`.
  - The `use` lines for `PhantomData`, `MapAccess`, `IntoDeserializer`, `ExternallyTagged`, and `Tagged` go.
  - No dependency is added.
- **What it adds:** eight test expectations gain the form's segment. The deeper path names the form the writer wrote, so the test sentence states that the path names the form.
- **Where else it applies:**
  - `Lifetime` (`crates/types/src/keep.rs:255-290`) qualifies once `expiring` becomes a newtype variant over `Expiring` with `Object<Expiring>`, as above.
  - Five forms cannot use it, because their bare word is a value and not a tag: `Serve`, `Target`, `Binary`, `Structure`, and `Ready`.
  - `Request` and `Setting` cannot use it either, because each joins a word and a record under one tag, which serde cannot derive.
  - `Source` cannot use it while `Base` nests inside it.
- **Who does it this way:** serde's own derive. Every schemars-derived peer in `docs/research/option-types.md` section 03, Biome and Vector among them, decodes vendor forms this way.

### 1.2 A data-driven builder in each kernel, with generated signatures (`structure`, and `owner` for Python)

- **Bears on:**
  - The body half of `function` in `crates/codegen/src/typescript/builders.rs:162-208` and `:230-249`: `picked`, `own`, `given`, `printed`, `value`, and the rebinding of `taken`, about 70 lines.
  - The same half in `crates/codegen/src/python/builders.rs:304-410`, about 100 lines.
  - Every generated body, such as `zirbana.ts:553`, `:760`, and `:783`.
- **What stands:** each generator prints the projection of every field (identity text, `.id` of a reference, `[kernel.reference]` of a row, the `===` chain of an uncalled builder, `keyed` paths, `attach`) as source text, once per language and once per builder. Python and TypeScript repeat the same rules in two Rust files.
- **Replacement:** the generator prints the signature as it does now. In TypeScript that is an interface of call signatures. In Python it is a `Protocol` with an overloaded `__call__`. Beside the signature, it prints one row as JSON (`serde_json::to_string` of a `Row` that `description` builds once). The kernel holds one `builder(row)` that reads that row. Each builder function carries its own word under a kernel symbol, so `instance` prints `part[word]` and the uncalled chain goes.
- **Trial:** files are in `scratchpad/agents/behind-foundation/kernel-trial/`. The trial covered `r2`, which takes a word or a record, and `environment`, which has an identity, a list of references, and one reference.
  - TypeScript 7.1.0-beta: Node printed the golden form, `{"word":"cloudflare.r2","bucket":{"cloudflare.r2":{"bucket":"studio-backup"}},"production":{…"id":"environment:production"}}`. `tsc` refused `r2(7)` with TS2345, `hostin:` with TS2561, and `'cloud'` with TS2322, the same codes the generated functions give.
  - TypeScript language server: signature help was identical, with both overloads, their docs, and the `@param` text. Hover reads `(alias) const r2: () => 'cloudflare.r2'`, where the generated function reads `(alias) function r2(): "cloudflare.r2"`.
  - Python, ty 0.0.109: the same three refusals. Signature help was identical. Hover reads `def __call__() -> Literal["cloudflare.r2"]` for `r2` and the type name `EnvironmentBuilder` for `environment`, where a generated `def` reads `def r2`. Errors name the protocol, as in "Argument to bound method `R2.__call__` is incorrect".
- **What it removes and adds:**
  - Removes about 170 lines of body printing across the two generators, about 30 to 40 percent of each generated body, and the `===` chain together with its check, `Fault::Uncalled`'s builder lookup.
  - Adds about 35 lines of kernel in each language and one `Row` type with `Serialize` in `codegen`.
  - The net is about 75 lines fewer. The projection rules are then held once per language in the kernel instead of twice in Rust (STANDARD 02[06]: "what differs per language is data one function reads").
- **Who does it this way:**
  - Alchemy: `export const Server = Resource<Server>("Hetzner.Server")` is a kernel constructor typed by a generated or hand-written type (`docs/research/declaring-forms.md` 07.3[05], `packages/hetzner/src/Server.ts:354`).
  - Prisma 7: types only are generated, and "the client class comes from the runtime" (`peers/notes.md`, `ClassFile.ts:39-40`).
- **Owner:** the Python hover and error text name `__call__` and the protocol where a writer sees `r2` today. In TypeScript, `function` becomes `const`.

### 1.3 Python `emit` shares stdout with the definition's own prints (`fault`)

- **Bears on:** `packages/python/zirbana/python/zirbana/_kernel.py:31` (`print(json.dumps(...))`).
- **What stands:** a Python definition that prints anything puts that text ahead of the document on one stream. In the runtime trial, a definition that printed `logging parts` before `emit` gave `logging parts` followed by the JSON, with exit 0. That is the fault the TypeScript loader closed with its pipe on fd 0 (`emit.rs:12-19`). The memory record `rebuild-passes-what-they-buy.md` lists it as "a definition's writes corrupting its document".
- **Replacement:** `emit` writes to the descriptor the engine hands it, as Node's loader does: `os.write(0, json.dumps(...).encode())`, or an `open(0, "w", closefd=False)`, with the Python runner of `ARCHITECTURE.md` 04.2[02] passing that pipe. The test of `packages/python/zirbana/tests/test_fixtures.py` then reads fd 0's pipe, not stdout.
- **What it removes and adds:** removes one way to corrupt a document, adds no line in the kernel, and adds a pipe in the test runner.
- **Who does it this way:** the engine's own Node loader. Pulumi's Python host sends registrations over gRPC, never over stdout (`docs/research/engine-and-sdk.md` 01[01]).

### 1.4 "No pending snapshot is left on disk" has no check (`fault`)

- **Bears on:** `docs/STANDARD.md:30`, `:26` ("A rule with no check is no rule"), and `mise.toml:36`.
- **Replacement:** replace `cargo nextest run --workspace` in the gate with `cargo insta test --workspace --test-runner nextest --check --unreferenced reject --require-full-match`.
- **Trial (gate notes):** `cargo insta test -p zirbana-tests --test-runner nextest --check --unreferenced reject -- metrics` printed `13 tests run: 13 passed` and `info: no unreferenced snapshots found`. With a stray copy at `tests/src/snapshots/stray.snap` it printed `error: aborting because of unreferenced snapshots` and exited 1. cargo-insta 1.49.0 is already installed.
- **What it removes and adds:** removes an unchecked rule and changes one gate line, with no dependency.
- **Who does it this way:** insta's own documentation for CI. Unverified for the peers.

### 1.5 Source positions on a refusal (`owner`, `depth`)

- **Bears on:** `crates/types/src/refusal.rs:9-27`, which names a subject by identity alone (`machine:web`), and `SHAPE.md` 07.1 ("A refused document names the path of the field at fault").
- **Proposal:** each kernel records the caller's position for every builder that makes an identity, and the engine appends "declared at `backend.ts:6:6`" to each refusal whose subject is `Subject::Thing`.
  - TypeScript uses `new Error().stack`.
  - Python uses `sys._getframe(2)` with `co_positions()`.
  - The positions travel beside the document, never inside it, since `Document` refuses unknown fields.
- **Trial (runtime notes 1.2):**
  - Node 26.13.1, Bun 1.4.5, and Deno 2.9.8 each reported the writer's `.ts` line and column exactly after stripping types, with no source map.
  - Cost per call: 24.6 µs on Node, 1.9 µs on Bun, 44.4 µs on Deno, and 1.53 µs on Python 3.15.2.
- **Rendering:**
  - annotate-snippets 0.12.18 (2026-11-11) passes `deny.toml` and adds only `unicode-width` 0.2.3, since `anstyle` is already present through clap.
  - codespan-reporting 0.13.1 and ariadne 0.6.0 also pass, but both are older.
  - miette is banned at `deny.toml:44`.
- **Who does it this way:**
  - Pulumi: `sourcePosition` and `stackTrace` on `RegisterResourceRequest` (`proto/pulumi/resource.proto:278-280`, `sdk/nodejs/resource.ts:344-404`, at v3.277.0).
  - AWS CDK: `aws:cdk:creationStack` on every `CfnElement` (`cfn-element.ts:76-77`, v2.278.0).
  - CDK Terrain: the same, switchable off as "expensive" (`tokens/private/stack-trace.ts:28-36`).
- **What it adds:** about 10 lines per kernel, a second channel from definition to engine, and one dependency if a snippet is drawn. A position line alone needs none.
- **Owner:** it changes what a consumer sees and adds a channel beside decision [26]'s one document.

### 1.6 `--all-features` selects nothing (`reduction`)

- **Bears on:** `mise.toml:28-30` and `tests/src/metrics.rs:145` (`CargoOpt::AllFeatures`).
- **Fact (gate notes):** no workspace member declares a feature, and `cargo metadata` resolves an identical graph with and without the flag.
- **Replacement:** delete the flag at all four sites. It returns with the first feature.
- **What it removes:** four flags and one import arm. It adds nothing.

### 1.7 Dev-dependencies have no unused check (`depth`)

- **Bears on:** the gate. Cargo's `unused_dependencies` lint is stable and on through `cargo::default = deny`, but it never reads `[dev-dependencies]`. In the gate trial, `sysexits` added to `types` failed with "unused dependency `sysexits`".
- **Replacement:** add `cargo shear` 1.14.1 as a gate line, with `[package.metadata.cargo-shear] ignored = ["proc-macro2"]` in `tests/Cargo.toml`. That row turns on `span-locations` for `metrics.rs:85`.
- **Trial:** `cargo shear` reported that one false positive alone.
- **What it adds:** one tool, one gate line, and one metadata row.

### 1.8 A listing of public items in place of a count of `pub` (`depth`)

- **Bears on:** `tests/src/metrics.rs:63-68`.
- **Fact:** `cargo public-api -p zirbana-types -sss` ran on the pinned nightly and printed 255 lines: 16 enums, 14 public structs, 35 fns, and 143 variants and fields. A review would read each item by name rather than as a number.
- **Cost:** the `public-api` library reads rustdoc format 59, and this nightly writes 61, so only the CLI works. Taking it adds a tool and one snapshot per crate. The `pub` count then leaves the census.

### 1.9 genco escapes two control characters wrongly (`fault`, unreachable today)

- **Bears on:** genco 0.20.1 `quoted`, at `lang/js.rs:127,135` and `lang/mod.rs:191,199`. It maps U+0012 to `\f` and U+0011 to `\v`, where those escapes mean U+000C and U+000B.
- **Reach:** the generators quote words, keys, tags, and identity prefixes only (`typescript/builders.rs:61`, `:82`, `:167`, `:244`; `python/builders.rs:99`, `:345`). Each comes from a Rust identifier or a serde rename of printable ASCII, so no committed builder changes. No issue upstream names it.
- **Replacement:**
  - Report it upstream.
  - Add one proptest in `crates/codegen/tests/builders.rs` that every word of a description round-trips through `tsc` and `ty` unchanged.
  - Or refuse at generation any word outside printable ASCII, as rows [156] of STANDARD 08 already plan for keys.

## 2. Refused

| [INDEX] | [CANDIDATE]                                                                  | [QUESTION] | [FACT_AGAINST]                                                                                                                                                                                                                                                                                                                                                                       |
| :-----: | :--------------------------------------------------------------------------- | :--------: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | A typed in-process carrier, or a derive of the engine's own                  |     1      | It removes only the schema decoder, `description.rs:81-235`, about 110 of 155 lines. The 440 lines of builder rules remain, and a second derivation beside schemars is needed. Pulumi still binds its own schema in 5,178 lines, and Prisma hand-mirrors DMMF (`peers/notes.md`)                                                                                                   |
|  [02]   | Pulumi's schema and generators                                               |     1      | 8,745 lines of schema model, and `TypeSpec` has no function type, so no builder passed uncalled (`pkg/codegen/schema/schema.go:1762-1785`)                                                                                                                                                                                                                                          |
|  [03]   | specta and tauri-specta                                                      |     1      | "Const generics will not be exported" (`specta-macros/src/lib.rs:202`), which rules out every `Id<{ Kind::… }>`, and `#[specta]` takes no free key                                                                                                                                                                                                                                  |
|  [04]   | ts-rs, tsify, typeshare                                                      |     1      | ts-rs and tsify return strings with no model. typeshare's decorators are closed to Swift and Kotlin (`parser.rs:32-47`)                                                                                                                                                                                                                                                             |
|  [05]   | facet as carrier and decoder                                                 |    1, 4    | Its derive reads no `#[serde]`. In the decode probe it accepted `{"docker":null}` as the default and `{"login":{}}` as a unit variant, its path stopped at `local` for `local.docker.cpus`, it wrapped a `Refusal` as "Custom deserialization of shape … failed", and it failed to compile `max: u64 = 50_000_000` (`decode/notes.md`)                                              |
|  [06]   | TypeSpec or Smithy as source                                                 |     1      | typespec-rust needs Azure's core and fixed flags. smithy-rs serde output is "not used for Smithy protocol wire serialization" (`emitters/notes.md` section 4)                                                                                                                                                                                                                       |
|  [07]   | oxc_codegen or swc_ecma_codegen                                              |     2      | Comments are copied from source text by span, so a built AST needs comment positions planted by hand. Each brings 90 to 185 crates for what `comment` (11 lines) and `key` (4 lines) do                                                                                                                                                                                             |
|  [08]   | Biome's AST and formatter                                                    |     2      | Escaping, comments, and formatting come in one process, as Biome's 1,278-line codegen does, at 107 to 114 crates, and with no Python                                                                                                                                                                                                                                                |
|  [09]   | askama, minijinja                                                            |     2      | No escaping for `.ts` or `.py` (`minijinja defaults.rs:39-44`), and `ARCHITECTURE.md:213` refuses logic in templates                                                                                                                                                                                                                                                                |
|  [10]   | ruff_python_codegen                                                          |     2      | 0.0.23, which its README calls an internal crate with an unstable API, released weekly, and the Python AST holds no comments                                                                                                                                                                                                                                                       |
|  [11]   | Plain derive with `Object` and `Word` removed                                |     4      | Trial A: `209 tests run: 192 passed, 17 failed`, with 10 lists for records and 7 `{"word":null}` forms accepted in silence. Ledger row [02] and decision [442] stand                                                                                                                                                                                                                |
|  [12]   | `jsonschema` or `boon` before a plain derive                                 |     4      | Trial B: 84 of 130 texts change and lose line and column, a second error for one stage is needed (against STANDARD 02[04]), `document` grows from 49 to 96 crates, its cold build goes from 17 s to 34 s, and `cargo deny` fails on duplicate `getrandom` and `r-efi`. boon has had no release for 22 months                                                                      |
|  [13]   | garde, validator, serde_valid                                                |     4      | Each reduces a rule to text per field (`garde src/error.rs:23`, `validator src/types.rs:9-13`, `serde_valid src/validation/error.rs:84`). None carries typed subjects or sees the whole document                                                                                                                                                                                   |
|  [14]   | miniserde, merde                                                             |     4      | miniserde's error is `pub struct Error;` with no path. merde has had no release for 19 months and supports external tags "for now" only                                                                                                                                                                                                                                             |
|  [15]   | Embedding a runtime (rquickjs, boa, deno_core, rustpython, pyo3)             |     6      | rquickjs breaks npm imports, `node:*`, and type stripping. boa and deno_core fail `deny` on `time`, `anyhow`, and second versions, and deno_core's V8 is 40.6 MB per target. rustpython is LGPL-3.0-only and cannot parse `lazy import` (`_kernel.py:3`). pyo3 needs libpython 3.15 inside a static musl binary                                                                     |
|  [16]   | A long-running language host, or each package writing its document          |     6      | A host breaks decision [26] to save 30 to 100 ms per command. A TypeScript `emit` changes `SHAPE.md` 07.1 ("a TypeScript definition calls no `emit`")                                                                                                                                                                                                                             |
|  [17]   | Gate tools: semver-checks, cargo-hack, machete, udeps, rust-code-analysis, tokei, guppy | 7 | semver-checks skips every check at 0.0.0. No feature exists for cargo-hack. machete is weaker than shear, and udeps fails with `--all-targets`. rust-code-analysis has a 2023 grammar and missed `tagged.rs:24`. tokei miscounts three codegen files. guppy brings 19 crates to replace a 10-line walk (`metrics.rs:107-116`)                                                         |

Facts for the loader, recorded and not acted on, since `ARCHITECTURE.md` 07[04] names Deno as no target and the engine starts `node` alone:
- Under Deno 2.9.8 the loader of `emit.rs:14-19` fails on every definition, because `process.argv[1]` is `$deno$eval.mts`. `process.argv.at(-1)` passes every case.
- Under Bun 1.4.5 a CommonJS definition prints `null`, and the engine exits 65 instead of 78, because Bun's namespace lacks the `"module.exports"` key that the `Object.is` check reads.
- The published package must stay JavaScript. Node and Deno refuse `.ts` under a real `node_modules` folder with `ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING`, which confirms `ARCHITECTURE.md:253`.

## 3. Owner decisions

- Section 1.2: whether Python writers see `__call__` and a protocol name in hover and errors, in exchange for one data-driven builder per kernel.
- Section 1.5: whether refusals point into the writer's source, through a second channel beside the one document of decision [26].
- Changing the carrier is no owner question, since every candidate is refused. JSON Schema with `x-zirbana` stays, and no generated SDK among the peers read passes a builder uncalled or returns a bare word from a builder (`peers/notes.md`).

## 4. Unverified

- Unverified: the line counts of section 1.2 (about 170 removed, about 105 added), settled by landing the kernel builder for every builder in a copy, then `cargo nextest run -p zirbana-codegen` and `INSTA_UPDATE=always cargo nextest run -p zirbana-tests -- metrics`.
- Unverified: that `Lifetime` decodes through the derive with `Expiring` as a newtype under `Object`, with the refused rows of `tests/src/local.rs` unchanged, settled by `cargo test -p zirbana-tests --lib -- local::` in `tagged-trial/copy2` after that edit.
- Unverified: that Python's `emit` to fd 0 reaches pytest's capture, settled by a fixture test that runs `backend.py` with `subprocess.run(pass_fds=…)` and reads the pipe.
- Unverified: that `cargo insta test --test-runner nextest` honors `default-filter` of `.config/nextest.toml`, settled by `cargo insta test --workspace --test-runner nextest --check` and confirming that `zirbana-live-tests` is skipped.
- Unverified: whether musli's JSON support refuses a list for a record and keeps unit variants as bare words, settled by the probe that `decode/notes.md` names (`musli = { version = "=0.2.1", features = ["json"] }`).
- Unverified: whether stable facet 0.46.5 keeps the full path, settled by rerunning `decode/probe-facet` with `facet = "=0.46.5"`.
- Unverified: whether genco's wrong escapes can reach a committed file, settled by a test that runs `quoted("\u{12}")` through both languages and compares the printed literal.
- Unverified: whether mise's `sources` with content hashing skips gate tasks across two exports of one commit, settled by `MISE_TASK_SOURCE_FRESHNESS_HASH_CONTENTS=1 mise run gate` twice on the gate split into tasks.
