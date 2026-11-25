BASE: 6b9786e

## 1. Target Files

- [crates/codegen/src/typescript/resources.rs](crates/codegen/src/typescript/resources.rs) — Emits `zirbana/resources.ts` and resolves its `tsconfig*.json` `rootDir` folder — `change` (F2, F3, F4, F5, F6).
- [crates/codegen/src/refusal.rs](crates/codegen/src/refusal.rs) — Error enums for builder generation and `tsconfig` path resolution — `change` (F5).
- [crates/codegen/src/lib.rs](crates/codegen/src/lib.rs) — Shared `App`/`Need`/`Needed`/`Setting` input record and error exports — `change` (F5, F6).
- [crates/codegen/src/typescript.rs](crates/codegen/src/typescript.rs) — Declares `pub mod builders;` and `pub mod resources;` — `keep` (routes two independent >280-line modules; folding either into `typescript.rs` merges unrelated concerns past `STANDARD.md` 02 `[12]`'s 400-line ceiling).
- [crates/catalog/src/lib.rs](crates/catalog/src/lib.rs) (`Property`, `secret`) — Category property vocabulary and secret classification — `change` (F1).

## 2. Findings

### F1 — `fault` — [crates/catalog/src/lib.rs:67-126](crates/catalog/src/lib.rs#L67-L126), [tests/fixtures/portfolio/resources.ts:58-62,99](tests/fixtures/portfolio/resources.ts#L58-L62), [tests/src/catalog.rs:81](tests/src/catalog.rs#L81)
`Property` omits `Retention` and `interface(Category::Stream)` returns `QUEUE` (`&[Store, Url, Name]`), contradicting [docs/DESIGN.md:212](docs/DESIGN.md#L212) and decisions `[333]` (`:1564`) and `[470]` (`:1701`), so `Stream<Store>` drops `retention` and `document::app::broken` misses `ZIRBANA_<KEY>_RETENTION` collisions.
- **Break/check**: `interface(Category::Stream).properties` omits `Retention`; [portfolio/resources.ts:58-62,99](tests/fixtures/portfolio/resources.ts#L58-L62) omits `readonly retention: string;` and `retention: text("ZIRBANA_EVENTS_RETENTION")`.
- **Removes / adds**: Adds `Property::Retention` (not secret) and `const STREAM: &[Property] = &[Store, Url, Name, Retention];`; updates `resources.rs`, `tests/src/catalog.rs`, `tests/src/resources.rs`, and `tests/fixtures/portfolio/resources.ts`.
- **Change** (`crates/catalog/src/lib.rs`):
```rust
pub enum Property { Host, Port, User, Password, Database, Url, PoolUrl, Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Prefix, Store, Name, Retention }
// in `secret`: add `| Property::Retention => false`
// in `interface`:
const STREAM: &[Property] = &[Store, Url, Name, Retention];
Category::Stream => ((category, Member::Valkey), None, STREAM),
```

### F2 — `fault` — [crates/codegen/src/typescript/resources.rs:206-286](crates/codegen/src/typescript/resources.rs#L206-L286)
`path()` fails four valid TypeScript 7.1.0-beta `tsconfig` cases and accepts two invalid ones: (1) `seen.push` never pops (`:261-262`), refusing acyclic diamond `extends` as `Circular` (`pnpm exec tsc --showConfig` exits `0` with `"rootDir": "./src"`); (2) unnormalized `folder` and `std/src/path.rs:3443-3446` keeping leading `./` break `starts_with` on relative paths (`"app"` extending `"../tsconfig.base.json"` with `"rootDir": "./app/src"` fails `Roots`); (3) `Config`/`Options` omit `zirbana_types::Object` ([docs/STANDARD.md:66](docs/STANDARD.md#L66)), accepting JSON arrays (`tsc --noEmit` exits `2`: `TS5092`/`TS5024`), while rejecting empty configs (`jsonc-parser-0.34.0/src/serde.rs:70` emits `Token::Null`; `tsc --noEmit` exits `0`) and inheriting past `"rootDir": null` (`tsc --showConfig` clears `rootDir`).
- **Removes / adds**: Deletes lines `275-282`'s redundant `placed` check and duplicate `Roots` arm; adds `seen.pop()`, canonical lexical keys via `Path::new(".").join(p).normalize_lexically()`, `Option<Object<Config>>`, `Object<Options>`, and `serde_with::rust::double_option` (`serde_with-3.25.0/src/rust.rs:60`).
- **Change**:
```rust
#[serde_as] #[derive(Deserialize)]
struct Root(#[serde_as(as = "Option<zirbana_types::Object<Config>>")] Option<Config>);

#[serde_as] #[derive(Default, Deserialize)]
struct Config {
    #[serde_as(as = "OneOrMany<_>")] #[serde(default)] extends: Vec<String>,
    #[serde_as(as = "zirbana_types::Object<Options>")] #[serde(default, rename = "compilerOptions")] options: Options,
}

#[derive(Default, Deserialize)]
struct Options {
    #[serde(default, rename = "rootDir", with = "serde_with::rust::double_option")] root: Option<Option<String>>,
}
// in `rooted`:
match stated.options.root {
    Some(Some(root)) => return normal(root.strip_prefix("${configDir}").map_or_else(|| within.join(&root), |rest| base_folder.join(rest.trim_start_matches(['/', '\\'])))).map(Some),
    Some(None) => return Ok(None),
    None => {}
}
// around recursion:
seen.push(key.clone());
let found = rooted(base_folder, &base, &extended, read, seen);
seen.pop();
found
// root selection (replaces :274-286):
let place = roots.iter().rev().filter(|(root, _)| root.starts_with(&base_folder)).max_by_key(|(root, _)| root.components().count()).map_or(base_folder.as_path(), |(root, _)| root.as_path());
match roots.iter().find(|(root, _)| !place.starts_with(root)) {
    Some((root, config)) => Err(PathError { config: config.clone(), fault: PathFault::Roots { root: root.clone(), place: place.to_owned() } }),
    None => Ok(place.join("zirbana/resources.ts")),
}
```
- **Caveat**: Pass unprefixed relative paths to `read(&Path)` when `folder` lacks leading `./` so in-memory map callers match exact keys, using `Path::new(".").join(p).normalize_lexically()` only for canonical comparison and `seen`.

### F3 — `fault` — [crates/codegen/src/typescript/resources.rs:119,122-129,170-186](crates/codegen/src/typescript/resources.rs#L119-L186)
Generated `zirbana/resources.ts` has three runtime/type defects: (1) top-level `const env = (...).process.env` caches `process.env` at import (`process.env = { ... }` in Node v26.13.1 fails `ZIRBANA_API_HOST is not set`) and throws at import where `globalThis.process` is absent (violating `[297]`); (2) `every.is_empty()` emits `(): Resources => ({});` even when `records` is non-empty (`TS2741`), and literal-only `every` emits unused `env`/`read` (`TS6133` under `noUnusedLocals`); (3) `hiding` exposes an enumerable `toJSON` to `for..in`, and a valid `Key` named `toJSON` ([identity.rs:78-83](crates/types/src/identity.rs#L78-L83)) shadows `hiding.toJSON` so `JSON.stringify(resources())` prints every secret (`{"toJSON":"plain","stripeKey":"sk_live_SECRET"}`).
- **Removes / adds**: Moves `const env = ...` inside `resources()`; gates `env`/`refused`/`read` on `every.iter().any(|field| !matches!(field.held, Held::Literal(_)))` while always emitting `found`; builds `hiding` with `Object.defineProperty({}, "toJSON", { value(this: object): object { ... } })`; refuses `"toJSON"` in `Key` (Decision A).

### F4 — `structure` / `cost` — [crates/codegen/src/typescript/resources.rs:23-203](crates/codegen/src/typescript/resources.rs#L23-L203)
`written` hand-formats TypeScript with `format!`, `.join("\n    ")`, and Rust `{:?}` instead of `genco` ([docs/STANDARD.md:94,118](docs/STANDARD.md#L94); `genco-0.20.1/src/lang/js.rs:120-154`), stretching `written` to 87 lines (7th `long_function`, past `STANDARD.md` 02 `[13]`) and allocating/cloning `Member`/`Key`/`Field` strings (`Held::Word(&'app str, String)` clones a `Copy` `Member`).
- **Removes / adds**: Replaces `members`, `object`, `Held::Word(_, String)`, and manual indentation/quoting with `genco::lang::js::Tokens`, `quote!`, `quoted(...)`, and `Held::Word(&'app str, Member)`, borrowing `&'app str` for keys and splitting `written` under 60 lines.
- **Caveat**: `Tokens::to_file_string` (`genco-0.20.1/src/tokens/tokens.rs:741`) returns `fmt::Result<String>`, so `written` returns `Result<String, fmt::Error>` (or maps to `CodegenError::Format` like `builders::modules`).

### F5 — `structure` / `reduction` — [crates/codegen/src/refusal.rs:7-20](crates/codegen/src/refusal.rs#L7-L20), [crates/codegen/src/lib.rs:14-54](crates/codegen/src/lib.rs#L14-L54)
`CodegenError` mixes 7 build-time schema variants (`xtask`) with 6 runtime `tsconfig` variants (`cli`), repeating `config: PathBuf` six times (`rust:coding` 03.1) and mislabeling syntax/`extends` failures as `"holds no object of compiler options"`; `App` stores `needs`/`settings` as `Vec` with redundant `key` fields instead of `BTreeMap<Key, _>` (permitting duplicate/unsorted keys, unlike [crates/document/src/app.rs:38,43](crates/document/src/app.rs#L38-L43)), and [crates/codegen/Cargo.toml:5](crates/codegen/Cargo.toml#L5) description omits app files.
- **Removes / adds**: Removes 6 `tsconfig` variants from `CodegenError` and `Need.key`/`Setting.key`; adds focused `PathError`/`PathFault` and switches `App::{needs, settings}` to `BTreeMap<Key, _>`.
- **Change** (`refusal.rs`):
```rust
#[derive(Debug, thiserror::Error)]
#[error("`{}`", config.display())]
pub struct PathError { pub config: PathBuf, #[source] pub fault: PathFault }

#[derive(Debug, thiserror::Error)]
pub enum PathFault {
    #[error("could not be read")] Unread(#[source] io::Error),
    #[error("could not be parsed as a tsconfig")] Config(#[source] jsonc_parser::errors::ParseError),
    #[error("extends `{0}`, a package, whose config the engine finds no path to")] Package(String),
    #[error("extends itself through the configs it extends")] Circular,
    #[error("names `{}`, which rises above its root", path.display())] Above { path: PathBuf, source: NormalizeError },
    #[error("states `rootDir` `{}`, which holds no `{}`, the folder the app's file must sit in", root.display(), place.display())] Roots { root: PathBuf, place: PathBuf },
}
```

### F6 — `depth` — Spec capability matrix (`BASE: 6b9786e`) & whole-product check (`BRIEF.md` `[69]-[72]`, `coverage.md`)
Data-driven `Category`/`Property` derivation carries future categories (`Identity`, `Mail`, `Analytical`, `Webhooks`) without per-category code; decision standing:

| Spec / Decision                                      | Status      | Gap at `6b9786e`                                                                                                                                 |
| :--------------------------------------------------- | :---------- | :----------------------------------------------------------------------------------------------------------------------------------------------- |
| `[293]`, `[351]`, `[495]`, `[496]`, `[501]`, `[502]` | **Partial** | `env` cached at import; empty/literal-only need breaks TS; `hiding.toJSON` enumerable (F3); `genco` unused (F4).                                 |
| `[297]`, `[500]`                                     | **Partial** | `Key` `toJSON` leaks secrets in `JSON.stringify` (F3); tests check neither `util.inspect` nor `Error` cause.                                     |
| `[298]`, `[345]`, `[352]`, `[353]`, `[533]`          | **Whole**   | Process `Host`/`Port` lacks a shared constant in `catalog` before `document`/`cli` read it.                                                      |
| `[333]`, `[470]`, `[541]`                            | **Absent**  | `Property::Retention` missing from `catalog::Property`, `Category::Stream`, and goldens (F1).                                                    |
| `[344]`, `phase-06-plan` `04.10` `[03]`,`[08]`       | **Partial** | Diamond `extends`, relative `folder`, array rejection, empty config, `rootDir: null` broken (F2); package `extends` waits on `tsc --showConfig`. |
| `[376]`                                              | **Partial** | Golden checks `store: "postgres"` alone; worker-binding type check awaits Phase `[W3]`.                                                          |
| `[471]`                                              | **Partial** | `App` omits `base`; `document` variable-name helper and `cli` S11 caller owed; `Need.variables` unvalidated against `Category`.                  |
| `[294]`–`[296]`, `[497]`–`[499]`                     | **Absent**  | Python, C#, Rust writers owed in S10.                                                                                                            |

## 3. Bounded Change Plans

### Plan A — Catalog `Retention`, `App` Maps, `PathError` (F1, F5)
1. `crates/catalog/src/lib.rs`: add `Property::Retention`, `const STREAM`, update `secret` and `interface(Category::Stream)`.
2. `crates/codegen/src/{refusal.rs,lib.rs,Cargo.toml}`: extract `PathError`/`PathFault`, switch `App::{needs, settings}` to `BTreeMap<Key, _>`, update `Cargo.toml` description.
3. Update `tests/src/{catalog.rs,resources.rs}` and `tests/fixtures/portfolio/resources.ts`.
4. **Check**: `cargo nextest run -p zirbana-tests resources catalog` and `pnpm exec tsc --build tests/fixtures`; `Stream<"valkey">` holds `retention: string`.

### Plan B — `resources.rs` `genco` Rewrite & `path()` Fixes (F2, F3, F4)
1. `crates/codegen/src/typescript/resources.rs`: rewrite `written` over `genco::lang::js`, `Held::Word(&'app str, Member)`, inner `env`, `reading` gate, non-enumerable `hiding.toJSON`; fix `path()` with `seen.pop()`, canonical lexical keys, `Option<Object<Config>>`, `Object<Options>`, `double_option`, and single `starts_with` root filter.
2. `crates/types/src/identity.rs` (with Decision A): refuse `"toJSON"` in `Key`.
3. **Check**: Node runs `process.env = {...}` after import and `util.inspect`/`JSON.stringify`; `path()` passes diamond `extends`, relative `folder`, empty config, `rootDir: null`, and refuses array configs.

## 4. Consumer Sets & New Decisions

- **Set 1 (F1)**: `crates/catalog/src/lib.rs`, `crates/codegen/src/typescript/resources.rs`, `tests/src/{catalog.rs,resources.rs}`, `tests/fixtures/portfolio/resources.ts`.
- **Set 2 (F2–F5)**: `crates/codegen/{Cargo.toml,src/{lib.rs,refusal.rs,typescript/resources.rs}}`, `crates/types/src/identity.rs`, `tests/src/resources.rs`, `tests/fixtures/{portfolio/resources.ts,resources-process.ts}`.
- **Decision A (F3, amending `[104]`)**: `Key` refuses `"toJSON"` (case-exact), preventing an app key from shadowing `hiding.toJSON` on `Resources` and leaking secrets through `JSON.stringify`.

---
- **What changed and why**: Read-only review at `6b9786e`; no file changed. Counterfactuals refused: strict `jsonc_parser::ParseOptions` (TS 7.1.0-beta accepts single quotes and missing commas, verified), directory or `${configDir}` `extends` (TS 7.1.0-beta fails both with `TS6053`, verified), folding `typescript.rs` (two >280-line modules).
- **Breaks before and after**: Read-only review; probes on Node v26.13.1 and TypeScript 7.1.0-beta confirmed F2 (diamond, `TS5092`/`TS5024`, empty config, `rootDir: null`), F3 (`process.env = {...}` failure, `toJSON` secret leak), and strict + `isolatedDeclarations` passing on existing goldens.
- **Decisions / open rows**: Proposes Decision A (amending `[104]`); notes `[471]` `base` omission and `[333]`/`[470]` gap; closes no `STANDARD.md` section 08 row.
- **Spec contradictions**: `crates/catalog/src/lib.rs:67-126` contradicts `docs/DESIGN.md:212`, `[333]`, `[470]`; `crates/codegen/src/typescript/resources.rs:37-203` contradicts `docs/STANDARD.md:94,118`; `crates/codegen/src/typescript/resources.rs:206-225` contradicts `docs/STANDARD.md:66`.
- **Unverified**: Whether Bun 1.4.5 and Deno 2.9.8 match Node 26.13.1 on non-enumerable `Object.defineProperty({}, "toJSON", ...)` under `console.log`/`util.inspect`/`JSON.stringify` — settled by running `tests/fixtures/portfolio/resources.ts` under `bun` and `deno run -A`.

